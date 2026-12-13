use super::storage_replacement::status;
use billium_core::{ProblemCode, UtcTimestamp};
use billium_documents::*;
use billium_platform::JsonObject;
use billium_ports::{CommandBus, PortFuture, SemanticQuery};
use billium_store_pg::{FinancialContext, PgDocumentRendering, PgStore};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Default)]
struct Objects {
    stored: BTreeMap<String, StoredBlob>,
    deleted: BTreeSet<String>,
    grants: BTreeMap<String, UtcTimestamp>,
}

pub(super) struct Host {
    version: RenderVersion,
    objects: Mutex<Objects>,
    pub(super) started: tokio::sync::Notify,
    pub(super) release: tokio::sync::Notify,
    delete_calls: AtomicUsize,
    renders: AtomicUsize,
}

impl Host {
    pub(super) fn new(version: RenderVersion) -> Self {
        Self {
            version,
            objects: Mutex::default(),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            delete_calls: AtomicUsize::new(0),
            renders: AtomicUsize::new(0),
        }
    }

    fn fetch_grant(&self, url: &str, at: UtcTimestamp) -> Result<bool, Box<dyn Error>> {
        Ok(self
            .objects
            .lock()
            .map_err(|_| "poisoned")?
            .grants
            .get(url)
            .is_some_and(|expiry| at.inner() < expiry.inner()))
    }
}

impl DocumentRenderer for Host {
    fn version(&self) -> &RenderVersion {
        &self.version
    }
    fn render<'a>(
        &'a self,
        _: DocumentScope<'a>,
        input: &'a RenderDocumentInput,
    ) -> PortFuture<'a, RenderedArtifact> {
        Box::pin(async move {
            self.renders.fetch_add(1, Ordering::SeqCst);
            if input.request.template.version == "old" {
                self.started.notify_one();
                self.release.notified().await;
            }
            Ok(RenderedArtifact {
                content_type: "application/pdf".into(), bytes: b"%PDF-1.4 storage".to_vec(),
                asset_refs: vec!["asset://brand/logo.png".into()],
                diagnostics: JsonObject::parse(br#"{"authorization":"Bearer super.jwt.token","signedLink":"asset://a?sig=secret-signature"}"#)?,
            })
        })
    }
}

impl DocumentStorage for Host {
    fn store<'a>(
        &'a self,
        _: DocumentScope<'a>,
        blob: &'a StoredBlob,
        _: &'a [u8],
    ) -> PortFuture<'a, ()> {
        Box::pin(async move {
            let mut objects = self
                .objects
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?;
            if objects.deleted.contains(blob.blob_ref.as_str()) {
                return Err(ProblemCode::RecoveryRequired.into());
            }
            if let Some(prior) = objects
                .stored
                .insert(blob.blob_ref.to_string(), blob.clone())
            {
                assert_eq!(prior, *blob);
            }
            Ok(())
        })
    }
    fn delete_orphan<'a>(
        &'a self,
        _: DocumentScope<'a>,
        blob: &'a StoredBlob,
    ) -> PortFuture<'a, bool> {
        Box::pin(async move {
            let attempt = self.delete_calls.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                return Ok(false);
            }
            let mut objects = self
                .objects
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?;
            objects.deleted.insert(blob.blob_ref.to_string());
            objects.stored.remove(blob.blob_ref.as_str());
            if attempt == 1 {
                return Err(ProblemCode::LookupUnavailable.into());
            }
            Ok(true)
        })
    }
    fn issue_read_grant<'a>(
        &'a self,
        _: DocumentScope<'a>,
        blob: &'a StoredBlob,
        expiry: UtcTimestamp,
    ) -> PortFuture<'a, String> {
        Box::pin(async move {
            let url = format!("https://storage.local/{}?expires={expiry}", blob.blob_ref);
            self.objects
                .lock()
                .map_err(|_| ProblemCode::LookupUnavailable)?
                .grants
                .insert(url.clone(), expiry);
            Ok(url)
        })
    }
}

impl TaxSnapshotPort for Host {
    fn resolve<'a>(
        &'a self,
        _: DocumentScope<'a>,
        input: &'a RenderDocumentInput,
    ) -> PortFuture<'a, JsonObject> {
        Box::pin(async move { Ok(input.finalization.tax_snapshot.clone()) })
    }
}
impl DocumentDelivery for Host {
    fn channel(&self) -> &str {
        "document-delivery"
    }
}

fn service(store: &PgStore, host: &Arc<Host>) -> PgDocumentRendering {
    PgDocumentRendering::new(
        store.clone(),
        host.clone(),
        host.clone(),
        host.clone(),
        host.clone(),
    )
}

fn render(
    n: u64,
    at: UtcTimestamp,
    input: RequestRender,
) -> Result<RenderDocument, Box<dyn Error>> {
    Ok(RenderDocument {
        request: super::command(n, at, input)?,
        completion_id: super::id(n + 1)?,
    })
}

pub(super) async fn smoke(
    store: &PgStore,
    restart: &PgStore,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    legal: &LegalDocument,
) -> Result<(), Box<dyn Error>> {
    let version = RenderVersion {
        name: "storage-renderer".into(),
        version: "1".into(),
        digest: format!("sha256:{}", "a".repeat(64)),
    };
    let host = Arc::new(Host::new(version.clone()));
    let docs = service(store, &host);
    let mut request = RequestRender {
        asset_refs: vec!["asset://brand/logo.png".into()],
        retention_pinned_until: None,
        legal_document_ref: legal.legal_document_ref.clone(),
        template: RenderVersion {
            name: "storage-test".into(),
            version: "old".into(),
            digest: version.digest.clone(),
        },
        renderer: version,
        locale: "en-US".into(),
    };
    let old = render(1500, at, request.clone())?;
    request.template.version = "new".into();
    let latest = render(1502, at, request.clone())?;
    let (stale, newest) = tokio::join!(docs.dispatch(ctx, "storage-old", old), async {
        host.started.notified().await;
        let newest = docs.dispatch(ctx, "storage-new", latest).await;
        host.release.notify_one();
        newest
    });
    let newest = newest.map_err(|error| error.title)?;
    assert_eq!(stale.map_err(|error| error.title)?, newest);
    let orphan = super::entity("blb", 1500)?;
    assert_eq!(status(store, ctx, &orphan).await?, "orphaned");
    assert!(
        !host
            .objects
            .lock()
            .map_err(|_| "poisoned")?
            .stored
            .contains_key(orphan.as_str())
    );
    assert_eq!(status(store, ctx, &newest.blob.blob_ref).await?, "attached");
    let retained = docs
        .dispatch(
            ctx,
            "retain-attached",
            super::command(
                1510,
                at,
                CleanupDocumentBlob {
                    blob_ref: newest.blob.blob_ref.clone(),
                    as_of: at,
                },
            )?,
        )
        .await
        .map_err(|error| error.title)?;
    assert!(!retained.deleted);
    assert_eq!(host.delete_calls.load(Ordering::SeqCst), 0);
    for (offset, scope) in super::isolation::foreign_scopes(&ctx.scope)?
        .into_iter()
        .enumerate()
    {
        let mut foreign = ctx.clone();
        foreign.scope = scope;
        let mut tx = store.begin_read(&foreign.scope).await?;
        let counts: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM billium_document_storage), (SELECT count(*) FROM billium_document_render_diagnostic)")
            .fetch_one(tx.conn()).await?;
        assert_eq!(counts, (0, 0));
        tx.commit().await?;
        assert!(
            docs.dispatch(
                &foreign,
                "foreign-cleanup",
                super::command(
                    1520 + offset as u64,
                    at,
                    CleanupDocumentBlob {
                        blob_ref: orphan.clone(),
                        as_of: at
                    }
                )?
            )
            .await
            .is_err()
        );
    }
    assert_eq!(host.delete_calls.load(Ordering::SeqCst), 0);
    let cleanup = CleanupDocumentBlob {
        blob_ref: orphan.clone(),
        as_of: at,
    };
    assert!(
        !docs
            .dispatch(
                ctx,
                "cleanup-false",
                super::command(1530, at, cleanup.clone())?
            )
            .await
            .map_err(|error| error.title)?
            .deleted
    );
    assert_eq!(status(store, ctx, &orphan).await?, "deleting");
    assert_eq!(
        docs.dispatch(
            ctx,
            "cleanup-error",
            super::command(1531, at, cleanup.clone())?
        )
        .await
        .err()
        .map(|error| error.code()),
        Some(ProblemCode::LookupUnavailable)
    );
    assert_eq!(status(store, ctx, &orphan).await?, "deleting");
    billium_testkit::TestPg19::shared()?.restart()?;
    let recovered = service(restart, &host);
    let (first, second) = tokio::join!(
        recovered.dispatch(
            ctx,
            "cleanup-recovered-a",
            super::command(1532, at, cleanup.clone())?
        ),
        recovered.dispatch(
            ctx,
            "cleanup-recovered-b",
            super::command(1533, at, cleanup.clone())?
        ),
    );
    assert!(
        first.map_err(|error| error.title)?.deleted && second.map_err(|error| error.title)?.deleted
    );
    assert_eq!(status(restart, ctx, &orphan).await?, "deleted");
    assert!(
        host.objects
            .lock()
            .map_err(|_| "poisoned")?
            .stored
            .contains_key(newest.blob.blob_ref.as_str())
    );
    let expiry: UtcTimestamp = "2099-12-10T00:00:00Z".parse()?;
    request.template.name = "storage-pinned".into();
    request.template.version = "old".into();
    request.retention_pinned_until = Some(expiry);
    let old = render(1540, at, request.clone())?;
    request.template.version = "new".into();
    let latest = render(1542, at, request.clone())?;
    let (older, newer) = tokio::join!(recovered.dispatch(ctx, "pinned-old", old), async {
        host.started.notified().await;
        let newer = recovered.dispatch(ctx, "pinned-new", latest).await;
        host.release.notify_one();
        newer
    });
    assert_eq!(
        older.map_err(|error| error.title)?,
        newer.map_err(|error| error.title)?
    );
    let pinned = super::entity("blb", 1540)?;
    let before = host.delete_calls.load(Ordering::SeqCst);
    assert!(
        !recovered
            .dispatch(
                ctx,
                "pinned-retain",
                super::command(
                    1544,
                    at,
                    CleanupDocumentBlob {
                        blob_ref: pinned.clone(),
                        as_of: at
                    }
                )?
            )
            .await
            .map_err(|error| error.title)?
            .deleted
    );
    assert_eq!(host.delete_calls.load(Ordering::SeqCst), before);
    assert!(
        recovered
            .dispatch(
                ctx,
                "pinned-expired",
                super::command(
                    1545,
                    expiry,
                    CleanupDocumentBlob {
                        blob_ref: pinned,
                        as_of: expiry
                    }
                )?
            )
            .await
            .map_err(|error| error.title)?
            .deleted
    );
    request.template.name = "storage-forbidden".into();
    request.asset_refs = vec!["https://evil/logo?token=topsecret123".into()];
    let count = host.renders.load(Ordering::SeqCst);
    assert_eq!(
        recovered
            .dispatch(ctx, "asset-denied", render(1550, at, request.clone())?)
            .await
            .err()
            .map(|error| error.code()),
        Some(ProblemCode::ValidationInvalid)
    );
    assert_eq!(host.renders.load(Ordering::SeqCst), count);
    let mut tx = restart.begin_read(&ctx.scope).await?;
    let diagnostic: String = sqlx::query_scalar(
        "SELECT body FROM billium_document_render_diagnostic WHERE request_id=$1",
    )
    .bind(super::entity("rnd", 1550)?.as_str())
    .fetch_one(tx.conn())
    .await?;
    assert!(diagnostic.contains("[REDACTED]"));
    assert!(!diagnostic.contains("topsecret123"));
    let diagnostics: Vec<String> =
        sqlx::query_scalar("SELECT diagnostics FROM billium_document_storage")
            .fetch_all(tx.conn())
            .await?;
    assert!(
        diagnostics
            .iter()
            .all(|body| !body.contains("super.jwt.token") && !body.contains("secret-signature"))
    );
    tx.commit().await?;

    let grant = recovered
        .execute(
            &ctx.scope,
            ReadRender {
                at,
                selector: RenderSelector {
                    document_ref: legal.legal_document_ref.clone(),
                    template_id: "storage-test".into(),
                    locale: "en-US".into(),
                    ttl_seconds: Some(billium_core::DecimalId::new(60)?),
                    render_request_ref: None,
                },
            },
        )
        .await
        .map_err(|error| error.title)?
        .ok_or("missing grant")?;
    assert_eq!(
        grant.expires_at.inner().as_second() - at.inner().as_second(),
        60
    );
    let before = format!(
        "{:.6}",
        at.inner().checked_add(std::time::Duration::from_secs(30))?
    )
    .parse()?;
    let after = format!(
        "{:.6}",
        at.inner().checked_add(std::time::Duration::from_secs(61))?
    )
    .parse()?;
    assert!(host.fetch_grant(&grant.temporary_url, before)?);
    assert!(!host.fetch_grant(&grant.temporary_url, after)?);
    Ok(())
}
