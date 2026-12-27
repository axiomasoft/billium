use std::error::Error;

use billium_core::{CurrencyCode, DecimalId, Money, PrefixedUlid, UtcTimestamp, WireMoney};
use billium_ledger::{
    AllocationDistributionV1, AllocationLineInput, AllocationPaymentInput, DistributionEvalInput,
    DistributionSplitPolicy, evaluate_allocation_distribution,
};
use billium_rating::PriceKey;
use billium_schedule::{
    Calendar, Component, FoldPolicy, Frequency, GapPolicy, OrderLineRef, ProbeEntitlementMode,
    ProbeStepCheck, Purpose, ReadinessEvidence, ScheduleTerms, ServiceTargetKind, StartProfile,
};

pub(crate) fn rub() -> Result<CurrencyCode, Box<dyn Error>> {
    Ok(CurrencyCode::parse("RUB")?)
}

pub(crate) fn msk_terms(
    component_ref: &str,
    price_ref: &str,
    version: i64,
    anchor_local: &str,
) -> Result<ScheduleTerms, Box<dyn Error>> {
    Ok(ScheduleTerms {
        component: Component {
            component_ref: component_ref.into(),
            agreement_ref: "agr-portal-p".into(),
            customer_ref: "cust-p".into(),
            billing_account_ref: "acct-p".into(),
            price: PriceKey {
                price_ref: price_ref.into(),
                version: DecimalId::new(version)?,
            },
        },
        purpose: Purpose::RecurringCharge,
        calendar: Calendar {
            anchor_local: anchor_local.parse()?,
            timezone: "Europe/Moscow".into(),
            frequency: Frequency::Month,
            interval_count: 1,
            end_of_month: false,
            dst_fold_policy: FoldPolicy::EarlierOffset,
            dst_gap_policy: GapPolicy::ShiftForward,
            cutoff_seconds: 0,
        },
    })
}

pub(crate) fn quote_digest() -> String {
    format!("sha256:{}", "1".repeat(64))
}

pub(crate) fn charge_id() -> Result<PrefixedUlid, Box<dyn Error>> {
    Ok(PrefixedUlid::from_parts("chg", 1_700_000_000_000, 0, 8)?)
}

pub(crate) fn order_line(
    line_ref: &str,
    obligation_ref: &str,
    target_ref: &str,
    amount_minor: i64,
    target_kind: ServiceTargetKind,
    start_profile: StartProfile,
    terms: ScheduleTerms,
) -> Result<OrderLineRef, Box<dyn Error>> {
    Ok(OrderLineRef {
        order_ref: "k8".into(),
        quote_ref: "q8".into(),
        quote_revision_digest: quote_digest(),
        subscription_ref: "sub-p-q8".into(),
        contract_ref: "ctr-portal-p".into(),
        period_ref: "per-2027-02".into(),
        line_ref: line_ref.into(),
        obligation_ref: obligation_ref.into(),
        target_ref: target_ref.into(),
        target_kind,
        tenant_ref: "P".into(),
        billing_account_ref: "acct-p".into(),
        expected_amount: WireMoney::new(amount_minor, rub()?),
        expected_assignment_version: 7,
        expected_edition: 12,
        start_profile,
        terms,
    })
}

pub(crate) fn distribution_q8(
    alloc_a: i64,
    alloc_b: i64,
    contract_allows_partial: bool,
    held: bool,
) -> Result<AllocationDistributionV1, Box<dyn Error>> {
    let cur = rub()?;
    let chg = charge_id()?;
    let total_a = 12_000_i64;
    let total_b = 19_500_i64;
    let captured = alloc_a + alloc_b;
    let remaining = (total_a + total_b) - captured;
    let now: UtcTimestamp = "2027-02-01T20:00:00Z".parse()?;
    let make_line = |pos: i32, obl: &str, line_ref: &str, total: i64, alloc: i64, alc_ref: &str| {
        AllocationLineInput {
            position: pos,
            obligation_ref: obl.into(),
            basis_ref: format!("charge:{chg}:line:{line_ref}"),
            revision: 1,
            total: Money::new(total, cur),
            adjusted: Money::new(0, cur),
            credited: Money::new(0, cur),
            total_allocated: Money::new(alloc, cur),
            payment_allocated: Money::new(alloc, cur),
            refunded_released: Money::new(0, cur),
            open: Money::new(total - alloc, cur),
            last_allocation_ref: (alloc > 0).then(|| alc_ref.into()),
            last_occurred_at: (alloc > 0).then_some(now),
        }
    };
    let input = DistributionEvalInput {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-q8".into(),
        invoice_status: "issued".into(),
        invoice_revision: 1,
        invoice_total: Money::new(total_a + total_b, cur),
        invoice_remaining: Money::new(remaining, cur),
        contract_allows_partial,
        requested_split_policy: Some(if contract_allows_partial {
            DistributionSplitPolicy::AllowPerLine
        } else {
            DistributionSplitPolicy::RequireFullInvoice
        }),
        lines: vec![
            make_line(0, "obl-a", "site-a-point-2", total_a, alloc_a, "alc-a-1"),
            make_line(1, "obl-b", "site-b-point-5", total_b, alloc_b, "alc-b-1"),
        ],
        payment: (captured > 0 || held).then(|| AllocationPaymentInput {
            source_authority: "exec-portal".into(),
            operation_ref: "op-pay-q8".into(),
            business_intent_ref: "intent-q8".into(),
            applied_revision: Some(1),
            observed_at: Some(now),
            captured: Money::new(captured, cur),
            refunded: Money::new(0, cur),
            allocated: Money::new(captured, cur),
            held,
            pending: false,
            refund_mismatch: false,
            quarantined_count: 0,
            discrepancy_reason: held.then(|| "provider_callback_quarantined".into()),
            max_posted_seq: 2,
        }),
    };
    Ok(evaluate_allocation_distribution(input)?)
}

pub(crate) fn distribution_single_line(
    obl: &str,
    line_ref: &str,
    total_minor: i64,
    alloc_minor: i64,
) -> Result<AllocationDistributionV1, Box<dyn Error>> {
    let cur = rub()?;
    let chg = charge_id()?;
    let now: UtcTimestamp = "2027-02-18T22:00:00Z".parse()?;
    let input = DistributionEvalInput {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-single".into(),
        invoice_status: "issued".into(),
        invoice_revision: 1,
        invoice_total: Money::new(total_minor, cur),
        invoice_remaining: Money::new(total_minor - alloc_minor, cur),
        contract_allows_partial: true,
        requested_split_policy: Some(DistributionSplitPolicy::AllowPerLine),
        lines: vec![AllocationLineInput {
            position: 0,
            obligation_ref: obl.into(),
            basis_ref: format!("charge:{chg}:line:{line_ref}"),
            revision: 1,
            total: Money::new(total_minor, cur),
            adjusted: Money::new(0, cur),
            credited: Money::new(0, cur),
            total_allocated: Money::new(alloc_minor, cur),
            payment_allocated: Money::new(alloc_minor, cur),
            refunded_released: Money::new(0, cur),
            open: Money::new(total_minor - alloc_minor, cur),
            last_allocation_ref: (alloc_minor > 0).then(|| "alc-single-1".into()),
            last_occurred_at: (alloc_minor > 0).then_some(now),
        }],
        payment: Some(AllocationPaymentInput {
            source_authority: "exec-portal".into(),
            operation_ref: "op-pay-single".into(),
            business_intent_ref: "intent-single".into(),
            applied_revision: Some(1),
            observed_at: Some(now),
            captured: Money::new(alloc_minor, cur),
            refunded: Money::new(0, cur),
            allocated: Money::new(alloc_minor, cur),
            held: false,
            pending: false,
            refund_mismatch: false,
            quarantined_count: 0,
            discrepancy_reason: None,
            max_posted_seq: 1,
        }),
    };
    Ok(evaluate_allocation_distribution(input)?)
}

pub(crate) struct CloudProbeInput<'a> {
    pub(crate) receipt_ref: &'a str,
    pub(crate) line_ref: &'a str,
    pub(crate) target_ref: &'a str,
    pub(crate) tenant_ref: &'a str,
    pub(crate) observed_at: &'a str,
    pub(crate) assignment_version: i64,
    pub(crate) edition: i64,
    pub(crate) probe_mode: ProbeEntitlementMode,
    pub(crate) has_paid_entitlement_grant: bool,
}

pub(crate) fn cloud_readiness(
    input: CloudProbeInput<'_>,
) -> Result<ReadinessEvidence, Box<dyn Error>> {
    Ok(ReadinessEvidence {
        receipt_ref: input.receipt_ref.into(),
        order_ref: "k8".into(),
        line_ref: input.line_ref.into(),
        target_ref: input.target_ref.into(),
        tenant_ref: input.tenant_ref.into(),
        target_kind: ServiceTargetKind::CloudSite,
        observed_at: input.observed_at.parse()?,
        probe: Some(ProbeStepCheck {
            resource_ready: true,
            assignment_version: input.assignment_version,
            edition: input.edition,
            build_ref: "build-2027-02-01".into(),
            login_probe_passed: true,
            probe_mode: input.probe_mode,
            has_paid_entitlement_grant: input.has_paid_entitlement_grant,
        }),
        activation_receipt_ref: None,
    })
}
