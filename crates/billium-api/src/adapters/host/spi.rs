use std::sync::Arc;

use axum::{Extension, Router};
use billium_documents::DocumentCommand;
use billium_execution::{
    ArchivedCallback, DispatchExternalRefund, DispatchPayment, ExecutionCommand,
    ExternalRefundRequest, InvoicePaymentRequest, PaymentIntent, ProviderOperation,
    ReadExternalRefund, ReadInvoicePayment, ReadPartialSettlement, ReadRefundCapacity,
    ReduceCallback, RegisterMerchant, ReserveRefundHold, ResolveExecutionHold,
};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    ConfiguredRender, ExecutionContext, PgDocumentRendering, PgExecution, PgRefundHold,
    RenderCoordinates,
};
use serde::Deserialize;
use serde_json::Value;

use super::{
    CommandRequest, LedgerHost, Outcome, decode, documents, identity, mount, receipt, response,
};

/// Optional SPI entry points and the namespace granted to the signed caller.
#[derive(Default)]
pub struct HostSpi {
    /// Consent and dunning services with the caller's scoped authority.
    pub collection: Option<(
        billium_store_pg::PgCollection,
        billium_store_pg::PgDunning,
        ExecutionContext,
    )>,
    /// Execution service and its authorized namespace and management privilege.
    pub execution: Option<(PgExecution, ExecutionContext)>,
    /// Document rendering, delivery and scoped reads.
    pub rendering: Option<PgDocumentRendering>,
}

impl HostSpi {
    pub(in crate::adapters) fn mount(
        self,
        mut router: Router<Arc<LedgerHost>>,
    ) -> Router<Arc<LedgerHost>> {
        if let Some(collection) = self.collection {
            router = super::collection::routes(router, collection);
        }
        if let Some(execution) = self.execution {
            let execution = Arc::new(execution);
            let query_execution = execution.clone();
            router = mount(
                router,
                "/billium/v1/sellers/{sellerRef}/execution-commands",
                "execution.host.command.v1",
                true,
                move |host, body| {
                    let execution = execution.clone();
                    Box::pin(async move { payment(host, &execution, body).await })
                },
            );
            router = mount(
                router,
                "/billium/v1/sellers/{sellerRef}/execution-queries",
                "execution.host.query.v1",
                false,
                move |host, body| {
                    let execution = query_execution.clone();
                    Box::pin(async move { payment_query(host, &execution, body).await })
                },
            );
        }
        if let Some(rendering) = self.rendering {
            let rendering = Arc::new(rendering);
            let reader: Arc<documents::RenderReader> = rendering.clone();
            router = mount(
                router,
                "/billium/v1/sellers/{sellerRef}/render-commands",
                "documents.host.render.v1",
                true,
                move |host, body| {
                    let rendering = rendering.clone();
                    Box::pin(async move { render(host, &rendering, body).await })
                },
            )
            .layer(Extension(reader));
        }
        router
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "operation",
    content = "input",
    rename_all = "camelCase",
    deny_unknown_fields
)]
enum PaymentCommand {
    RegisterMerchant(RegisterMerchant),
    Reserve(PaymentIntent),
    ReserveInvoicePayment(InvoicePaymentRequest),
    Dispatch(ProviderOperation),
    ReserveRefundHold(ReserveRefundHold),
    DispatchExternalRefund(ExternalRefundRequest),
    ArchiveCallback(ArchivedCallback),
    ReduceCallback(ReduceCallback),
    ResolveHold(ResolveExecutionHold),
}

#[derive(Deserialize)]
struct QueryRequest<Q> {
    query: Q,
}

#[expect(
    clippy::enum_variant_names,
    reason = "wire tag names match Read* query operations"
)]
#[derive(Deserialize)]
#[serde(
    tag = "operation",
    content = "input",
    rename_all = "camelCase",
    deny_unknown_fields
)]
enum PaymentQuery {
    ReadInvoicePayment(ReadInvoicePayment),
    ReadPartialSettlement(ReadPartialSettlement),
    ReadRefundCapacity(ReadRefundCapacity),
    ReadExternalRefund(ReadExternalRefund),
}

async fn payment_query(
    host: &LedgerHost,
    (service, context): &(PgExecution, ExecutionContext),
    body: Value,
) -> Outcome {
    let QueryRequest { query } = decode(body)?;
    match query {
        PaymentQuery::ReadInvoicePayment(input) => {
            let view = service.execute(context, input).await?;
            response(host, "execution.invoice_payment.view.v1", view)
        }
        PaymentQuery::ReadPartialSettlement(input) => {
            let view = service.execute(context, input).await?;
            response(host, "execution.partial_settlement.view.v1", view)
        }
        PaymentQuery::ReadRefundCapacity(input) => {
            let view = service
                .store()
                .execute(&context.financial().scope, input)
                .await?;
            response(host, "execution.refund_capacity.view.v1", view)
        }
        PaymentQuery::ReadExternalRefund(input) => {
            let view = service.execute(context, input).await?;
            response(host, "execution.external_refund.view.v1", view)
        }
    }
}

async fn payment(
    host: &LedgerHost,
    (service, context): &(PgExecution, ExecutionContext),
    body: Value,
) -> Outcome {
    let CommandRequest {
        command_key,
        command,
    } = decode(body)?;
    let (id, at) = identity()?;
    macro_rules! dispatch {
        ($input:expr) => {
            service
                .dispatch(
                    context,
                    &command_key,
                    ExecutionCommand {
                        id,
                        at,
                        input: $input,
                    },
                )
                .await?
        };
    }
    let result = match command {
        PaymentCommand::RegisterMerchant(input) => dispatch!(input),
        PaymentCommand::Reserve(input) => dispatch!(input),
        PaymentCommand::ReserveInvoicePayment(input) => dispatch!(input),
        PaymentCommand::ArchiveCallback(input) => dispatch!(input),
        PaymentCommand::ReduceCallback(input) => dispatch!(input),
        PaymentCommand::ResolveHold(input) => dispatch!(input),
        PaymentCommand::ReserveRefundHold(input) => {
            let holds = PgRefundHold::with_approved_policy(
                service.store().clone(),
                service.approved_refund_policy(),
            )?;
            holds
                .dispatch(
                    context.financial(),
                    &command_key,
                    ExecutionCommand { id, at, input },
                )
                .await?
        }
        PaymentCommand::DispatchExternalRefund(input) => {
            service
                .dispatch(
                    context,
                    &command_key,
                    DispatchExternalRefund {
                        command: ExecutionCommand { id, at, input },
                        outcome_id: identity()?.0,
                    },
                )
                .await?
        }
        PaymentCommand::Dispatch(input) => {
            service
                .dispatch(
                    context,
                    &command_key,
                    DispatchPayment {
                        command: ExecutionCommand { id, at, input },
                        outcome_id: identity()?.0,
                    },
                )
                .await?
        }
    };
    receipt(host, result)
}

#[derive(Deserialize)]
#[serde(
    tag = "operation",
    content = "input",
    rename_all = "camelCase",
    deny_unknown_fields
)]
enum RenderCommand {
    CleanupDocumentBlob(billium_documents::CleanupDocumentBlob),
    RequestRender(RenderCoordinates),
    RecordDeliveryAttempt(billium_documents::RecordDocumentDeliveryAttempt),
}

async fn render(host: &LedgerHost, service: &PgDocumentRendering, body: Value) -> Outcome {
    let CommandRequest {
        command_key,
        command,
    } = decode(body)?;
    let context = &host.context.financial;
    let (id, at) = identity()?;
    match command {
        RenderCommand::CleanupDocumentBlob(input) => {
            let result = service
                .dispatch(context, &command_key, DocumentCommand { id, at, input })
                .await?;
            response(host, "documents.storage.cleanup.v1", result)
        }
        RenderCommand::RequestRender(input) => {
            let ready = service
                .dispatch(
                    context,
                    &command_key,
                    ConfiguredRender {
                        request: DocumentCommand { id, at, input },
                        completion_id: identity()?.0,
                    },
                )
                .await?;
            response(host, "documents.render.ready.v1", ready)
        }
        RenderCommand::RecordDeliveryAttempt(input) => {
            let attempt = service
                .dispatch(context, &command_key, DocumentCommand { id, at, input })
                .await?;
            response(host, "documents.delivery.queued.v1", attempt)
        }
    }
}
