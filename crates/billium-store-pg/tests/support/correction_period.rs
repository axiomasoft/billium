use super::*;

pub(super) async fn book(
    pricing: &PgPricing,
    schedule: &PgSchedule,
    ctx: &billium_store_pg::FinancialContext,
    fact: billium_usage::FactV2,
    original_pin: UsageRevision,
) -> Result<(billium_rating::PriceVersion, Occurrence), Box<dyn Error>> {
    let mut price = rating::version(PriceTerms::TieredGraduated {
        tiers: vec![
            Tier {
                lower: "0".parse()?,
                upper: Some("100".parse()?),
                unit_price: "1".parse()?,
                flat_fee: "0".parse()?,
            },
            Tier {
                lower: "100".parse()?,
                upper: None,
                unit_price: "0.8".parse()?,
                flat_fee: "0".parse()?,
            },
        ],
    })?;
    price.quantity_rules.scale = 9;
    pricing
        .dispatch(
            &ctx.scope,
            "price",
            PublishPrice {
                id: ledger::id(5)?,
                received_at: NOW.parse()?,
                price: price.clone(),
            },
        )
        .await
        .map_err(|p| format!("{}: {p:?}", line!()))?;

    let terms = ScheduleTerms {
        component: Component {
            component_ref: fact.attribution.component_ref,
            agreement_ref: fact.attribution.agreement_ref,
            customer_ref: fact.attribution.customer_ref,
            billing_account_ref: fact.attribution.billing_account_ref,
            price: price.key.clone(),
        },
        purpose: Purpose::UsageSettlement,
        calendar: Calendar {
            anchor_local: "2026-10-01T00:00:00".parse()?,
            timezone: "Etc/UTC".into(),
            frequency: Frequency::Month,
            interval_count: 1,
            end_of_month: false,
            dst_fold_policy: FoldPolicy::EarlierOffset,
            dst_gap_policy: GapPolicy::ShiftForward,
            cutoff_seconds: 0,
        },
    };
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
    let schedule_ref = PrefixedUlid::from_parts("sch", 0, 0, 6)?;
    let registered = schedule
        .dispatch(
            ctx,
            "register",
            command(
                6,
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

    let mut tax = rating::tax()?;
    tax.mode = TaxMode::NoneDeclared;
    tax.rate = "0".parse()?;
    tax.no_tax_reason = Some("test-exempt".into());
    #[derive(Deserialize)]
    struct Ensured {
        occurrence: Occurrence,
    }
    let booked = schedule
        .dispatch(
            ctx,
            "book",
            command(
                7,
                EnsureOccurrence {
                    schedule_ref,
                    schedule_revision: DecimalId::new(1)?,
                    ordinal: 0,
                    tax,
                    rounding_stage: RoundingStage::AfterTax,
                    usage: Some(original_pin),
                    commitment_basis: None,
                    due_policy: None,
                    no_charge: None,
                },
            )?,
        )
        .await
        .map_err(|p| format!("{}: {p:?}", line!()))?;
    let Ensured { occurrence } = ledger::accepted(&booked)?.decode()?;
    Ok((price, occurrence))
}

pub(super) async fn revise(
    usage: &PgUsage<Host>,
    ctx: &UsageContext,
    previous: &[u8],
    n: u64,
    quantity: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut fact: serde_json::Value = serde_json::from_slice(previous)?;
    let revision = fact["revision"].as_u64().ok_or("missing revision")?;
    fact["correction"] = serde_json::json!({"correctionRef":format!("return-{n}"),"supersedesRevision":revision,"originalFactDigest":fact["digest"]});
    fact["revision"] = (revision + 1).into();
    fact["value"]["quantity"] = quantity.into();
    fact["digest"] = digest(&fact, "digest")?.into();
    let original = serde_json::to_vec(&fact)?;
    let command = SubmitUsage {
        id: ledger::id(n)?,
        received_at: NOW.parse()?,
        original: original.clone(),
    };
    usage
        .dispatch(ctx, "", command)
        .await
        .map_err(|p| p.title)?;
    Ok(original)
}

pub(super) async fn balances(
    finance: &financial::Ledger,
) -> Result<[(i64, i64); 2], Box<dyn Error>> {
    let mut balances = [(0, 0); 2];
    for (row, reference) in balances.iter_mut().zip(["original", "supplemental"]) {
        let invoice = finance
            .store
            .execute(
                &finance.ctx.scope,
                billium_ledger::ReadInvoice {
                    account: "original-account".into(),
                    reference: reference.into(),
                },
            )
            .await
            .map_err(|p| p.title)?;
        *row = (invoice.total.minor, invoice.open.minor);
    }
    Ok(balances)
}

pub(super) async fn check_split(
    finance: &financial::Ledger,
    schedule: &PgSchedule,
    prior: &OccurrenceCorrection,
    usage: UsageRevision,
    original: &PrefixedUlid,
) -> Result<OccurrenceCorrection, Box<dyn Error>> {
    use billium_ledger::CreditNoteMode::{OpenOnly, ReverseAllocations};
    let unissued = schedule
        .dispatch(
            &finance.ctx,
            "credit-unissued",
            command(
                65,
                CorrectOccurrenceUsage {
                    occurrence_ref: prior.occurrence_ref.clone(),
                    expected_basis_ref: prior.corrected_basis_ref.clone(),
                    usage: usage.clone(),
                    tax: None,
                    tax_policy: None,
                    credit_mode: Some(OpenOnly),
                },
            )?,
        )
        .await;
    let refusal = match unissued {
        Ok(receipt) => ledger::accepted(&receipt).err(),
        Err(problem) => Some(problem.code()),
    };
    assert_eq!(refusal, Some(ProblemCode::InvoiceTransitionInvalid));
    let CorrectionOutcome::Obligation { obligation_ref } = &prior.outcome else {
        return Err("missing supplemental obligation".into());
    };
    issued_usage::issue(finance, 27, "supplemental", obligation_ref).await?;
    issued_usage::issue(finance, 40, "original", original).await?;
    let money = |minor| billium_core::Money::new(minor, prior.delta.gross.currency);
    ledger::accepted(
        &finance
            .dispatch(
                60,
                "prepaid-correction",
                &billium_ledger::RecordCustomerCredit {
                    billing_account_ref: "original-account".into(),
                    credit_ref: "prepaid-correction".into(),
                    source_ref: "prepaid-correction".into(),
                    money: money(6000),
                },
            )
            .await?,
    )?;
    let mut read = finance.store.begin_read(&finance.ctx.scope).await?;
    let obligations: Vec<String> =
        sqlx::query_scalar("SELECT obligation_ref FROM billium_obligation ORDER BY id")
            .fetch_all(read.conn())
            .await?;
    read.commit().await?;
    for (index, obligation_ref) in obligations.into_iter().enumerate() {
        let allocation_ref = format!("prepaid-correction-{index}");
        ledger::accepted(
            &finance
                .dispatch(
                    61 + u64::try_from(index)?,
                    &allocation_ref,
                    &billium_ledger::Allocate {
                        billing_account_ref: "original-account".into(),
                        allocation_ref: allocation_ref.clone(),
                        obligation_ref,
                        money: money(3000),
                        source: billium_ledger::AllocationSource::CustomerCredit {
                            credit_ref: "prepaid-correction".into(),
                        },
                        cause: "correction-test".into(),
                    },
                )
                .await?,
        )?;
    }
    let mut correction = None;
    for (n, mode) in [(44, OpenOnly), (45, ReverseAllocations)] {
        let input = CorrectOccurrenceUsage {
            occurrence_ref: prior.occurrence_ref.clone(),
            expected_basis_ref: prior.corrected_basis_ref.clone(),
            usage: usage.clone(),
            tax: None,
            tax_policy: None,
            credit_mode: Some(mode),
        };
        if n == 45 {
            publication::interrupt(
                TestPg19::shared()?,
                schedule.dispatch(
                    &finance.ctx,
                    "split-interrupted",
                    command(n, input.clone())?,
                ),
            )
            .await?;
            assert_eq!(balances(finance).await?, [(10000, 7000), (4000, 1000)]);
        }
        let result = schedule
            .dispatch(&finance.ctx, &format!("split-{n}"), command(n, input)?)
            .await;
        if n == 44 {
            assert_eq!(
                ledger::accepted(&result.map_err(|p| p.title)?).err(),
                Some(ProblemCode::AllocationExceedsOpen)
            );
            assert_eq!(balances(finance).await?, [(10000, 7000), (4000, 1000)]);
            let history = schedule
                .execute(
                    &finance.ctx.scope,
                    ReadOccurrenceCorrections(prior.occurrence_ref.clone()),
                )
                .await
                .map_err(|p| p.title)?;
            assert_eq!(history.as_slice(), std::slice::from_ref(prior));
            continue;
        }
        #[derive(Deserialize)]
        struct Applied {
            correction: OccurrenceCorrection,
        }
        let applied = result.map_err(|p| p.title)?;
        let Applied { correction: split } = ledger::accepted(&applied)?.decode()?;
        assert_eq!(split.delta.gross.minor, -12000);
        let CorrectionOutcome::CreditNote {
            credit_note_ref,
            parts,
        } = &split.outcome
        else {
            return Err("missing credit group".into());
        };
        assert_eq!(
            parts,
            &[
                format!("{credit_note_ref}.0"),
                format!("{credit_note_ref}.1")
            ]
        );
        assert_eq!(balances(finance).await?, [(10000, 0), (4000, 0)]);
        let mut read = finance.store.begin_read(&finance.ctx.scope).await?;
        let journal: Vec<(i32, String)> = sqlx::query_as("SELECT part,evidence::jsonb->>'invoice_ref' FROM billium_receivable_correction WHERE receipt_id=$1 ORDER BY part")
            .bind(ledger::id(n)?.as_str()).fetch_all(read.conn()).await?;
        assert_eq!(
            journal,
            [(0, "original".into()), (1, "supplemental".into())]
        );
        let released: i64 = sqlx::query_scalar("SELECT sum(reversed_minor-placed_minor)::bigint FROM billium_allocation WHERE receipt_id=$1")
            .bind(ledger::id(n)?.as_str()).fetch_one(read.conn()).await?;
        assert_eq!(released, 4000);
        correction_fixture::check_credit_facts(&mut read, &applied.id).await?;
        read.commit().await?;
        for (reference, part) in ["original", "supplemental"].into_iter().zip(parts) {
            let entries = finance
                .store
                .execute(
                    &finance.ctx.scope,
                    billium_ledger::ReadInvoiceCorrections {
                        account: "original-account".into(),
                        invoice_ref: reference.into(),
                    },
                )
                .await
                .map_err(|p| p.title)?;
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].receipt_id, applied.id);
            let evidence: serde_json::Value = entries[0].evidence.decode()?;
            assert_eq!(evidence["invoice_ref"], reference);
            assert_eq!(evidence["credit_note_ref"], part.as_str());
        }
        let history = schedule
            .execute(
                &finance.ctx.scope,
                ReadOccurrenceCorrections(prior.occurrence_ref.clone()),
            )
            .await
            .map_err(|p| p.title)?;
        assert_eq!(history, [prior.clone(), split.clone()]);
        correction = Some(split);
    }
    correction.ok_or_else(|| "missing split credit".into())
}

pub(super) async fn check_tax_replacement(
    finance: &financial::Ledger,
    schedule: &PgSchedule,
    pricing: &PgPricing,
    mut previous: OccurrenceCorrection,
    usage: UsageRevision,
) -> Result<(), Box<dyn Error>> {
    for (command_id, rate, expected) in [
        (52, "0", 10000),
        (53, "0.20", 2000),
        (54, "0.25", 500),
        (55, "0.30", 500),
    ] {
        let tax = if command_id == 52 {
            None
        } else {
            let mut tax = rating::tax()?;
            tax.snapshot_ref = format!("tax-correction-{command_id}");
            tax.resolver_version = command_id.to_string();
            tax.rate = rate.parse()?;
            Some(tax)
        };
        let input = CorrectOccurrenceUsage {
            occurrence_ref: previous.occurrence_ref.clone(),
            expected_basis_ref: previous.corrected_basis_ref.clone(),
            usage: usage.clone(),
            tax: tax.clone(),
            tax_policy: super::tax_policy::publish(
                pricing,
                &finance.ctx.scope,
                command_id,
                tax.as_ref(),
            )
            .await?,
            credit_mode: None,
        };
        let key = format!("tax-correction-{command_id}");
        super::tax_policy::reject_invalid_authority(schedule, finance, &input, command_id).await?;
        let receipt = schedule
            .dispatch(&finance.ctx, &key, command(command_id, input.clone())?)
            .await
            .map_err(|p| p.title)?;
        #[derive(Deserialize)]
        struct Applied {
            correction: OccurrenceCorrection,
        }
        let Applied { correction } = ledger::accepted(&receipt)?.decode()?;
        assert_eq!(correction.delta.gross.minor, expected);
        assert_eq!(
            correction.delta.net.minor,
            if command_id == 52 { 10000 } else { 0 }
        );
        let rerun = pricing
            .execute(
                &finance.ctx.scope,
                ReplayRating {
                    run_ref: correction.corrected_basis_ref.clone(),
                },
            )
            .await
            .map_err(|p| p.title)?
            .ok_or("missing tax basis")?;
        if let Some(tax) = tax {
            assert_eq!(rerun.basis.components[0].input.tax, tax);
        }
        let unchanged_usage = rerun.basis.components[0]
            .usage
            .clone()
            .ok_or("missing usage")?;
        assert_eq!(
            billium_rating::rerate_usage_with_tax(
                &rerun,
                rerun.run_ref.clone(),
                unchanged_usage.clone(),
                None
            ),
            Err(ProblemCode::UsageConflict)
        );
        let mut conflicting_tax = rerun.basis.components[0].input.tax.clone();
        conflicting_tax.resolver_version = "changed-without-new-snapshot".into();
        assert_eq!(
            billium_rating::rerate_usage_with_tax(
                &rerun,
                rerun.run_ref.clone(),
                unchanged_usage,
                Some(conflicting_tax)
            ),
            Err(ProblemCode::UsageConflict)
        );
        for offset in [100, 200] {
            let replay = schedule
                .dispatch(
                    &finance.ctx,
                    &format!("{key}-{offset}"),
                    command(command_id + offset, input.clone())?,
                )
                .await
                .map_err(|p| p.title)?;
            assert_eq!(replay.result, receipt.result);
        }
        previous = correction;
    }
    let original = pricing
        .execute(
            &finance.ctx.scope,
            ReplayRating {
                run_ref: previous.original_basis_ref,
            },
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing original basis")?;
    assert_eq!(original.result.totals.gross.minor, 10000);
    assert_eq!(
        original.basis.components[0].input.tax.mode,
        TaxMode::NoneDeclared
    );
    let mut read = finance.store.begin_read(&finance.ctx.scope).await?;
    let total: (i64, i64) =
        sqlx::query_as("SELECT sum(open_minor)::bigint,count(*) FROM billium_obligation")
            .fetch_one(read.conn())
            .await?;
    assert_eq!(total, (13000, 6));
    read.commit().await?;
    Ok(())
}
