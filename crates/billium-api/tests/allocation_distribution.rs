//! PG19 + signed HTTP integration test for E48a:
//! publishes allocation distribution v1 over E43 charge-line obligations,
//! enforces cash conservation and split fulfillment policy (Z54),
//! preserves exact A/B links, versions, and single-payment counts across restart (Z55/Z56),
//! compares legacy single-line read with v1, rejects unknown/missing versions,
//! flags quarantined callbacks as discrepancy, and enforces cross-seller RLS isolation.

use std::sync::Arc;

use billium_core::UtcTimestamp;
use billium_execution::{ExecutionCommand, PaymentAction, RegisterMerchant};
use billium_ledger::{
    ALLOCATION_DISTRIBUTION_SCHEMA_V1, AllocationDistributionV1, AllocationReconciliationStatus,
    LegacyComparison, format_charge_line_basis,
};
use billium_ports::CommandBus;
use billium_store_pg::{ExecutionContext, PgExecution, PgPricing, TenantScope};
use billium_testkit::TestPg19;
use serde_json::json;

#[path = "../../billium-store-pg/tests/support/active_session.rs"]
mod active_session;
#[expect(dead_code, reason = "shared test helper module")]
#[path = "support/confirmation_fixture.rs"]
mod cf;
#[path = "support/distribution_fixture.rs"]
mod df;
#[expect(dead_code, reason = "shared test helper module")]
#[path = "support/payment_fixture.rs"]
mod pf;
#[path = "../../billium-store-pg/tests/support/quotes.rs"]
mod quotes;
#[expect(dead_code, reason = "shared test helper module")]
#[path = "../../billium-store-pg/tests/support/receivables.rs"]
mod receivables;
#[path = "support/signed_request.rs"]
mod signed_request;
#[path = "../../billium-store-pg/tests/support/mod.rs"]
mod support;

use cf::{VerifyingProvider, archive_and_reduce, make_charge, now_plus};
use df::{
    allocate_line, capture_and_apply_obs, query_dist, router_with_receivables, seed_basis_invoice,
};
use pf::{
    INST, NS, QualifiedHost, Res, SELLER_F, SELLER_P, accepted, id, kp, lease, merchant, rub,
};

#[tokio::test]
async fn e48a_distribution_v1_z54_z55_z56_legacy_and_version_guards() -> Res {
    let pg = TestPg19::shared()?;
    let fx = support::Fixture::install(pg).await?;
    let (_, store) = fx.connect().await?;
    let scope_p = TenantScope::new(support::TENANT, INST, SELLER_P, "test")?;
    let scope_f = TenantScope::new(support::TENANT, INST, SELLER_F, "test")?;
    active_session::install_active_session(pg, &store, &scope_p).await?;
    let mut setup = store.begin_write(&scope_p).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000002',$1,'inst','execution','accepting',1,1,1),
                ('mod_01J00000000000000000000003',$1,'inst','rating','accepting',1,2,1)",
    )
    .bind(support::TENANT)
    .execute(setup.conn())
    .await?;
    setup.commit().await?;

    let at: UtcTimestamp = "2026-12-27T10:00:00Z".parse()?;
    let dl = now_plus(3600)?;
    let fin_p = receivables::context(&scope_p)?;
    let fin_f = receivables::context(&scope_f)?;
    let pricing = PgPricing::new(store.clone());
    let booked_q8 = quotes::book_q8(&pricing, &scope_p, "acct-p", "e48-q8", 1000, at).await?;
    let chg_id = booked_q8.charge_id.ok_or("missing booked charge_id")?;
    let basis_a = format_charge_line_basis(&chg_id, "site-a-point-2")?;
    let basis_b = format_charge_line_basis(&chg_id, "site-b-point-5")?;

    let dummy_digest = format!("sha256:{}", "a".repeat(64));
    seed_basis_invoice(
        &store,
        &fin_p,
        at,
        10,
        "inv-q8",
        &booked_q8.revision_digest,
        &[
            ("obl-a", &basis_a, "site-a-point-2", 12_000),
            ("obl-b", &basis_b, "site-b-point-5", 19_500),
        ],
    )
    .await?;
    seed_basis_invoice(
        &store,
        &fin_p,
        at,
        30,
        "inv-split",
        &dummy_digest,
        &[
            ("obl-sa", "basis-sa", "site", 12_000),
            ("obl-sb", "basis-sb", "site", 19_500),
        ],
    )
    .await?;
    seed_basis_invoice(
        &store,
        &fin_p,
        at,
        50,
        "inv-full",
        &dummy_digest,
        &[
            ("obl-fa", "basis-fa", "site", 12_000),
            ("obl-fb", "basis-fb", "site", 19_500),
        ],
    )
    .await?;
    seed_basis_invoice(
        &store,
        &fin_p,
        at,
        70,
        "inv-single",
        &dummy_digest,
        &[("obl-s", "basis-s", "site", 12_000)],
    )
    .await?;

    let wr = Arc::new(QualifiedHost(lease("2099-12-01T00:00:00Z")?));
    let provider = Arc::new(VerifyingProvider::default());
    let mk_exec = |s, w: Option<Arc<QualifiedHost>>| {
        PgExecution::new(s, w.map(|h| h as _))
            .with_driver(provider.clone())
            .with_callback_verifier(provider.clone())
            .with_allowed_methods(vec!["card".into(), "sbp".into()])
    };
    let exec = mk_exec(store.clone(), Some(wr.clone()));
    accepted(
        &exec
            .dispatch(
                &ExecutionContext::new(fin_p.clone(), NS, true)?,
                "reg-p",
                ExecutionCommand {
                    id: id("cmd", 1)?,
                    at,
                    input: RegisterMerchant {
                        previous_revision_ref: None,
                        merchant: merchant()?,
                        capacity: rub(300_000)?,
                    },
                },
            )
            .await
            .map_err(|p| p.title)?,
    )?;

    let app_p = router_with_receivables(
        store.clone(),
        scope_p.clone(),
        exec,
        ExecutionContext::new(fin_p.clone(), NS, false)?,
    )?;
    let app_f = router_with_receivables(
        store.clone(),
        scope_f,
        mk_exec(store.clone(), None),
        ExecutionContext::new(fin_f, NS, false)?,
    )?;
    let exec_cmd = mk_exec(store.clone(), Some(wr));
    let ctx_cmd = ExecutionContext::new(fin_p.clone(), NS, false)?;

    // 1. Unknown and missing contractVersion must fail closed.
    let (st_bad, body_bad) = query_dist(
        &app_p,
        SELLER_P,
        json!({"contractVersion": "v2", "billingAccountRef": "acct-p", "invoiceRef": "inv-q8"}),
    )
    .await?;
    assert_eq!(
        (st_bad, body_bad["code"].as_str()),
        (400, Some("billium.schema.unsupported"))
    );
    let (st_miss, _) = query_dist(
        &app_p,
        SELLER_P,
        json!({"billingAccountRef": "acct-p", "invoiceRef": "inv-q8"}),
    )
    .await?;
    assert_eq!(st_miss, 400);

    // 2. Z54: 12000 confirmed without allocation -> no recipient; with allocation -> A only (split) vs wait (full).
    capture_and_apply_obs(
        &store,
        &fin_p,
        &exec_cmd,
        &ctx_cmd,
        &app_p,
        &provider,
        100,
        "int-split",
        "op-split",
        "inv-split",
        "evt-split",
        31_500,
        12_000,
        &["obl-sa", "obl-sb"],
        true,
        at,
        dl,
    )
    .await?;
    let (st, v_un) = query_dist(
        &app_p,
        SELLER_P,
        json!({"contractVersion": "v1", "billingAccountRef": "acct-p", "invoiceRef": "inv-split"}),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(v_un["schema"], ALLOCATION_DISTRIBUTION_SCHEMA_V1);
    let d_un: AllocationDistributionV1 = serde_json::from_value(v_un["result"].clone())?;
    assert!(d_un.conservation_ok && !d_un.issuance_allowed && d_un.eligible_lines.is_empty());
    assert_eq!(
        d_un.payment.as_ref().ok_or("no pay")?.unallocated,
        rub(12_000)?
    );
    assert_eq!(d_un.reason.as_deref(), Some("missing_allocation_basis"));

    allocate_line(
        &store, &fin_p, at, 120, "alc-sa", "obl-sa", "op-split", 12_000,
    )
    .await?;
    let (_, v_sa) = query_dist(
        &app_p,
        SELLER_P,
        json!({"contractVersion": "v1", "billingAccountRef": "acct-p", "invoiceRef": "inv-split"}),
    )
    .await?;
    let d_sa: AllocationDistributionV1 = serde_json::from_value(v_sa["result"].clone())?;
    assert!(d_sa.conservation_ok && d_sa.issuance_allowed);
    assert_eq!(
        (
            d_sa.eligible_lines,
            d_sa.waiting_lines,
            d_sa.lines[1].remaining
        ),
        (
            vec!["obl-sa".to_owned()],
            vec!["obl-sb".to_owned()],
            rub(19_500)?
        )
    );

    // Contract requiring full invoice blocks per-line issuance even if caller asks allow_per_line.
    capture_and_apply_obs(
        &store,
        &fin_p,
        &exec_cmd,
        &ctx_cmd,
        &app_p,
        &provider,
        140,
        "int-full",
        "op-full",
        "inv-full",
        "evt-full",
        31_500,
        31_500,
        &["obl-fa", "obl-fb"],
        false,
        at,
        dl,
    )
    .await?;
    allocate_line(
        &store, &fin_p, at, 160, "alc-fa", "obl-fa", "op-full", 12_000,
    )
    .await?;
    let (_, v_full) = query_dist(
        &app_p,
        SELLER_P,
        json!({"contractVersion": "v1", "billingAccountRef": "acct-p", "invoiceRef": "inv-full", "splitPolicy": "allow_per_line"}),
    )
    .await?;
    let d_full: AllocationDistributionV1 = serde_json::from_value(v_full["result"].clone())?;
    assert!(d_full.conservation_ok && !d_full.contract_allows_partial && !d_full.issuance_allowed);
    assert_eq!(
        d_full.payment.as_ref().ok_or("no pay")?.unallocated,
        rub(19_500)?
    );
    assert_eq!(d_full.reason.as_deref(), Some("full_payment_required"));

    // 3. Z55/Z56: q8 31500 = 12000 (A) + 19500 (B) bound to E43 charge lines; single payment; compare legacy vs v1.
    let att_q8 = capture_and_apply_obs(
        &store,
        &fin_p,
        &exec_cmd,
        &ctx_cmd,
        &app_p,
        &provider,
        180,
        "int-q8",
        "op-q8",
        "inv-q8",
        "evt-q8",
        31_500,
        31_500,
        &["obl-a", "obl-b"],
        true,
        at,
        dl,
    )
    .await?;
    allocate_line(&store, &fin_p, at, 200, "alc-a", "obl-a", "op-q8", 12_000).await?;
    allocate_line(&store, &fin_p, at, 201, "alc-b", "obl-b", "op-q8", 19_500).await?;
    let (st_q8, v_q8) = query_dist(
        &app_p,
        SELLER_P,
        json!({"contractVersion": "v1", "billingAccountRef": "acct-p", "invoiceRef": "inv-q8"}),
    )
    .await?;
    assert_eq!(st_q8, 200);
    let d_q8: AllocationDistributionV1 = serde_json::from_value(v_q8["result"].clone())?;
    assert!(d_q8.conservation_ok && d_q8.issuance_allowed && !d_q8.legacy_single_line_compatible);
    assert_eq!(
        (d_q8.eligible_lines.clone(), d_q8.invoice_remaining),
        (vec!["obl-a".to_owned(), "obl-b".to_owned()], rub(0)?)
    );
    assert_eq!(
        d_q8.reconciliation_status,
        AllocationReconciliationStatus::Clear
    );
    assert_eq!(d_q8.lines[0].charge_id.as_deref(), Some(chg_id.as_str()));
    assert_eq!(
        d_q8.lines[0].charge_line_ref.as_deref(),
        Some("site-a-point-2")
    );
    assert_eq!(
        d_q8.lines[1].charge_line_ref.as_deref(),
        Some("site-b-point-5")
    );
    assert_eq!(
        d_q8.compare_legacy_single_line(rub(31_500)?, Some("obl-a")),
        LegacyComparison::RequiresDistributionV1 {
            line_count: 2,
            reason: "multi_line_invoice_cannot_use_single_line_reader"
        }
    );
    assert!(
        d_q8.verify_target_binding("acct-p", "inv-q8", "obl-b")
            .is_ok()
    );
    assert!(
        d_q8.verify_target_binding("acct-p", "inv-q8", "obl-foreign")
            .is_err()
    );

    // Legacy single-line invoice stays compatible.
    capture_and_apply_obs(
        &store,
        &fin_p,
        &exec_cmd,
        &ctx_cmd,
        &app_p,
        &provider,
        220,
        "int-single",
        "op-single",
        "inv-single",
        "evt-single",
        12_000,
        12_000,
        &["obl-s"],
        false,
        at,
        dl,
    )
    .await?;
    allocate_line(
        &store,
        &fin_p,
        at,
        240,
        "alc-s",
        "obl-s",
        "op-single",
        12_000,
    )
    .await?;
    let (_, v_s) = query_dist(
        &app_p,
        SELLER_P,
        json!({"contractVersion": "v1", "billingAccountRef": "acct-p", "invoiceRef": "inv-single"}),
    )
    .await?;
    let d_s: AllocationDistributionV1 = serde_json::from_value(v_s["result"].clone())?;
    assert!(d_s.legacy_single_line_compatible);
    assert_eq!(
        d_s.compare_legacy_single_line(rub(12_000)?, Some("obl-s")),
        LegacyComparison::Compatible
    );

    // 4. Cross-seller RLS isolation: seller F cannot read seller P's distribution.
    let (st_f, _) = query_dist(
        &app_f,
        SELLER_F,
        json!({"contractVersion": "v1", "billingAccountRef": "acct-p", "invoiceRef": "inv-q8"}),
    )
    .await?;
    assert_eq!(st_f, 403);

    // 5. Verify exact DB counts and PG19 restart replay.
    pg.restart()?;
    let (_, store_r) = fx.connect().await?;
    let mut tx = store_r.begin_read(&scope_p).await?;
    let q8_pay_cnt: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_observed_payment WHERE operation_ref='op-q8' AND parent_id IS NULL").fetch_one(tx.conn()).await?;
    let q8_alc_cnt: i64 = sqlx::query_scalar("SELECT count(*) FROM billium_allocation a JOIN billium_observed_payment p ON p.id=a.payment_id WHERE p.operation_ref='op-q8'").fetch_one(tx.conn()).await?;
    tx.commit().await?;
    assert_eq!((q8_pay_cnt, q8_alc_cnt), (1, 2));

    let app_rb = router_with_receivables(
        store_r.clone(),
        scope_p.clone(),
        mk_exec(store_r, None),
        ExecutionContext::new(fin_p, NS, false)?,
    )?;
    let (st_r, v_r) = query_dist(
        &app_rb,
        SELLER_P,
        json!({"contractVersion": "v1", "billingAccountRef": "acct-p", "invoiceRef": "inv-q8"}),
    )
    .await?;
    let d_r: AllocationDistributionV1 = serde_json::from_value(v_r["result"].clone())?;
    assert_eq!((st_r, d_r), (200, d_q8));

    // 6. Quarantined callback forces discrepancy and blocks issuance without mutating allocations.
    let (cs, _) = kp(41, "client");
    let (_, sv) = kp(42, "server");
    provider.ok(
        "arc-tamper-q8",
        make_charge(
            "evt-q8",
            "eff-op-q8",
            "op-q8",
            "int-q8",
            "inv-q8",
            att_q8,
            PaymentAction::Execute,
            31_499,
            31_499,
            1,
            at,
        )?,
    );
    let (st_t, _) = archive_and_reduce(
        &app_rb,
        &cs,
        &sv,
        support::TENANT,
        "tamper-q8",
        "arc-tamper-q8",
        "evt-q8",
        "merchant-p",
    )
    .await?;
    assert_eq!(st_t, 409);
    let (_, v_dis) = query_dist(
        &app_rb,
        SELLER_P,
        json!({"contractVersion": "v1", "billingAccountRef": "acct-p", "invoiceRef": "inv-q8"}),
    )
    .await?;
    let d_dis: AllocationDistributionV1 = serde_json::from_value(v_dis["result"].clone())?;
    assert!(!d_dis.issuance_allowed);
    assert_eq!(
        d_dis.reconciliation_status,
        AllocationReconciliationStatus::Discrepancy
    );
    assert!(
        d_dis
            .reconciliation_reasons
            .iter()
            .any(|r| r == "callback_quarantined")
    );
    Ok(())
}
