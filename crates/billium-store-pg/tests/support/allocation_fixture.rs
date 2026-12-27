use std::error::Error;

use billium_core::{CurrencyCode, Money, PrefixedUlid, scan_json_strict};
use billium_ledger::*;
use billium_platform::{JsonObject, ObservationGrant};
use billium_ports::CommandBus;
use billium_store_pg::{ObservationContext, PaymentObservationContext, PgPaymentObservations};
use serde_json::{Value, json};

use super::ledger::Ledger;
use super::ledger_fixture::{accepted, context};

pub(super) const ACCOUNT: &str = "acct-p";
pub(super) const AUTHORITY: &str = "embedded-commerz";

pub(super) async fn observe_payment(
    ledger: &Ledger,
    seq: i64,
    intent_ref: &str,
    op_ref: &str,
    captured_amount: &str,
) -> Result<(), Box<dyn Error>> {
    let tpl = include_str!("../fixtures/apply-gap-parked-then-drained.jsonl")
        .lines()
        .next()
        .ok_or("missing observation fixture")?;
    let mut obs: Value = serde_json::from_str(tpl)?;
    let (_, _, seller_ref, _) = ledger.ctx.scope.parts();
    obs["sellerRef"] = json!(seller_ref);
    obs["businessIntentRef"] = json!(intent_ref);
    obs["operationRef"] = json!(op_ref);
    obs["operationRevision"] = json!(1);
    obs["sourceSequence"] = json!(seq);
    obs["authorizedTotal"]["amount"] = json!(captured_amount);
    obs["capturedTotal"]["amount"] = json!(captured_amount);
    obs["refundedTotal"]["amount"] = json!("0.00");
    obs["eventId"] = json!(format!("01JBX5Q0Z8M3N4P7R9S3{seq:06}"));
    obs["contentDigest"] =
        json!(scan_json_strict(obs.to_string().as_bytes())?.envelope_digest("contentDigest")?);

    let ctx = PaymentObservationContext {
        proof: None,
        stream: ObservationContext {
            financial: context(&ledger.ctx.scope)?,
            grant: ObservationGrant {
                channel: "payment.observation".into(),
                source: AUTHORITY.into(),
                lineage: "L1".into(),
                partition: "part-1".into(),
                origin: None,
            },
        },
    };
    let id = PrefixedUlid::from_parts("ibx", 1, 0, seq.try_into()?)?;
    let res = PgPaymentObservations::new(ledger.store.clone(), ledger.at, vec![])?
        .dispatch(
            &ctx,
            id.as_str(),
            PaymentObservationCommand::Receive {
                bytes: JsonObject::encode(&obs)?.canonical()?,
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(matches!(res, PaymentObservationResult::Applied(_)));
    Ok(())
}

pub(super) async fn seed_two_line_invoice(
    ledger: &Ledger,
    currency: CurrencyCode,
    seq: u64,
    inv_ref: &str,
    intent_ref: &str,
    terms_digest: &str,
    lines: [(&str, &str, &str, i64); 2],
) -> Result<(), Box<dyn Error>> {
    for (i, (obl_ref, basis_ref, component_ref, minor)) in lines.iter().enumerate() {
        let obl = RecordObligation {
            billing_account_ref: ACCOUNT.into(),
            obligation_ref: (*obl_ref).into(),
            basis_ref: (*basis_ref).into(),
            customer_ref: "payer-p".into(),
            component_ref: (*component_ref).into(),
            money: Money::new(*minor, currency),
            terms_digest: terms_digest.into(),
            price_version_ref: Some("price-v1".into()),
            tax_snapshot_ref: None,
            due_policy: None,
        };
        accepted(
            &ledger
                .dispatch(seq + i as u64, &format!("obl-{inv_ref}-{i}"), &obl)
                .await?,
        )?;
    }
    let obl_refs: Vec<String> = lines.iter().map(|(r, _, _, _)| (*r).to_owned()).collect();
    accepted(
        &ledger
            .dispatch(
                seq + 2,
                &format!("intent-{inv_ref}"),
                &DeclareSettlementIntent {
                    billing_account_ref: ACCOUNT.into(),
                    business_intent_ref: intent_ref.into(),
                    currency,
                    obligation_refs: obl_refs.clone(),
                    policy_version: "pro_rata_open/1".into(),
                },
            )
            .await?,
    )?;
    accepted(
        &ledger
            .dispatch(
                seq + 3,
                &format!("create-{inv_ref}"),
                &CreateInvoice {
                    billing_account_ref: ACCOUNT.into(),
                    invoice_ref: inv_ref.into(),
                    customer_ref: "payer-p".into(),
                    lines: obl_refs
                        .iter()
                        .map(|r| InvoiceLineInput {
                            obligation_ref: r.clone(),
                            tax_minor: 0,
                            snapshot: None,
                        })
                        .collect(),
                    snapshot: Some(JsonObject::encode(&json!({"invoice": inv_ref}))?),
                },
            )
            .await?,
    )?;
    accepted(
        &ledger
            .dispatch(
                seq + 4,
                &format!("issue-{inv_ref}"),
                &IssueInvoice {
                    billing_account_ref: ACCOUNT.into(),
                    invoice_ref: inv_ref.into(),
                    expected_revision: Some(1),
                },
            )
            .await?,
    )?;
    Ok(())
}
