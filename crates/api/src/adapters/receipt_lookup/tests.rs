use super::*;

#[test]
fn reversal_binds_the_original_allocation_without_reissuing_it() {
    let scope = MultiSellerScope {
        tenant_id: "tenant".into(),
        installation_ref: "i".into(),
        environment: "test".into(),
        seller_ref: "a".into(),
    };
    let mut original = host::scoped(&scope);
    original["hash_profile"] = profile::LEGACY.into();
    original["schema_hash"] = profile::HASH.into();
    original["opaque_digest"] = "digest".into();
    original["command_class"] = "allocate".into();
    original["target_pk"] = "allocation".into();
    let before = original.clone();
    let input = json!({"originalEntryRef":"allocation"});
    let receipt = reversal(&scope, &input, "digest", &original).ok();
    assert_eq!(
        receipt,
        Some(
            json!({"operation":"reverseAllocation","originalEntryRef":"allocation",
            "specHash":CURRENT_HASH,"references":{"legacy_digest":"digest","profile":profile::LEGACY}})
        )
    );
    assert!(reversal(&scope, &input, "other", &original).is_err());
    assert!(
        reversal(
            &scope,
            &json!({"originalEntryRef":"other"}),
            "digest",
            &original
        )
        .is_err()
    );
    assert_eq!(original, before);
}

#[test]
fn omitting_a_legacy_digest_cannot_bypass_allocation_verification() {
    let scope = MultiSellerScope {
        tenant_id: "tenant".into(),
        installation_ref: "inst".into(),
        environment: "test".into(),
        seller_ref: "school:A".into(),
    };
    let payload = json!({"references":profile::references("digest"),"target_pk":"legacy"});
    let events = [events_pull::event(&scope, "allocate", &payload).unwrap()];
    assert!(matches!(
        require_native_entry(&events, &json!("legacy")),
        Err(envelope_v2_auth::Failure(403, "operation_denied"))
    ));
    assert!(require_native_entry(&events, &json!("native")).is_ok());
}

#[test]
fn intent_freezes_order_and_rejects_repeated_targets_or_foreign_scope() {
    let op = "declareSettlementIntent";
    let mut input = json!({"billingAccountRef":"account","businessIntentRef":"intent",
        "currency":"RUB","obligationRefs":["b","a"],"policyVersion":"pro_rata_open/1"});
    let (stream, receipt) = native_receipt(op, input.clone()).ok().unwrap();
    assert_eq!(stream, "declareSettlementIntent/intent");
    assert_eq!(receipt["obligationRefs"], json!(["b", "a"]));
    assert_eq!(receipt["specHash"], CURRENT_HASH);
    input["sellerRef"] = "school:B".into();
    assert!(native_receipt(op, input.clone()).is_err());
    input.as_object_mut().unwrap().remove("sellerRef");
    for targets in [json!([]), json!(["b", "b"]), json!([""])] {
        input["obligationRefs"] = targets;
        assert!(native_receipt(op, input.clone()).is_err());
    }
}

#[test]
fn adjustment_requires_an_exact_nonzero_signed_delta() {
    let op = "adjustObligation";
    let mut input = json!({"billingAccountRef":"account","obligationRef":"obl",
        "adjustmentRef":"adjust","causeRef":"reason","money":{"minor":"-123","currency":"RUB"}});
    let (stream, receipt) = native_receipt(op, input.clone()).ok().unwrap();
    assert_eq!(stream, "adjustObligation/adjust");
    assert_eq!(receipt["money"], input["money"]);
    for amount in [json!("0"), json!(123), json!("-9223372036854775808")] {
        input["money"]["minor"] = amount;
        assert!(native_receipt(op, input.clone()).is_err());
    }
}

#[test]
fn credit_note_publishes_validated_lines_within_the_adopted_seller() {
    let scope = MultiSellerScope {
        tenant_id: "tenant".into(),
        installation_ref: "inst".into(),
        environment: "test".into(),
        seller_ref: "school:A".into(),
    };
    let op = "issueCreditNote";
    let mut input = json!({"billingAccountRef":"account","invoiceRef":"inv","creditNoteRef":"cn",
        "mode":"open_only","reason":"return","lines":[{"obligationRef":"a",
        "money":{"minor":"123","currency":"RUB"}}]});
    let (stream, receipt) = native_receipt(op, input.clone()).ok().unwrap();
    assert_eq!(stream, "issueCreditNote/cn");
    let event = events_pull::event(&scope, op, &json!({"receipt":receipt})).unwrap();
    assert_eq!(event["type"], "credit_note.issued");
    assert_eq!(event["payload"]["receipt"]["lines"], input["lines"]);
    assert!(events_pull::check_scope(&scope, &event).is_ok());
    let other = MultiSellerScope {
        seller_ref: "school:B".into(),
        ..scope
    };
    assert!(events_pull::check_scope(&other, &event).is_err());
    input["lines"]
        .as_array_mut()
        .unwrap()
        .push(json!({"obligationRef":"b","money":{"minor":"1","currency":"EUR"}}));
    assert!(native_receipt(op, input).is_err());
}

#[test]
fn native_reversal_reserves_the_entry_across_correction_keys_without_legacy_evidence() {
    let op = "reverseAllocation";
    let mut input = json!({"billingAccountRef":"account","originalEntryRef":"entry",
        "reversalRef":"first","cause":"refund","remainder":{"minor":"9","currency":"RUB"}});
    let (stream, receipt) = native_receipt(op, input.clone()).ok().unwrap();
    assert_eq!(stream, "reverseAllocation/entry");
    assert_eq!(receipt["specHash"], CURRENT_HASH);
    assert_eq!(receipt["operation"], op);
    assert_eq!(receipt["remainder"], input["remainder"]);
    assert!(receipt.get("references").is_none());
    input["reversalRef"] = "second".into();
    assert_eq!(native_receipt(op, input.clone()).ok().unwrap().0, stream);
    input["legacy_digest"] = Value::Null;
    assert!(native_receipt(op, input.clone()).is_err());
    assert!(matches!(
        native_receipt("unknown", input),
        Err(envelope_v2_auth::Failure(403, "operation_denied"))
    ));
}
