use billium_ledger::{
    ALLOCATION_DISTRIBUTION_SCHEMA_V1, AdjustObligation, Allocate, CreateInvoice,
    DeclareSettlementIntent, IssueCreditNote, IssueInvoice, MarkUncollectible,
    ReadAllocationDistribution, RecordCustomerCredit, RecordObligation, RecordWriteOff,
    ReverseAllocation, ReverseWriteOff, prepare_command, validate_distribution_version,
};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{PgFinancialRunner, ReceivableHandler};
use serde::Deserialize;

use super::{CommandRequest, LedgerHost, Outcome, decode, identity, receipt, response};

#[derive(Deserialize)]
#[serde(
    tag = "operation",
    content = "input",
    rename_all = "camelCase",
    deny_unknown_fields
)]
enum Command {
    RecordObligation(RecordObligation),
    AdjustObligation(AdjustObligation),
    CreateInvoice(CreateInvoice),
    IssueInvoice(IssueInvoice),
    IssueCreditNote(IssueCreditNote),
    DeclareSettlementIntent(DeclareSettlementIntent),
    Allocate(Allocate),
    ReverseAllocation(ReverseAllocation),
    MarkUncollectible(MarkUncollectible),
    RecordCustomerCredit(RecordCustomerCredit),
    RecordWriteOff(RecordWriteOff),
    ReverseWriteOff(ReverseWriteOff),
}

pub(super) async fn command(host: &LedgerHost, body: serde_json::Value) -> Outcome {
    let CommandRequest {
        command_key,
        command,
    } = decode(body)?;
    let (id, at) = identity()?;
    macro_rules! dispatch {
        ($input:expr, $kind:ty) => {
            PgFinancialRunner::new(host.store.clone(), ReceivableHandler::<$kind>::new(at))
                .dispatch(
                    &host.context.financial,
                    &command_key,
                    prepare_command(id, &$input)?,
                )
                .await?
        };
    }
    let outcome = match command {
        Command::RecordObligation(input) => dispatch!(input, RecordObligation),
        Command::AdjustObligation(input) => dispatch!(input, AdjustObligation),
        Command::CreateInvoice(input) => dispatch!(input, CreateInvoice),
        Command::IssueInvoice(input) => dispatch!(input, IssueInvoice),
        Command::IssueCreditNote(input) => dispatch!(input, IssueCreditNote),
        Command::DeclareSettlementIntent(input) => dispatch!(input, DeclareSettlementIntent),
        Command::Allocate(input) => dispatch!(input, Allocate),
        Command::ReverseAllocation(input) => dispatch!(input, ReverseAllocation),
        Command::MarkUncollectible(input) => dispatch!(input, MarkUncollectible),
        Command::RecordCustomerCredit(input) => dispatch!(input, RecordCustomerCredit),
        Command::RecordWriteOff(input) => dispatch!(input, RecordWriteOff),
        Command::ReverseWriteOff(input) => dispatch!(input, ReverseWriteOff),
    };
    receipt(host, outcome)
}

#[derive(Deserialize)]
struct QueryRequest<Q> {
    query: Q,
}

#[derive(Deserialize)]
#[serde(
    tag = "operation",
    content = "input",
    rename_all = "camelCase",
    deny_unknown_fields
)]
enum Query {
    ReadAllocationDistribution(ReadAllocationDistribution),
}

pub(super) async fn query(host: &LedgerHost, body: serde_json::Value) -> Outcome {
    let QueryRequest { query } = decode(body)?;
    match query {
        Query::ReadAllocationDistribution(input) => {
            validate_distribution_version(&input.contract_version)?;
            let view = host
                .store
                .execute(&host.context.financial.scope, input)
                .await?;
            response(host, ALLOCATION_DISTRIBUTION_SCHEMA_V1, view)
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Composite {
    record_obligation: RecordObligation,
    create_invoice: CreateInvoice,
    issue_invoice: IssueInvoice,
}

impl LedgerHost {
    pub(in crate::adapters) async fn issue_invoice_for_obligation(
        tx: &mut billium_store_pg::multiseller::ScopedTx<'_>,
        input: serde_json::Value,
        key: &str,
        cause: &str,
        seq: i64,
    ) -> crate::adapters::DynamicResult<serde_json::Value> {
        let Composite {
            record_obligation: obligation,
            create_invoice: invoice,
            issue_invoice: issue,
        } = decode(input).map_err(|_| (400, "invalid_composite"))?;
        let [line] = invoice.lines.as_slice() else {
            return Err((400, "invalid_invoice_lines").into());
        };
        if [
            &obligation.billing_account_ref,
            &obligation.obligation_ref,
            &obligation.customer_ref,
            &invoice.invoice_ref,
        ]
        .iter()
        .any(|reference| reference.trim().is_empty() || reference.contains('\0'))
            || invoice.billing_account_ref != obligation.billing_account_ref
            || invoice.customer_ref != obligation.customer_ref
            || issue.billing_account_ref != invoice.billing_account_ref
            || issue.invoice_ref != invoice.invoice_ref
            || line.obligation_ref != obligation.obligation_ref
            || obligation.money.minor <= 0
            || line.tax_minor < 0
            || line.tax_minor > obligation.money.minor
            || issue
                .expected_revision
                .is_some_and(|revision| revision != 1)
        {
            return Err((400, "invoice_scope_mismatch").into());
        }
        let (id, _) = identity().map_err(|_| (503, "id_unavailable"))?;
        prepare_command(id.clone(), &obligation).map_err(|_| (400, "invalid_obligation"))?;
        prepare_command(id.clone(), &invoice).map_err(|_| (400, "invalid_invoice"))?;
        prepare_command(id, &issue).map_err(|_| (400, "invalid_issue"))?;
        let number = tx
            .issue_invoice(
                &obligation.obligation_ref,
                &invoice.invoice_ref,
                &serde_json::json!(obligation).to_string(),
                &serde_json::json!(invoice).to_string(),
                &serde_json::json!(issue).to_string(),
                seq,
            )
            .await?;
        let task = crate::adapters::request_id(jiff::Timestamp::now(), "tsk")
            .map_err(|_| (503, "id_unavailable"))?;
        let receipt = serde_json::json!({"invoiceRef":invoice.invoice_ref,"invoiceNo":number.to_string(),
            "obligationRef":obligation.obligation_ref,"status":"issued","taskId":task});
        let payload =
            serde_json::json!({"receipt":receipt,"invoice":invoice,"obligation":obligation});
        tx.enqueue(
            task.as_str(),
            "render_document",
            key,
            cause,
            &payload.to_string(),
            seq,
        )
        .await?;
        Ok(serde_json::json!({"receipt":receipt}))
    }
}
