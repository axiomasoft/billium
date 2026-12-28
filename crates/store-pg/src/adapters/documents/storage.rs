use billium_core::{PrefixedUlid, ProblemCode, ProblemDetails, UtcTimestamp};
use billium_documents::{CleanupDocumentBlob, DocumentBlobCleanup, DocumentCommand, StoredBlob};
use billium_platform::{AppliedCommand, FinancialCommand, JsonObject, OperationClass};
use billium_ports::{CommandBus, PortFuture};
use serde::{Deserialize, Serialize};

use super::{
    DocumentMutation, accepted, decode,
    render_workflow::{PgDocumentRendering, outcome, spi_scope},
};
use crate::{
    FinancialContext, TenantTx,
    adapters::{query::problem, receipt::unavailable, receivables::part_id},
};

#[derive(Serialize, Deserialize)]
pub(super) struct StorageResult {
    pub(super) blob: Option<StoredBlob>,
    pub(super) deleted: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct RecordUpload {
    pub(super) request: PrefixedUlid,
    pub(super) blob: StoredBlob,
    pub(super) pinned_until: Option<UtcTimestamp>,
    pub(super) diagnostics: JsonObject,
    pub(super) complete: bool,
}

pub(super) async fn current_request(
    tx: &mut TenantTx,
    request: &PrefixedUlid,
) -> Result<bool, ProblemCode> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM billium_document_render_request newer
         WHERE newer.document_id=r.document_id AND newer.template_id=r.template_id
         AND newer.locale=r.locale AND newer.request_order>r.request_order)
         AND NOT EXISTS(SELECT 1 FROM billium_document_replacement replaced
                        WHERE replaced.original_id=r.document_id)
         FROM billium_document_render_request r WHERE r.id=$1",
    )
    .bind(request.as_str())
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?
    .ok_or(ProblemCode::ReferenceUnknown)
}

pub(super) async fn lock_document(
    tx: &mut TenantTx,
    request: &PrefixedUlid,
) -> Result<(), ProblemCode> {
    sqlx::query_scalar::<_, String>(
        "SELECT d.id FROM billium_document_legal d JOIN billium_document_render_request r
         ON r.document_id=d.id WHERE r.id=$1 FOR UPDATE OF d",
    )
    .bind(request.as_str())
    .fetch_optional(tx.conn())
    .await
    .map_err(unavailable)?
    .ok_or(ProblemCode::ReferenceUnknown)?;
    Ok(())
}

impl DocumentMutation for RecordUpload {
    const KIND: &'static str = "documents.storage.upload.v1";
    const CLASS: OperationClass = OperationClass::FrozenIntentCompletion;

    async fn apply(
        self,
        tx: &mut TenantTx,
        _: &FinancialCommand,
        _: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        lock_document(tx, &self.request).await?;
        let current = current_request(tx, &self.request).await?;
        sqlx::query(
            "INSERT INTO billium_document_storage(id,request_id,status,pinned_until,body,diagnostics)
             VALUES($1,$2,$6,$3::text::timestamptz,$4,$5) ON CONFLICT(id) DO NOTHING",
        ).bind(self.blob.blob_ref.as_str()).bind(self.request.as_str())
            .bind(self.pinned_until.map(|at| at.to_string()))
            .bind(JsonObject::encode(&self.blob)?.canonical()?)
            .bind(billium_documents::redact_render_diagnostics(&self.diagnostics)?.canonical()?)
            .bind(if current { "uploading" } else { "orphaned" })
            .execute(tx.conn()).await.map_err(unavailable)?;
        let (body, status): (String, String) = sqlx::query_as(
            "SELECT body,status FROM billium_document_storage WHERE id=$1 FOR UPDATE",
        )
        .bind(self.blob.blob_ref.as_str())
        .fetch_one(tx.conn())
        .await
        .map_err(unavailable)?;
        if decode::<StoredBlob>(&body)? != self.blob {
            return Err(ProblemCode::IdempotencyConflict);
        }
        if matches!(status.as_str(), "deleting" | "deleted") {
            return Err(ProblemCode::RecoveryRequired);
        }
        if self.complete && status == "uploading" {
            sqlx::query("UPDATE billium_document_storage SET status=$2 WHERE id=$1")
                .bind(self.blob.blob_ref.as_str())
                .bind(if current { "uploaded" } else { "orphaned" })
                .execute(tx.conn())
                .await
                .map_err(unavailable)?;
        }
        accepted(
            "documents.storage.recorded",
            &StorageResult {
                blob: Some(self.blob),
                deleted: false,
            },
        )
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct RenderFailure {
    pub(super) request: PrefixedUlid,
}

impl DocumentMutation for RenderFailure {
    const KIND: &'static str = "documents.render.failure.v1";
    const CLASS: OperationClass = OperationClass::FrozenIntentCompletion;

    async fn apply(
        self,
        tx: &mut TenantTx,
        _: &FinancialCommand,
        _: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        sqlx::query(
            "INSERT INTO billium_document_render_diagnostic(request_id,body)
            VALUES($1,'{\"failure\":\"[REDACTED]\"}') ON CONFLICT(request_id) DO NOTHING",
        )
        .bind(self.request.as_str())
        .execute(tx.conn())
        .await
        .map_err(unavailable)?;
        accepted(
            "documents.render.failed",
            &StorageResult {
                blob: None,
                deleted: false,
            },
        )
    }
}

#[derive(Serialize, Deserialize)]
struct DeleteBlob {
    input: CleanupDocumentBlob,
    complete: bool,
}

impl DocumentMutation for DeleteBlob {
    const KIND: &'static str = "documents.storage.delete.v1";
    const CLASS: OperationClass = OperationClass::FrozenIntentCompletion;

    async fn apply(
        self,
        tx: &mut TenantTx,
        command: &FinancialCommand,
        at: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        if self.input.blob_ref.prefix() != "blb" || self.input.as_of.inner() > at.inner() {
            return Err(ProblemCode::ValidationInvalid);
        }
        let (body, status, eligible): (String, String, bool) = sqlx::query_as(
            "SELECT body,status,(pinned_until IS NULL OR pinned_until<=$2::text::timestamptz)
             FROM billium_document_storage WHERE id=$1 FOR UPDATE",
        )
        .bind(self.input.blob_ref.as_str())
        .bind(self.input.as_of.to_string())
        .fetch_optional(tx.conn())
        .await
        .map_err(unavailable)?
        .ok_or(ProblemCode::ReferenceUnknown)?;
        let blob = decode(&body)?;
        if status == "deleted" {
            return accepted(
                "documents.storage.deleted",
                &StorageResult {
                    blob: Some(blob),
                    deleted: true,
                },
            );
        }
        if !eligible || !matches!(status.as_str(), "orphaned" | "deleting") {
            return accepted(
                "documents.storage.retained",
                &StorageResult {
                    blob: None,
                    deleted: false,
                },
            );
        }
        if self.complete && status != "deleting" {
            return Err(ProblemCode::RecoveryRequired);
        }
        sqlx::query("UPDATE billium_document_storage SET status=$2 WHERE id=$1")
            .bind(self.input.blob_ref.as_str())
            .bind(if self.complete { "deleted" } else { "deleting" })
            .execute(tx.conn())
            .await
            .map_err(unavailable)?;
        let mut result = accepted(
            "documents.storage.cleanup",
            &StorageResult {
                blob: Some(blob),
                deleted: self.complete,
            },
        )?;
        result.events.push(billium_platform::OutboxEvent {
            id: crate::adapters::control_receipt::with_prefix(command.id(), "evt")?,
            topic: if self.complete {
                "documents.storage.deleted.v1"
            } else {
                "documents.storage.deleting.v1"
            }
            .into(),
            occurred_at: at,
            payload: result.body.clone(),
        });
        Ok(result)
    }
}

impl PgDocumentRendering {
    pub(super) async fn storage_command<C: DocumentMutation>(
        &self,
        ctx: &FinancialContext,
        root: &PrefixedUlid,
        at: UtcTimestamp,
        part: i32,
        key: &str,
        input: C,
    ) -> Result<StorageResult, ProblemDetails> {
        let claim = FinancialCommand::new(root.clone(), b"{}")?;
        let id = part_id(&claim, "cmd", part, at)?;
        outcome(
            self.documents
                .dispatch(ctx, key, DocumentCommand { id, at, input })
                .await?,
        )
    }

    pub(super) async fn upload_allowed(
        &self,
        ctx: &FinancialContext,
        blob: &StoredBlob,
    ) -> Result<bool, ProblemDetails> {
        let mut tx = self
            .documents
            .store
            .begin_read(&ctx.scope)
            .await
            .map_err(problem)?;
        let status: String =
            sqlx::query_scalar("SELECT status FROM billium_document_storage WHERE id=$1")
                .bind(blob.blob_ref.as_str())
                .fetch_one(tx.conn())
                .await
                .map_err(unavailable)?;
        tx.commit().await.map_err(problem)?;
        if matches!(status.as_str(), "deleting" | "deleted") {
            return Err(ProblemCode::RecoveryRequired.into());
        }
        Ok(status != "orphaned")
    }
}

impl CommandBus<DocumentCommand<CleanupDocumentBlob>> for PgDocumentRendering {
    type Context = FinancialContext;
    type Receipt = DocumentBlobCleanup;

    fn dispatch<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        key: &'a str,
        command: DocumentCommand<CleanupDocumentBlob>,
    ) -> PortFuture<'a, Self::Receipt> {
        Box::pin(async move {
            let input = command.input;
            let claim = self
                .storage_command(
                    ctx,
                    &command.id,
                    command.at,
                    0,
                    key,
                    DeleteBlob {
                        input: input.clone(),
                        complete: false,
                    },
                )
                .await?;
            let Some(blob) = claim.blob else {
                return Ok(DocumentBlobCleanup {
                    blob_ref: input.blob_ref,
                    deleted: false,
                });
            };
            if claim.deleted {
                return Ok(DocumentBlobCleanup {
                    blob_ref: input.blob_ref,
                    deleted: true,
                });
            }
            let deleted = self
                .storage
                .delete_orphan(spi_scope(&ctx.scope), &blob)
                .await
                .map_err(|error| error.code())?;
            if deleted {
                self.storage_command(
                    ctx,
                    &command.id,
                    command.at,
                    1,
                    &format!("storage-deleted:{key}"),
                    DeleteBlob {
                        input: input.clone(),
                        complete: true,
                    },
                )
                .await?;
            }
            Ok(DocumentBlobCleanup {
                blob_ref: input.blob_ref,
                deleted,
            })
        })
    }
}
