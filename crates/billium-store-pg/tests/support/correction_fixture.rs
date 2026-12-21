use super::*;
use billium_store_pg::{PgStore, TenantTx};

pub(super) async fn install(
    pg: &TestPg19,
    fixture: &support::Fixture,
) -> Result<(PgStore, TenantScope), Box<dyn Error>> {
    let (_, store) = fixture.connect().await?;
    let scope = TenantScope::new(
        support::TENANT,
        "correction-installation",
        "seller-1",
        "test",
    )?;
    active_session::install_active_session(pg, &store, &scope).await?;
    let mut setup = store.begin_write(&scope).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000002',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'rating','accepting',1,2,1),
                ('mod_01J00000000000000000000003',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'schedule','accepting',1,3,1),
                ('mod_01J00000000000000000000004',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'usage','accepting',1,1,1)",
    ).execute(setup.conn()).await?;
    setup.commit().await?;

    let tax = billium_platform::JsonObject::encode(&serde_json::json!({
        "taxabilityClass":"STANDARD_TAXABLE","priceIncludesVat":true
    }))?;
    Ok((store.with_accounting_export(scope.clone(), tax)?, scope))
}

pub(super) fn command<C>(n: u64, input: C) -> Result<ScheduleCommand<C>, Box<dyn Error>> {
    Ok(ScheduleCommand {
        id: ledger::id(n)?,
        received_at: NOW.parse()?,
        input,
    })
}

pub(super) fn submission(
    n: u64,
    fact_id: &str,
    quantity: &str,
) -> Result<SubmitUsage, Box<dyn Error>> {
    let mut fact: serde_json::Value = serde_json::from_slice(FACT)?;
    fact["factId"] = fact_id.into();
    fact["value"]["quantity"] = quantity.into();
    fact["receivedAt"] = NOW.into();
    fact["digest"] = digest(&fact, "digest")?.into();
    Ok(SubmitUsage {
        id: ledger::id(n)?,
        received_at: NOW.parse()?,
        original: serde_json::to_vec(&fact)?,
    })
}

// One usage correction spans two invoices. Each outbox event owns only its
// own reversal, including the case where the second placement was partial.
pub(super) async fn check_credit_facts(
    read: &mut TenantTx,
    receipt: &PrefixedUlid,
) -> Result<(), Box<dyn Error>> {
    let facts: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT e.payload::jsonb->>'invoice_ref', f.fact_type, c.ar_delta, c.cash_delta
         FROM billium_accounting_fact f JOIN billium_outbox_event e ON e.id=f.event_id
         JOIN billium_balance_checkpoint c ON c.cursor_seq=f.cursor_seq
         WHERE f.receipt_id=$1 ORDER BY f.cursor_seq",
    )
    .bind(receipt.as_str())
    .fetch_all(read.conn())
    .await?;
    assert_eq!(
        facts,
        [
            ("original".into(), "allocation.reversed".into(), 3000, 3000),
            ("original".into(), "credit_note.issued".into(), -10000, 0),
            (
                "supplemental".into(),
                "allocation.reversed".into(),
                1000,
                1000
            ),
            ("supplemental".into(), "credit_note.issued".into(), -2000, 0),
        ]
    );
    Ok(())
}
