use super::{ledger::Ledger, storage::Host};
use billium_core::{DecimalId, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_documents::*;
use billium_platform::JsonObject;
use billium_ports::{CommandBus, PortFuture};
use billium_store_pg::{FinancialContext, PgDocumentRendering, PgDocuments, PgStore};
use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct PausedStorage {
    host: Arc<Host>,
    writes: AtomicUsize,
    lost_response: bool,
}

pub(super) async fn status(
    store: &PgStore,
    ctx: &FinancialContext,
    blob: &PrefixedUlid,
) -> Result<String, Box<dyn Error>> {
    let mut tx = store.begin_read(&ctx.scope).await?;
    let status = sqlx::query_scalar("SELECT status FROM billium_document_storage WHERE id=$1")
        .bind(blob.as_str())
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(status)
}

impl DocumentStorage for PausedStorage {
    fn store<'a>(
        &'a self,
        scope: DocumentScope<'a>,
        blob: &'a StoredBlob,
        bytes: &'a [u8],
    ) -> PortFuture<'a, ()> {
        Box::pin(async move {
            self.host.store(scope, blob, bytes).await?;
            self.writes.fetch_add(1, Ordering::SeqCst);
            self.host.started.notify_one();
            self.host.release.notified().await;
            if self.lost_response {
                return Err(ProblemCode::LookupUnavailable.into());
            }
            Ok(())
        })
    }
    fn delete_orphan<'a>(
        &'a self,
        scope: DocumentScope<'a>,
        blob: &'a StoredBlob,
    ) -> PortFuture<'a, bool> {
        self.host.delete_orphan(scope, blob)
    }
    fn issue_read_grant<'a>(
        &'a self,
        scope: DocumentScope<'a>,
        blob: &'a StoredBlob,
        expiry: UtcTimestamp,
    ) -> PortFuture<'a, String> {
        self.host.issue_read_grant(scope, blob, expiry)
    }
}

async fn replacement(
    ledger: &Ledger,
    docs: &PgDocuments,
    original: &LegalDocument,
    number: u64,
) -> Result<VoidAndReissueLegalDocument, Box<dyn Error>> {
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let body: String =
        sqlx::query_scalar("SELECT body FROM billium_document_finalization WHERE id=$1")
            .bind(original.finalization_ref.as_str())
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    let mut basis: DocumentFinalization = JsonObject::parse(body.as_bytes())?.decode()?;
    basis.finalization_ref = super::entity("fin", number)?;
    basis.basis_revision = DecimalId::new(2)?;
    let mut document = super::approve(docs, &ledger.ctx, ledger.at, number, basis, 1).await?;
    document.document_revision = DecimalId::new(2)?;
    Ok(VoidAndReissueLegalDocument {
        original_legal_document_ref: original.legal_document_ref.clone(),
        document,
        reason: "Correct buyer data".into(),
    })
}

pub(super) async fn verify(ledger: &Ledger) -> Result<(), Box<dyn Error>> {
    let docs = PgDocuments::new(ledger.store.clone());
    for (number, pause_render, lost_response) in [
        (6000, true, true),
        (6100, false, true),
        (6200, false, false),
    ] {
        let invoice = super::draft(ledger, &docs, number).await?;
        let issued = docs
            .dispatch(
                &ledger.ctx,
                &format!("storage-issue-{number}"),
                super::command(number + 30, ledger.at, invoice)?,
            )
            .await
            .map_err(|error| error.title)?;
        let original: LegalDocument = super::accepted(&issued)?.decode()?;
        let replacement = replacement(ledger, &docs, &original, number + 40).await?;
        let version = RenderVersion {
            name: "replacement-test".into(),
            version: "1".into(),
            digest: format!("sha256:{}", "a".repeat(64)),
        };
        let host = Arc::new(Host::new(version.clone()));
        let storage = Arc::new(PausedStorage {
            host: host.clone(),
            writes: AtomicUsize::new(0),
            lost_response,
        });
        let service = PgDocumentRendering::new(
            ledger.store.clone(),
            host.clone(),
            storage.clone(),
            host.clone(),
            host.clone(),
        );
        let request = RequestRender {
            legal_document_ref: original.legal_document_ref.clone(),
            template: RenderVersion {
                name: "replacement-race".into(),
                version: if pause_render { "old" } else { "new" }.into(),
                digest: version.digest.clone(),
            },
            renderer: version,
            locale: "en-US".into(),
            asset_refs: vec![],
            retention_pinned_until: None,
        };
        let command = RenderDocument {
            request: super::command(number + 50, ledger.at, request)?,
            completion_id: super::id(number + 51)?,
        };
        let render_key = format!("paused-{number}");
        let (rendered, replaced) =
            tokio::join!(service.dispatch(&ledger.ctx, &render_key, command), async {
                host.started.notified().await;
                let result = docs
                    .dispatch(
                        &ledger.ctx,
                        &format!("replace-{number}"),
                        super::command(number + 41, ledger.at, replacement)?,
                    )
                    .await
                    .map_err(|error| error.title);
                host.release.notify_one();
                result.map_err(Box::<dyn Error>::from)
            });
        super::accepted(&replaced?)?;
        assert_eq!(
            rendered.err().map(|error| error.code()),
            Some(if !pause_render && lost_response {
                ProblemCode::LookupUnavailable
            } else {
                ProblemCode::InvoiceFrozen
            })
        );
        assert_eq!(
            storage.writes.load(Ordering::SeqCst),
            if pause_render { 0 } else { 1 }
        );
        let blob = super::entity("blb", number + 50)?;
        assert_eq!(status(&ledger.store, &ledger.ctx, &blob).await?, "orphaned");
        let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
        let attached: i64 =
            sqlx::query_scalar("SELECT count(*) FROM billium_document_render_blob WHERE id=$1")
                .bind(blob.as_str())
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(attached, 0);
        tx.commit().await?;
        for attempt in 0..3 {
            let result = service
                .dispatch(
                    &ledger.ctx,
                    &format!("cleanup-{number}-{attempt}"),
                    super::command(
                        number + 60 + attempt,
                        ledger.at,
                        CleanupDocumentBlob {
                            blob_ref: blob.clone(),
                            as_of: ledger.at,
                        },
                    )?,
                )
                .await;
            if attempt == 2 {
                assert!(result.map_err(|error| error.title)?.deleted);
            }
        }
    }
    Ok(())
}
