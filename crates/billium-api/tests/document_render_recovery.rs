//! PG19 + signed HTTP integration checks for E44c (Z50/Z51): restore rendered
//! output by `legalDocumentRef` and template coordinates, distinguish missing
//! reader, pending render, and ready file, match ref/type/size/digest, re-grant
//! after expiry for byte-identical downloads, and refuse foreign seller F with
//! no leaked details.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use billium_api::{HostOperations, router_with_documents, router_with_remote_operations};
use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_documents::{
    DocumentCommand, ReadLegalDocument, ReadRender, RenderDocument, RenderSelector, RenderVersion,
    RequestRender,
};
use billium_ledger::ReadInvoice;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{PgDocumentRendering, PgDocuments, TenantScope};
use billium_testkit::TestPg19;
use serde_json::json;

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
#[expect(dead_code, reason = "shared test helper module")]
#[path = "../../billium-store-pg/tests/support/receivables.rs"]
mod receivables;
#[path = "support/render_fixture.rs"]
mod render_fixture;
#[path = "support/signed_request.rs"]
mod signed_request;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

use render_fixture::{
    BYTES, DIGEST, GrantStore, INST, Res, SELLER_F, SELLER_P, id, kp, make_host, now_utc,
    post_read, seed_issued_invoice,
};

#[tokio::test]
async fn read_render_recovers_same_bytes_after_interrupt_expiry_and_denies_foreign() -> Res {
    let pg = TestPg19::shared()?;
    let fx = support::Fixture::install(pg).await?;
    let (_, store) = fx.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, INST, SELLER_P, "test")?;
    let scope_f = TenantScope::new(support::TENANT, INST, SELLER_F, "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    let mut tx = store.begin_write(&scope_p).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000002',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'documents','accepting',1,1,1)",
    )
    .execute(tx.conn())
    .await?;
    tx.commit().await?;

    let at: UtcTimestamp = "2026-12-01T10:00:00Z".parse()?;
    let ctx_p = receivables::context(&scope_p)?;
    let legal = seed_issued_invoice(&store, &ctx_p, at).await?;
    assert_eq!(legal.number.legal_number, "INV-2026-000001");
    let docs = PgDocuments::new(store.clone());

    let renderer = RenderVersion {
        name: "pdf".into(),
        version: "1.0.0".into(),
        digest: DIGEST.into(),
    };
    let template = RenderVersion {
        name: "invoice-v1".into(),
        version: "1.0".into(),
        digest: DIGEST.into(),
    };
    let gs = Arc::new(GrantStore::new(
        renderer.clone(),
        legal.number.legal_number.clone(),
    ));
    let mk_render = |s: &billium_store_pg::PgStore| {
        PgDocumentRendering::new(s.clone(), gs.clone(), gs.clone(), gs.clone(), gs.clone())
    };
    let (client_sign, _) = kp(21, "client");
    let (_, srv_ver) = kp(22, "server");
    let no_reader_app = router_with_remote_operations(
        make_host(store.clone(), scope_p.clone(), 21, 22),
        HostOperations::default(),
    )?;
    let app_p = router_with_documents(
        make_host(store.clone(), scope_p.clone(), 21, 22),
        mk_render(&store),
    );
    let app_f = router_with_documents(
        make_host(store.clone(), scope_f.clone(), 21, 22),
        mk_render(&store),
    );
    let base_sel = json!({
        "documentRef": legal.legal_document_ref,
        "templateId": "invoice-v1",
        "locale": "ru-RU",
        "ttlSeconds": "1"
    });

    // State 1: no reader configured -> 400 billium.schema.unsupported, no result leaked.
    let (st, v) = post_read(
        &no_reader_app,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_P,
        base_sel.clone(),
    )
    .await?;
    assert_eq!(
        (st, v["code"].as_str(), v.get("result")),
        (400, Some("billium.schema.unsupported"), None)
    );

    // Z51: interrupt during file preparation (first storage upload fails).
    let req = RequestRender {
        asset_refs: vec![],
        retention_pinned_until: None,
        legal_document_ref: legal.legal_document_ref.clone(),
        template,
        renderer,
        locale: "ru-RU".into(),
    };
    let render_cmd = |n| -> Res<RenderDocument> {
        Ok(RenderDocument {
            request: DocumentCommand {
                id: id("cmd", n)?,
                at,
                input: req.clone(),
            },
            completion_id: id("cmd", n + 1)?,
        })
    };
    let rendering = mk_render(&store);
    assert_eq!(
        rendering
            .dispatch(&ctx_p, "rnd-z51", render_cmd(20)?)
            .await
            .err()
            .map(|p| p.code()),
        Some(ProblemCode::LookupUnavailable)
    );

    // State 2: pending render -> Ok(None) on port, 403 billium.auth.denied on HTTP (no details).
    let mk_sel = || RenderSelector {
        document_ref: legal.legal_document_ref.clone(),
        template_id: "invoice-v1".into(),
        locale: "ru-RU".into(),
        ttl_seconds: DecimalId::new(60).ok(),
        render_request_ref: None,
    };
    assert!(
        rendering
            .execute(
                &scope_p,
                ReadRender {
                    selector: mk_sel(),
                    at: now_utc()?,
                },
            )
            .await
            .map_err(|p| p.title)?
            .is_none()
    );
    let (st, v) = post_read(
        &app_p,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_P,
        base_sel.clone(),
    )
    .await?;
    assert_eq!(
        (st, v["code"].as_str(), v.get("result")),
        (403, Some("billium.auth.denied"), None)
    );
    let inv = store
        .execute(
            &scope_p,
            ReadInvoice {
                account: "acct-p".into(),
                reference: "inv-z51".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!((inv.open.minor, inv.status.as_str()), (31_500, "issued"));

    // Restart PG19, finish render -> State 3: ready file with verified metadata.
    pg.restart()?;
    let (_, store2) = fx.connect().await?;
    let rendering2 = mk_render(&store2);
    let ready = rendering2
        .dispatch(&ctx_p, "rnd-z51", render_cmd(22)?)
        .await
        .map_err(|p| p.title)?;
    let (st1, r1) = post_read(
        &app_p,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_P,
        base_sel.clone(),
    )
    .await?;
    assert_eq!(st1, 200);
    assert_eq!(r1["schema"], "documents.render.read.v1");
    let res1 = &r1["result"];
    assert_eq!(
        res1["legalDocumentRef"].as_str(),
        Some(legal.legal_document_ref.as_str())
    );
    assert_eq!(
        res1["renderRequestRef"].as_str(),
        Some(ready.render_request_ref.as_str())
    );
    assert_eq!(res1["contentType"].as_str(), Some("application/pdf"));
    assert_eq!(res1["byteSize"].as_str(), Some("16"));
    assert_eq!(res1["outputDigest"].as_str(), Some(DIGEST));
    let url1 = res1["temporaryUrl"].as_str().ok_or("missing url1")?;
    let bytes1 = gs.download(url1, now_utc()?).map_err(|e| e.to_owned())?;
    assert_eq!(bytes1, BYTES);

    // Wrong template -> 403 without details.
    let mut wrong_tpl = base_sel.clone();
    wrong_tpl["templateId"] = json!("invoice-v999");
    let (st, v) = post_read(
        &app_p,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_P,
        wrong_tpl,
    )
    .await?;
    assert_eq!(
        (st, v["code"].as_str(), v.get("result")),
        (403, Some("billium.auth.denied"), None)
    );

    // Expire grant1, re-authorize grant2 -> new URL, same blobRef/digest/size/bytes, no re-render.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(gs.download(url1, now_utc()?), Err("expired_grant"));
    let (st2, r2) = post_read(
        &app_p,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_P,
        base_sel.clone(),
    )
    .await?;
    assert_eq!(st2, 200);
    let res2 = &r2["result"];
    let url2 = res2["temporaryUrl"].as_str().ok_or("missing url2")?;
    assert_ne!(url1, url2);
    for field in [
        "legalDocumentRef",
        "blobRef",
        "contentType",
        "byteSize",
        "outputDigest",
    ] {
        assert_eq!(res2[field], res1[field], "{field}");
    }
    assert_eq!(
        gs.download(url2, now_utc()?).map_err(|e| e.to_owned())?,
        bytes1
    );

    // Foreign buyer/seller F: denied without details on P router, F router, and direct query.
    let (st, v) = post_read(
        &app_p,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_F,
        base_sel.clone(),
    )
    .await?;
    assert_eq!(
        (st, v["code"].as_str(), v.get("result")),
        (401, Some("billium.auth.unauthenticated"), None)
    );
    let mut saved_sel = base_sel;
    saved_sel["renderRequestRef"] = json!(ready.render_request_ref);
    let (st, v) = post_read(
        &app_f,
        &client_sign,
        &srv_ver,
        support::TENANT,
        SELLER_F,
        saved_sel,
    )
    .await?;
    assert_eq!(
        (st, v["code"].as_str(), v.get("result")),
        (403, Some("billium.auth.denied"), None)
    );
    assert!(
        rendering2
            .execute(
                &scope_f,
                ReadRender {
                    selector: mk_sel(),
                    at: now_utc()?,
                },
            )
            .await
            .map_err(|p| p.title)?
            .is_none()
    );
    assert_eq!(
        docs.execute(&scope_f, ReadLegalDocument(legal.legal_document_ref))
            .await
            .map_err(|p| p.title)?,
        None
    );

    // Exact counts: 1 doc, 1 render request, 1 blob, 2 renders (failed+ok), 2 grants.
    let mut rd = store2.begin_read(&scope_p).await?;
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_document_legal),
                (SELECT count(*) FROM billium_document_render_request),
                (SELECT count(*) FROM billium_document_render_blob)",
    )
    .fetch_one(rd.conn())
    .await?;
    rd.commit().await?;
    assert_eq!(counts, (1, 1, 1));
    assert_eq!(gs.renders.load(Ordering::Relaxed), 2);
    assert_eq!(gs.next_grant.load(Ordering::Relaxed), 3);
    Ok(())
}
