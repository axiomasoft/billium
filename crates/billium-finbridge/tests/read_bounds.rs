#![cfg(test)]

//! Local read boundary checks (H03): page limits, `through`, zero balance,
//! missing/gapped positions, truncated NDJSON archives, and prefix-only ACK.
use billium_core::{CurrencyCode, DecimalId, ProblemCode, sha256_digest};
use billium_finbridge::{
    AckFacts, FactPage, FactProjector, MAX_PAGE_LIMIT, MIN_PAGE_LIMIT, READ_BOUNDS_SCHEMA_V1,
    ReadBalance, ReadFacts, parse_archive_ndjson, validate_ack_prefix,
};
use serde_json::{Value, json};

const SCHEMA: &[u8] = include_bytes!("../../../contracts/finbridge/read-bounds-v1.json");
const EXAMPLES: &[u8] = include_bytes!("../../../contracts/finbridge/read_bounds_v1_examples.json");
const FACT_EXAMPLES: &[u8] = include_bytes!("../../../contracts/finbridge/fact_v1_examples.json");

fn ccy(code: &str) -> CurrencyCode {
    code.parse().expect("valid currency code")
}

fn envelope(cursor: i64, amount: &str) -> Vec<u8> {
    let fixtures: Vec<Value> = serde_json::from_slice(FACT_EXAMPLES).expect("valid fixtures");
    let mut draft = fixtures
        .into_iter()
        .find(|v| v["factType"] == "payment.captured")
        .expect("payment.captured");
    for field in ["schema", "sourceFactRef", "digest"] {
        draft.as_object_mut().expect("object").remove(field);
    }
    draft["cursorSeq"] = json!(cursor.to_string());
    draft["money"] = json!({"currency": "RUB", "amount": amount});
    FactProjector::new()
        .expect("projector")
        .project(draft.to_string().as_bytes())
        .expect("valid draft")
        .canonical_bytes()
        .to_vec()
}

#[test]
fn read_bounds_contract_schema_and_control_pairs_match() {
    let validator =
        jsonschema::draft202012::new(&serde_json::from_slice(SCHEMA).expect("schema JSON"))
            .expect("schema compiles");
    let fixture: Value = serde_json::from_slice(EXAMPLES).expect("examples JSON");
    assert!(validator.validate(&fixture["contract"]).is_ok());
    assert_eq!(fixture["contract"]["schema"], READ_BOUNDS_SCHEMA_V1);
    assert_eq!(MIN_PAGE_LIMIT, 1);
    assert_eq!(MAX_PAGE_LIMIT, 100);

    for valid in fixture["pageBounds"]["valid"].as_array().expect("valid") {
        let query: ReadFacts = serde_json::from_value(valid.clone()).expect("deserialize");
        assert!(query.validate().is_ok(), "{valid}");
    }
    for invalid in fixture["pageBounds"]["rejected"]
        .as_array()
        .expect("rejected")
    {
        let mut raw = invalid.clone();
        raw.as_object_mut().expect("object").remove("reason");
        let parsed = serde_json::from_value::<ReadFacts>(raw)
            .ok()
            .and_then(|q| q.validate().ok());
        assert!(parsed.is_none(), "{invalid}");
    }

    let mut bad_contract = fixture["contract"].clone();
    bad_contract["maxPageLimit"] = json!(101);
    assert!(validator.validate(&bad_contract).is_err());
}

#[test]
fn j4_page_limits_through_and_empty_page_preservation() {
    let e1 = envelope(1, "10.00");
    let e2 = envelope(2, "20.00");

    // Page of 1 after 0 returns cursor 1 and through=1.
    let q1 = ReadFacts {
        after_cursor: 0,
        limit: 1,
    };
    let p1 = FactPage::from_rows(q1, vec![(1, e1.clone())]).expect("limit 1 valid");
    assert_eq!(p1.through, 1);
    assert_eq!(p1.validate(q1), Ok(vec![1]));

    // Page of 100 after 0 returns cursors [1, 2] and through=2.
    let q100 = ReadFacts {
        after_cursor: 0,
        limit: 100,
    };
    let p100 =
        FactPage::from_rows(q100, vec![(1, e1.clone()), (2, e2.clone())]).expect("limit 100 valid");
    assert_eq!(p100.through, 2);
    assert_eq!(p100.validate(q100), Ok(vec![1, 2]));

    // Empty page preserves after_cursor unchanged.
    let q_empty = ReadFacts {
        after_cursor: 2,
        limit: 100,
    };
    let p_empty = FactPage::from_rows(q_empty, vec![]).expect("empty page valid");
    assert_eq!(p_empty.through, 2);
    assert_eq!(p_empty.validate(q_empty), Ok(vec![]));

    // Empty page that drifts through must be rejected.
    let drifted = FactPage {
        through: 3,
        envelopes: vec![],
    };
    assert_eq!(
        drifted.validate(q_empty),
        Err(ProblemCode::ValidationInvalid)
    );

    // Over-limit, wrong order, duplicate, or cursor <= after_cursor rejected.
    assert_eq!(
        FactPage::from_rows(q1, vec![(1, e1.clone()), (2, e2.clone())]),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        FactPage::from_rows(q100, vec![(2, e2.clone()), (1, e1.clone())]),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        FactPage::from_rows(
            ReadFacts {
                after_cursor: 1,
                limit: 10
            },
            vec![(1, e1.clone())]
        ),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        FactPage {
            through: 1,
            envelopes: vec![e1, e2],
        }
        .validate(q100),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        ReadFacts {
            after_cursor: -1,
            limit: 1
        }
        .validate(),
        Err(ProblemCode::ValidationInvalid)
    );
    for bad_limit in [0, 101] {
        assert_eq!(
            ReadFacts {
                after_cursor: 0,
                limit: bad_limit
            }
            .validate(),
            Err(ProblemCode::ValidationInvalid)
        );
    }
}

#[test]
fn j5_zero_balance_missing_position_truncated_archive_and_retry() {
    let fixture: Value = serde_json::from_slice(EXAMPLES).expect("examples JSON");
    let zero = ReadBalance::zero_snapshot(ccy("RUB")).expect("zero balance");
    let zero_json = serde_json::to_value(zero).expect("serialize");
    assert_eq!(zero_json, fixture["balanceCursorZero"]);

    // Negative and missing positive positions fail closed; cursor 0 and committed positions pass.
    assert_eq!(
        ReadBalance {
            at_cursor_seq: -1,
            currency: ccy("RUB"),
        }
        .validate_committed(&[10, 11]),
        Err(ProblemCode::ValidationInvalid)
    );
    assert!(
        ReadBalance {
            at_cursor_seq: 0,
            currency: ccy("RUB"),
        }
        .validate_committed(&[10, 11])
        .is_ok()
    );
    assert!(
        ReadBalance {
            at_cursor_seq: 11,
            currency: ccy("RUB"),
        }
        .validate_committed(&[10, 11])
        .is_ok()
    );
    assert_eq!(
        ReadBalance {
            at_cursor_seq: 12,
            currency: ccy("RUB"),
        }
        .validate_committed(&[10, 11]),
        Err(ProblemCode::ValidationInvalid)
    );

    // Complete LF-terminated archive parses; mid-line truncation and digest mismatch fail; retry succeeds.
    let e1 = envelope(10, "100.00");
    let e2 = envelope(11, "200.00");
    let mut full_archive = Vec::new();
    full_archive.extend_from_slice(&e1);
    full_archive.push(b'\n');
    full_archive.extend_from_slice(&e2);
    full_archive.push(b'\n');
    let digest = sha256_digest(&full_archive);
    let query = ReadFacts {
        after_cursor: 9,
        limit: 100,
    };

    let truncated_mid_line = &full_archive[..full_archive.len() - 12];
    assert_eq!(
        parse_archive_ndjson(query, truncated_mid_line, None),
        Err(ProblemCode::ValidationInvalid)
    );
    let missing_trailing_lf = &full_archive[..full_archive.len() - 1];
    assert_eq!(
        parse_archive_ndjson(query, missing_trailing_lf, None),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        parse_archive_ndjson(
            query,
            &full_archive,
            Some("sha256:0000000000000000000000000000000000000000000000000000000000000000")
        ),
        Err(ProblemCode::ValidationInvalid)
    );

    // Retry with the complete archive succeeds identically.
    let parsed = parse_archive_ndjson(query, &full_archive, Some(&digest)).expect("valid retry");
    assert_eq!(parsed.through, 11);
    assert_eq!(parsed.envelopes, vec![e1, e2]);

    // Empty archive keeps after_cursor.
    let empty = parse_archive_ndjson(
        ReadFacts {
            after_cursor: 11,
            limit: 10,
        },
        b"",
        None,
    )
    .expect("empty archive");
    assert_eq!(empty.through, 11);
    assert!(empty.envelopes.is_empty());
}

#[test]
fn ack_accepts_only_committed_gap_free_prefix_and_never_regresses() {
    let ack = |through: i64| AckFacts {
        subscriber: "books".into(),
        through: DecimalId::new(through).expect("positive cursor"),
    };
    // Imported stream starting at 10448 requires no fabricated cursor 1.
    let imported = [10448, 10449, 10450];
    assert_eq!(validate_ack_prefix(&imported, 0, &ack(10448)), Ok(10448));
    assert_eq!(
        validate_ack_prefix(&imported, 10448, &ack(10450)),
        Ok(10450)
    );
    // Stale retry of a valid committed cursor keeps the higher saved watermark.
    assert_eq!(
        validate_ack_prefix(&imported, 10450, &ack(10449)),
        Ok(10450)
    );
    // Missing position before stream start or beyond watermark rejected.
    assert_eq!(
        validate_ack_prefix(&imported, 0, &ack(10447)),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        validate_ack_prefix(&imported, 10450, &ack(10451)),
        Err(ProblemCode::ValidationInvalid)
    );
    // Gap at 12 blocks ACK at 13, while ACK of the contiguous prefix [10, 11] succeeds.
    let gapped = [10, 11, 13];
    assert_eq!(validate_ack_prefix(&gapped, 0, &ack(11)), Ok(11));
    assert_eq!(
        validate_ack_prefix(&gapped, 11, &ack(12)),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        validate_ack_prefix(&gapped, 11, &ack(13)),
        Err(ProblemCode::ValidationInvalid)
    );
    // Gap between current_ack and the start of the supplied committed slice must fail.
    assert_eq!(
        validate_ack_prefix(&[5, 6], 3, &ack(6)),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(validate_ack_prefix(&[4, 5, 6], 3, &ack(6)), Ok(6));
}
