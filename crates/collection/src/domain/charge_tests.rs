use super::*;
use billium_core::{DecimalId, UtcTimestamp};

fn policy() -> DunningChargePolicy {
    DunningChargePolicy {
        max_business_declines: 5,
        retryable_declines: vec![DeclineCategory::InsufficientFunds],
        backoff_multiplier_bps: 15_000,
        max_backoff_seconds: 10,
        jitter_max_seconds: 0,
    }
}

#[test]
fn donor_jitter_golden_is_deterministic_capped_and_deadline_bound()
-> Result<(), Box<dyn std::error::Error>> {
    let at: UtcTimestamp = "2026-12-01T00:00:00Z".parse()?;
    let mut policy = policy();
    policy.jitter_max_seconds = 10;
    let deadline = add_seconds(at, 30)?;
    for _ in 0..3 {
        assert_eq!(
            policy.jittered_retry_at(add_seconds(at, 3)?, at, deadline, ("case", "step"))?,
            Some(add_seconds(at, 9)?)
        );
    }
    assert_eq!(
        policy.jittered_retry_at(add_seconds(at, 8)?, at, deadline, ("case", "step"))?,
        Some(add_seconds(at, 10)?)
    );
    assert_eq!(
        policy.jittered_retry_at(
            add_seconds(at, 3)?,
            at,
            add_seconds(at, 8)?,
            ("case", "step")
        )?,
        None
    );
    policy.jitter_max_seconds = u32::MAX;
    assert_eq!(
        policy.jittered_retry_at(add_seconds(at, 3)?, at, deadline, ("case", "step"))?,
        Some(add_seconds(at, 10)?)
    );
    policy.jitter_max_seconds = 0;
    assert_eq!(
        policy.jittered_retry_at(add_seconds(at, 3)?, at, deadline, ("case", "step"))?,
        Some(add_seconds(at, 3)?)
    );
    Ok(())
}

#[test]
fn donor_backoff_floor_cap_and_deadline_are_exact() -> Result<(), Box<dyn std::error::Error>> {
    let at: UtcTimestamp = "2026-12-01T00:00:00Z".parse()?;
    let deadline = add_seconds(at, 10)?;
    for (declines, expected) in [(1, 4), (2, 4), (3, 4), (4, 4)] {
        assert_eq!(
            policy().retry_at(
                DeclineCategory::InsufficientFunds,
                declines,
                3,
                at,
                deadline
            )?,
            Some(add_seconds(at, expected)?)
        );
    }
    assert_eq!(
        policy().retry_at(
            DeclineCategory::InsufficientFunds,
            4,
            3,
            at,
            add_seconds(at, 3)?
        )?,
        None
    );
    Ok(())
}

#[test]
fn decline_budget_and_allowlist_close_future_charges() -> Result<(), Box<dyn std::error::Error>> {
    let at: UtcTimestamp = "2026-12-01T00:00:00Z".parse()?;
    let deadline = add_seconds(at, 60)?;
    for declines in [0, 5, u32::MAX] {
        assert_eq!(
            policy().retry_at(
                DeclineCategory::InsufficientFunds,
                declines,
                1,
                at,
                deadline
            )?,
            None
        );
    }
    for category in [
        DeclineCategory::HardDecline,
        DeclineCategory::RevokedMandate,
        DeclineCategory::FraudSuspected,
    ] {
        assert_eq!(policy().retry_at(category, 1, 1, at, deadline)?, None);
    }
    Ok(())
}

#[test]
fn backoff_extremes_remain_bounded() -> Result<(), Box<dyn std::error::Error>> {
    let at: UtcTimestamp = "2026-12-01T00:00:00Z".parse()?;
    let mut policy = policy();
    policy.backoff_multiplier_bps = u32::MAX;
    policy.max_business_declines = 100;
    assert_eq!(
        policy.retry_at(
            DeclineCategory::InsufficientFunds,
            99,
            u32::MAX,
            at,
            add_seconds(at, 10)?
        )?,
        Some(add_seconds(at, 10)?)
    );
    Ok(())
}

#[test]
fn invalid_retry_bounds_are_rejected() {
    for (attempts, multiplier, cap) in [
        (0, 10_000, 1),
        (101, 10_000, 1),
        (1, 9999, 1),
        (1, 10_000, 0),
    ] {
        let mut policy = policy();
        policy.max_business_declines = attempts;
        policy.backoff_multiplier_bps = multiplier;
        policy.max_backoff_seconds = cap;
        assert_eq!(
            policy.validate(),
            Err(billium_core::ProblemCode::ValidationInvalid)
        );
    }
}

#[test]
fn recurring_owner_is_an_exact_generation_fence() -> Result<(), Box<dyn std::error::Error>> {
    let owner = RecurringOwner {
        agreement_ref: "agreement".into(),
        component_ref: "component".into(),
        owner_ref: "scheduler".into(),
        revision: DecimalId::new(1)?,
        generation: DecimalId::new(1)?,
        mode: RecurringOwnerMode::BilliumScheduler,
        active: true,
    };
    let target = DunningCollection {
        key: ConsentKey {
            consent_ref: "consent".into(),
            billing_account_ref: "account".into(),
            consent_version: DecimalId::new(1)?,
        },
        owner: owner.clone(),
    };
    owner.validate()?;
    owner.permits(&target)?;
    for changed in [
        RecurringOwner {
            active: false,
            ..owner.clone()
        },
        RecurringOwner {
            mode: RecurringOwnerMode::ProviderAutonomousSubscription,
            ..owner.clone()
        },
        RecurringOwner {
            generation: DecimalId::new(2)?,
            ..owner.clone()
        },
        RecurringOwner {
            revision: DecimalId::new(2)?,
            ..owner.clone()
        },
    ] {
        assert_eq!(
            changed.permits(&target),
            Err(billium_core::ProblemCode::OperationFinancialHold)
        );
    }
    Ok(())
}

#[test]
fn old_notification_wire_remains_unchanged_and_unknown_fields_fail()
-> Result<(), Box<dyn std::error::Error>> {
    let bytes =
        r#"{"delaySeconds":60,"templateRef":"reminder","templateRevision":"v1","channel":"email"}"#;
    let original = billium_platform::JsonObject::parse(bytes.as_bytes())?;
    let step: DunningPolicyStep = original.decode()?;
    assert_eq!(
        billium_platform::JsonObject::encode(&step)?.canonical()?,
        original.canonical()?
    );
    assert!(
        billium_platform::JsonObject::parse(
            bytes.replace("60", "60,\"unexpected\":true").as_bytes()
        )?
        .decode::<DunningPolicyStep>()
        .is_err()
    );
    Ok(())
}
