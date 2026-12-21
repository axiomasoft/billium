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

pub(super) async fn register(
    schedule: &PgSchedule,
    ctx: &billium_store_pg::FinancialContext,
    terms: ScheduleTerms,
    key: &str,
    id: u64,
) -> Result<PrefixedUlid, Box<dyn Error>> {
    let quote = schedule
        .execute(
            &ctx.scope,
            QuotePeriod {
                terms: terms.clone(),
                ordinal: 0,
            },
        )
        .await
        .map_err(|p| format!("{}: {p:?}", line!()))?;
    let schedule_ref = PrefixedUlid::from_parts("sch", 0, 0, id)?;
    let registered = schedule
        .dispatch(
            ctx,
            key,
            command(
                id,
                ApplyScheduleRevision {
                    schedule_ref: schedule_ref.clone(),
                    expected_revision: None,
                    terms,
                    quote_ordinal: 0,
                    quote_digest: quote.digest,
                },
            )?,
        )
        .await
        .map_err(|p| format!("{}: {p:?}", line!()))?;
    ledger::accepted(&registered)?;

    Ok(schedule_ref)
}

pub(super) fn pin(
    receipt: &billium_platform::CommandReceipt,
    window: &AggregateWindow,
) -> Result<UsageRevision, Box<dyn Error>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SnapshotPin {
        snapshot_ref: PrefixedUlid,
        snapshot_digest: String,
    }
    let SnapshotPin {
        snapshot_ref,
        snapshot_digest,
    } = ledger::accepted(receipt)?.decode()?;
    Ok(UsageRevision {
        snapshot_ref,
        snapshot_digest,
        group: window.group.clone(),
    })
}

pub(super) async fn reject_mixed_customers(
    finance: &financial::Ledger,
    schedule: &PgSchedule,
    usage: &PgUsage<Host>,
    ctx: &UsageContext,
    freeze: FreezeAggregate,
    occurrence_ref: String,
) -> Result<(), Box<dyn Error>> {
    // Same agreement, component, account and group, but the additional usage
    // belongs to a different customer and would increase the original charge.
    let mut late = submission(908, "foreign-fact", "50")?;
    let mut raw: serde_json::Value = serde_json::from_slice(&late.original)?;
    raw["attribution"]["customerRef"] = "another-customer".into();
    raw["digest"] = digest(&raw, "digest")?.into();
    late.original = serde_json::to_vec(&raw)?;
    usage.dispatch(ctx, "", late).await.map_err(|p| p.title)?;
    let window = freeze.input.window.clone();
    let snapshot = usage
        .dispatch(ctx, "mixed", freeze)
        .await
        .map_err(|p| p.title)?;
    let history = schedule
        .execute(
            &ctx.scope,
            ReadOccurrenceCorrections(occurrence_ref.clone()),
        )
        .await
        .map_err(|p| p.title)?;
    let correction = CorrectOccurrenceUsage {
        occurrence_ref,
        expected_basis_ref: history
            .last()
            .ok_or("missing previous correction")?
            .corrected_basis_ref
            .clone(),
        usage: pin(&snapshot, &window)?,
        tax: None,
        tax_policy: None,
        credit_mode: None,
    };
    assert_eq!(
        schedule
            .dispatch(&finance.ctx, "mixed", command(910, correction)?)
            .await
            .err(),
        Some(ProblemCode::UsageConflict.into())
    );
    check_obligation_totals(finance).await
}

pub(super) async fn check_obligation_totals(
    finance: &financial::Ledger,
) -> Result<(), Box<dyn Error>> {
    let mut read = finance.store.begin_read(&finance.ctx.scope).await?;
    let total: (i64, i64) =
        sqlx::query_as("SELECT sum(open_minor)::bigint,count(*) FROM billium_obligation")
            .fetch_one(read.conn())
            .await?;
    assert_eq!(total, (13000, 6));
    read.commit().await?;
    Ok(())
}
