#![cfg(test)]

//! Subscription scope binding, separated read/post/ACK permissions, and J2/J3 checks.
use std::collections::BTreeSet;

use billium_core::{CurrencyCode, DecimalId, ProblemCode};
use billium_finbridge::{
    AckFacts, FactProjector, RecipientTarget, SUBSCRIPTION_SCHEMA_V1, SubscriptionCoordinates,
    SubscriptionCoverage, SubscriptionOperation, SubscriptionPermissions, SubscriptionScope,
};
use serde_json::{Value, json};

const SCHEMA: &[u8] = include_bytes!("../../../contracts/finbridge/subscription-scope-v1.json");
const EXAMPLES: &[u8] =
    include_bytes!("../../../contracts/finbridge/subscription_scope_v1_examples.json");
const FACT_EXAMPLES: &[u8] = include_bytes!("../../../contracts/finbridge/fact_v1_examples.json");

fn set<T: Ord>(items: impl IntoIterator<Item = T>) -> BTreeSet<T> {
    items.into_iter().collect()
}

fn ccy(code: &str) -> CurrencyCode {
    code.parse().expect("valid currency code")
}

fn example_binding(id: &str) -> SubscriptionScope {
    let fixture: Value = serde_json::from_slice(EXAMPLES).expect("valid examples JSON");
    let raw = fixture["valid"]
        .as_array()
        .expect("valid array")
        .iter()
        .find(|entry| entry["id"] == id)
        .expect("binding present")["binding"]
        .clone();
    serde_json::from_value(raw).expect("binding deserializes")
}

fn projected_fact(buyer: &str, currency: &str, amount: &str, cursor: &str) -> Vec<u8> {
    let fixtures: Vec<Value> = serde_json::from_slice(FACT_EXAMPLES).expect("valid fact fixtures");
    let mut draft = fixtures
        .into_iter()
        .find(|v| v["factType"] == "payment.captured")
        .expect("payment.captured fixture");
    for field in ["schema", "sourceFactRef", "digest"] {
        draft.as_object_mut().expect("object").remove(field);
    }
    draft["installationRef"] = json!("inst_cloud_ru1");
    draft["environment"] = json!("test");
    draft["sellerRef"] = json!("seller_example_ooo");
    draft["buyerPartyRef"] = json!(buyer);
    draft["cursorSeq"] = json!(cursor);
    draft["money"] = json!({"currency": currency, "amount": amount});
    let projector = FactProjector::new().expect("projector compiles");
    projector
        .project(draft.to_string().as_bytes())
        .expect("valid draft projects")
        .canonical_bytes()
        .to_vec()
}

#[test]
fn contract_examples_validate_against_schema_and_roundtrip_jcs() {
    let validator =
        jsonschema::draft202012::new(&serde_json::from_slice(SCHEMA).expect("schema JSON"))
            .expect("schema compiles");
    let fixture: Value = serde_json::from_slice(EXAMPLES).expect("examples JSON");
    for entry in fixture["valid"].as_array().expect("valid array") {
        let binding_val = &entry["binding"];
        assert!(
            validator.validate(binding_val).is_ok(),
            "schema failed for {}",
            entry["id"]
        );
        let scope: SubscriptionScope =
            serde_json::from_value(binding_val.clone()).expect("deserialize");
        scope.validate().expect("valid scope");
        assert_eq!(scope.schema, SUBSCRIPTION_SCHEMA_V1);
        let bytes = scope.canonical_bytes().expect("canonical bytes");
        let reparsed: SubscriptionScope = serde_json::from_slice(&bytes).expect("reparse");
        assert_eq!(reparsed, scope);
        assert!(scope.digest().expect("digest").starts_with("sha256:"));
    }

    let mut unknown = fixture["valid"][0]["binding"].clone();
    unknown["extraField"] = json!("forbidden");
    assert!(validator.validate(&unknown).is_err());
    assert!(serde_json::from_value::<SubscriptionScope>(unknown).is_err());

    let mut bad_schema = fixture["valid"][0]["binding"].clone();
    bad_schema["schema"] = json!("billium.accounting.subscription.v99");
    assert!(validator.validate(&bad_schema).is_err());
    let bad: SubscriptionScope = serde_json::from_value(bad_schema).expect("deserializes");
    assert_eq!(bad.validate(), Err(ProblemCode::SchemaUnsupported));
}

#[test]
fn j2_currency_slice_does_not_narrow_ack_coverage_and_supports_independent_subscription() {
    let full = example_binding("multi_org_multi_currency_full");
    let b3 = example_binding("comparison_read_only_b3");
    let independent = example_binding("independent_eur_subscription");
    let ack = AckFacts {
        subscriber: full.coordinates.subscriber_ref.clone(),
        through: DecimalId::new(10450).expect("valid cursor"),
    };
    let envelopes = vec![
        projected_fact("org_alpha", "RUB", "100.00", "10449"),
        projected_fact("org_beta", "EUR", "25.50", "10450"),
    ];

    // Selecting RUB in UI restricts only the read slice.
    let rub_only = full
        .slice_by_currency(&full.coordinates, &full.recipient, &envelopes, ccy("RUB"))
        .expect("RUB slice allowed");
    assert_eq!(rub_only.len(), 1);
    let parsed: Value = serde_json::from_slice(&rub_only[0]).expect("envelope JSON");
    assert_eq!(parsed["money"]["currency"], "RUB");
    assert_eq!(parsed["buyerPartyRef"], "org_alpha");

    // Partial currency or organization coverage blocks ACK on the shared cursor.
    let all_orgs = set(["org_alpha".to_owned(), "org_beta".to_owned()]);
    let all_ccy = set([ccy("RUB"), ccy("EUR")]);
    assert_eq!(
        full.authorize_ack(
            &full.coordinates,
            &full.recipient,
            &ack,
            &all_orgs,
            &set([ccy("RUB")]),
        ),
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        full.authorize_ack(
            &full.coordinates,
            &full.recipient,
            &ack,
            &set(["org_alpha".to_owned()]),
            &all_ccy,
        ),
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        full.authorize_ack(
            &full.coordinates,
            &full.recipient,
            &ack,
            &all_orgs,
            &all_ccy
        ),
        Ok(ack.clone())
    );

    // B3 comparison mode allows read/slice, denies post and ACK even with full coverage.
    assert_eq!(
        b3.authorize(&b3.coordinates, &b3.recipient, SubscriptionOperation::Read),
        Ok(())
    );
    assert_eq!(
        b3.authorize(&b3.coordinates, &b3.recipient, SubscriptionOperation::Post),
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        b3.authorize(&b3.coordinates, &b3.recipient, SubscriptionOperation::Ack),
        Err(ProblemCode::AuthDenied)
    );
    let b3_ack = AckFacts {
        subscriber: b3.coordinates.subscriber_ref.clone(),
        through: ack.through,
    };
    assert_eq!(
        b3.authorize_ack(&b3.coordinates, &b3.recipient, &b3_ack, &all_orgs, &all_ccy),
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        b3.slice_by_currency(&b3.coordinates, &b3.recipient, &envelopes, ccy("EUR"))
            .expect("B3 read slice")
            .len(),
        1
    );

    // Uncovered organization or currency in stream fails closed.
    let foreign_org = vec![projected_fact("org_gamma", "RUB", "10.00", "10451")];
    assert_eq!(
        full.slice_by_currency(&full.coordinates, &full.recipient, &foreign_org, ccy("RUB")),
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        full.slice_by_currency(&full.coordinates, &full.recipient, &envelopes, ccy("USD")),
        Err(ProblemCode::AuthDenied)
    );

    // Independent subscription scoped to (org_beta, EUR) confirms independently.
    let eur_ack = AckFacts {
        subscriber: independent.coordinates.subscriber_ref.clone(),
        through: DecimalId::new(10450).expect("valid cursor"),
    };
    assert_eq!(
        independent.authorize_ack(
            &independent.coordinates,
            &independent.recipient,
            &eur_ack,
            &set(["org_beta".to_owned()]),
            &set([ccy("EUR")]),
        ),
        Ok(eur_ack)
    );
}

#[test]
fn j3_mutating_each_coordinate_or_target_is_denied_and_retry_preserves_boundary() {
    let scope = example_binding("multi_org_multi_currency_full");
    let ack = AckFacts {
        subscriber: scope.coordinates.subscriber_ref.clone(),
        through: DecimalId::new(10450).expect("valid cursor"),
    };
    let all_orgs = scope.coverage.organizations.clone();
    let all_ccy = scope.coverage.currencies.clone();
    let envelopes = vec![projected_fact("org_alpha", "RUB", "10.00", "10450")];

    let mutations: [(&str, SubscriptionCoordinates, RecipientTarget); 7] = [
        (
            "installationRef",
            SubscriptionCoordinates {
                installation_ref: "inst_other".into(),
                ..scope.coordinates.clone()
            },
            scope.recipient.clone(),
        ),
        (
            "sellerRef",
            SubscriptionCoordinates {
                seller_ref: "seller_other".into(),
                ..scope.coordinates.clone()
            },
            scope.recipient.clone(),
        ),
        (
            "environment",
            SubscriptionCoordinates {
                environment: "live".into(),
                ..scope.coordinates.clone()
            },
            scope.recipient.clone(),
        ),
        (
            "tenantRef",
            SubscriptionCoordinates {
                tenant_ref: "ten_01J00000000000000000000001".into(),
                ..scope.coordinates.clone()
            },
            scope.recipient.clone(),
        ),
        (
            "subscriberRef",
            SubscriptionCoordinates {
                subscriber_ref: "books-other".into(),
                ..scope.coordinates.clone()
            },
            scope.recipient.clone(),
        ),
        (
            "recipientRef",
            scope.coordinates.clone(),
            RecipientTarget {
                recipient_ref: "recipient_other".into(),
                ..scope.recipient.clone()
            },
        ),
        (
            "bookRef",
            scope.coordinates.clone(),
            RecipientTarget {
                book_ref: "book_other".into(),
                ..scope.recipient.clone()
            },
        ),
    ];

    for (field, coords, target) in mutations {
        for op in [
            SubscriptionOperation::Read,
            SubscriptionOperation::Post,
            SubscriptionOperation::Ack,
        ] {
            assert_eq!(
                scope.authorize(&coords, &target, op),
                Err(ProblemCode::AuthDenied),
                "{field} must deny {op:?}"
            );
        }
        assert_eq!(
            scope.slice_by_currency(&coords, &target, &envelopes, ccy("RUB")),
            Err(ProblemCode::AuthDenied),
            "{field} must deny read slice"
        );
        assert_eq!(
            scope.authorize_ack(&coords, &target, &ack, &all_orgs, &all_ccy),
            Err(ProblemCode::AuthDenied),
            "{field} must deny ack"
        );
    }

    // Wrong subscriber inside AckFacts payload is denied even with valid outer coordinates.
    let spoofed_ack = AckFacts {
        subscriber: "books-other".into(),
        through: ack.through,
    };
    assert_eq!(
        scope.authorize_ack(
            &scope.coordinates,
            &scope.recipient,
            &spoofed_ack,
            &all_orgs,
            &all_ccy,
        ),
        Err(ProblemCode::AuthDenied)
    );

    // Retry with the valid assignment succeeds and retains the exact boundary (10450).
    let accepted = scope
        .authorize_ack(
            &scope.coordinates,
            &scope.recipient,
            &ack,
            &all_orgs,
            &all_ccy,
        )
        .expect("valid retry succeeds");
    assert_eq!(accepted.through.get(), 10450);
}

#[test]
fn permissions_are_independent_and_empty_coverage_is_rejected() {
    let base = example_binding("multi_org_multi_currency_full");
    for (read, post, ack) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (true, true, false),
        (false, false, false),
    ] {
        let scope = SubscriptionScope::new(
            base.coordinates.clone(),
            base.recipient.clone(),
            SubscriptionPermissions::new(read, post, ack),
            base.coverage.clone(),
        )
        .expect("valid permission matrix");
        assert_eq!(
            scope
                .authorize(
                    &scope.coordinates,
                    &scope.recipient,
                    SubscriptionOperation::Read
                )
                .is_ok(),
            read
        );
        assert_eq!(
            scope
                .authorize(
                    &scope.coordinates,
                    &scope.recipient,
                    SubscriptionOperation::Post
                )
                .is_ok(),
            post
        );
        assert_eq!(
            scope
                .authorize(
                    &scope.coordinates,
                    &scope.recipient,
                    SubscriptionOperation::Ack
                )
                .is_ok(),
            ack
        );
    }

    assert_eq!(
        SubscriptionScope::new(
            base.coordinates.clone(),
            base.recipient.clone(),
            SubscriptionPermissions::full(),
            SubscriptionCoverage {
                organizations: BTreeSet::new(),
                currencies: base.coverage.currencies.clone(),
            },
        ),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        SubscriptionScope::new(
            base.coordinates.clone(),
            base.recipient.clone(),
            SubscriptionPermissions::full(),
            SubscriptionCoverage {
                organizations: base.coverage.organizations.clone(),
                currencies: BTreeSet::new(),
            },
        ),
        Err(ProblemCode::ValidationInvalid)
    );
}
