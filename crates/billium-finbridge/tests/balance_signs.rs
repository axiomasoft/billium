#![cfg(test)]

//! H12 diagnostic suite: subledger balance signs across all seven `balances.tsv`
//! series, replay/conflict isolation (J12), ordering and reversal invariance (J16),
//! correction/write-off (J17), and exposure separation (J18).
use std::collections::BTreeSet;

use billium_core::ProblemCode;
use billium_finbridge::{BalanceAmounts, FactProjector, FactType, SubscriptionOperation};
use serde_json::json;

#[path = "support/balance_fixtures.rs"]
mod fx;
#[path = "support/inbox.rs"]
mod inbox;

use fx::{assert_snap, b3_scope, ccy, draft_for, fold, project};

// Exact mirror of execution/15-billium/examples/balances.tsv:
// (series, fact_type, minor, open_receivables, unapplied_cash, open_exposures).
const BALANCES_TSV: &[(&str, &str, i64, i64, i64, i64)] = &[
    ("payment", "payment.captured", 100_000, 0, 100_000, 0),
    ("payment", "refund.succeeded", 25_000, 0, 75_000, 0),
    ("invoice", "invoice.issued", 10_000, 10_000, 0, 0),
    ("invoice", "payment.captured", 4_000, 10_000, 4_000, 0),
    ("invoice", "allocation.applied", 4_000, 6_000, 0, 0),
    ("invoice", "payment.captured", 3_000, 6_000, 3_000, 0),
    ("invoice", "allocation.applied", 3_000, 3_000, 0, 0),
    ("advance", "payment.captured", 10_000, 0, 10_000, 0),
    ("advance", "invoice.issued", 2_500, 2_500, 10_000, 0),
    ("advance", "allocation.applied", 2_500, 0, 7_500, 0),
    ("advance", "allocation.reversed", 2_500, 2_500, 10_000, 0),
    ("correction", "invoice.issued", 10_000, 10_000, 0, 0),
    ("correction", "payment.captured", 10_000, 10_000, 10_000, 0),
    ("correction", "allocation.applied", 10_000, 0, 0, 0),
    ("correction", "allocation.reversed", 2_000, 2_000, 2_000, 0),
    ("correction", "credit_note.issued", 2_000, 0, 2_000, 0),
    ("correction", "refund.succeeded", 2_000, 0, 0, 0),
    ("writeoff", "invoice.issued", 1_000, 1_000, 0, 0),
    ("writeoff", "write_off.recorded", 1_000, 0, 0, 0),
    ("excess", "payment.captured", 10_000, 0, 10_000, 0),
    ("excess", "exposure.over_capture", 500, 0, 10_000, 500),
    ("disputes", "exposure.over_refund", 200, 0, 0, 200),
    ("disputes", "exposure.discrepancy", 300, 0, 0, 500),
];

#[test]
fn all_seven_balances_tsv_series_match_on_every_step() {
    let p = FactProjector::new().expect("projector");
    let rub = ccy("RUB");
    let mut series_order = Vec::new();
    let mut unique = BTreeSet::new();
    for &(s, ..) in BALANCES_TSV {
        if unique.insert(s) {
            series_order.push(s);
        }
    }
    assert_eq!((series_order.len(), BALANCES_TSV.len()), (7, 23));

    for series in series_order {
        let mut total = BalanceAmounts::default();
        let (mut last_pay, mut last_inv, mut last_alloc) = (None, None, None);
        let mut cursor = 0_i64;
        for &(s, ft, minor, ar, cash, exp) in BALANCES_TSV.iter().filter(|r| r.0 == series) {
            cursor += 1;
            let orig = match ft {
                "refund.succeeded" => last_pay.as_deref(),
                "credit_note.issued" => last_inv.as_deref(),
                "allocation.reversed" => last_alloc.as_deref(),
                _ => None,
            };
            let agg = format!("agg_{s}_{cursor}");
            let fact = project(&p, &draft_for(ft, cursor, minor, "RUB", &agg, orig));
            match ft {
                "payment.captured" => last_pay = Some(fact.source_fact_ref().to_owned()),
                "invoice.issued" => last_inv = Some(fact.source_fact_ref().to_owned()),
                "allocation.applied" => last_alloc = Some(fact.source_fact_ref().to_owned()),
                _ => {}
            }
            let (next, delta) = fold(total, fact.canonical_bytes(), rub).expect("fold");
            assert!(delta.is_some());
            total = next;
            let d1 = assert_snap(cursor, rub, total, (ar, cash, exp));
            let d2 = assert_snap(cursor, rub, total, (ar, cash, exp));
            assert_eq!(d1, d2, "{s}:{cursor}");
        }
    }
}

#[test]
fn j12_payment_replay_and_one_kopek_conflict_stop_transfer() {
    let scope = b3_scope();
    let (c, r) = (&scope.coordinates, &scope.recipient);
    assert_eq!(scope.authorize(c, r, SubscriptionOperation::Read), Ok(()));
    assert_eq!(
        scope.authorize(c, r, SubscriptionOperation::Post),
        Err(ProblemCode::AuthDenied)
    );
    assert_eq!(
        scope.authorize(c, r, SubscriptionOperation::Ack),
        Err(ProblemCode::AuthDenied)
    );

    let (p, rub) = (FactProjector::new().expect("projector"), ccy("RUB"));
    let (mut inbox, mut total) = (inbox::Inbox::default(), BalanceAmounts::default());

    let pay_d = draft_for("payment.captured", 1, 100_000, "RUB", "pay_j12_1", None);
    let pay = project(&p, &pay_d);
    assert_eq!(inbox.ingest(&p, pay.canonical_bytes()).unwrap(), "applied");
    total = fold(total, pay.canonical_bytes(), rub).unwrap().0;
    assert_snap(1, rub, total, (0, 100_000, 0));

    let mut replay_d = pay_d.clone();
    replay_d["cursorSeq"] = json!("2");
    replay_d["money"]["amount"] = json!("1000.0");
    let replay = project(&p, &replay_d);
    assert_eq!(replay.source_fact_ref(), pay.source_fact_ref());
    assert_eq!(
        replay.economic_content_sha256(),
        pay.economic_content_sha256()
    );
    assert_eq!(
        inbox.ingest(&p, replay.canonical_bytes()).unwrap(),
        "noopAlreadyApplied"
    );
    assert_eq!(inbox.accepted.len(), 1);
    assert_snap(1, rub, total, (0, 100_000, 0));

    let refund = project(
        &p,
        &draft_for(
            "refund.succeeded",
            3,
            25_000,
            "RUB",
            "ref_j12_1",
            Some(pay.source_fact_ref()),
        ),
    );
    assert_eq!(
        inbox.ingest(&p, refund.canonical_bytes()).unwrap(),
        "applied"
    );
    total = fold(total, refund.canonical_bytes(), rub).unwrap().0;
    assert_eq!(inbox.accepted.len(), 2);
    let settled_digest = assert_snap(3, rub, total, (0, 75_000, 0));

    let mut conflict_d = pay_d;
    conflict_d["cursorSeq"] = json!("4");
    conflict_d["money"]["amount"] = json!("1000.01");
    let conflict = project(&p, &conflict_d);
    assert_eq!(conflict.source_fact_ref(), pay.source_fact_ref());
    assert_ne!(
        conflict.economic_content_sha256(),
        pay.economic_content_sha256()
    );
    assert_eq!(
        inbox.ingest(&p, conflict.canonical_bytes()).unwrap(),
        "PAYLOAD_CONFLICT_SAME_FACT_REF"
    );
    assert_eq!(inbox.accepted.len(), 2);
    assert_eq!(inbox.quarantine, [conflict.canonical_bytes()]);

    let recomputed = [pay.canonical_bytes(), refund.canonical_bytes()]
        .into_iter()
        .fold(BalanceAmounts::default(), |acc, raw| {
            fold(acc, raw, rub).unwrap().0
        });
    assert_eq!(
        assert_snap(3, rub, recomputed, (0, 75_000, 0)),
        settled_digest
    );
}

#[test]
fn j16_invoice_and_advance_reordering_and_reversal() {
    let (p, rub) = (FactProjector::new().expect("projector"), ccy("RUB"));
    let run = |seq: &[(&str, i64)]| {
        let mut total = BalanceAmounts::default();
        let (mut inv_ref, mut alloc_ref) = (None, None);
        seq.iter()
            .enumerate()
            .map(|(i, &(ft, minor))| {
                let cur = (i + 1) as i64;
                let orig = match ft {
                    "allocation.reversed" => alloc_ref.as_deref(),
                    "credit_note.issued" => inv_ref.as_deref(),
                    _ => None,
                };
                let agg = format!("j16_{cur}");
                let fact = project(&p, &draft_for(ft, cur, minor, "RUB", &agg, orig));
                if ft == "invoice.issued" {
                    inv_ref = Some(fact.source_fact_ref().to_owned());
                } else if ft == "allocation.applied" {
                    alloc_ref = Some(fact.source_fact_ref().to_owned());
                }
                total = fold(total, fact.canonical_bytes(), rub).unwrap().0;
                total
            })
            .collect::<Vec<_>>()
    };

    let inv_a = run(&[
        ("invoice.issued", 10_000),
        ("payment.captured", 4_000),
        ("allocation.applied", 4_000),
        ("payment.captured", 3_000),
        ("allocation.applied", 3_000),
    ]);
    let inv_b = run(&[
        ("payment.captured", 4_000),
        ("invoice.issued", 10_000),
        ("allocation.applied", 4_000),
        ("payment.captured", 3_000),
        ("allocation.applied", 3_000),
    ]);
    assert_eq!(inv_a[1], BalanceAmounts::new(10_000, 4_000, 0));
    assert_eq!(inv_b[1], inv_a[1]);
    assert_eq!(inv_a[4], BalanceAmounts::new(3_000, 0, 0));
    assert_eq!(inv_b[4], inv_a[4]);

    let adv_a = run(&[
        ("payment.captured", 10_000),
        ("invoice.issued", 2_500),
        ("allocation.applied", 2_500),
        ("allocation.reversed", 2_500),
    ]);
    let adv_b = run(&[
        ("invoice.issued", 2_500),
        ("payment.captured", 10_000),
        ("allocation.applied", 2_500),
        ("allocation.reversed", 2_500),
    ]);
    assert_eq!(adv_a[2], BalanceAmounts::new(0, 7_500, 0));
    assert_eq!(adv_b[2], adv_a[2]);
    assert_eq!(adv_a[3], BalanceAmounts::new(2_500, 10_000, 0));
    assert_eq!(adv_b[3], adv_a[3]);
}

#[test]
fn j17_correction_replay_and_writeoff() {
    let (p, rub) = (FactProjector::new().expect("projector"), ccy("RUB"));
    let (mut inbox, mut total) = (inbox::Inbox::default(), BalanceAmounts::default());
    let (mut net_cash, mut net_alloc) = (0_i64, 0_i64);
    let (mut inv_ref, mut pay_ref, mut alloc_ref, mut ref_d) = (None, None, None, None);

    for (i, (ft, minor)) in [
        ("invoice.issued", 10_000_i64),
        ("payment.captured", 10_000),
        ("allocation.applied", 10_000),
        ("allocation.reversed", 2_000),
        ("credit_note.issued", 2_000),
        ("refund.succeeded", 2_000),
    ]
    .into_iter()
    .enumerate()
    {
        let cur = (i + 1) as i64;
        let orig = match ft {
            "allocation.reversed" => alloc_ref.as_deref(),
            "credit_note.issued" => inv_ref.as_deref(),
            "refund.succeeded" => pay_ref.as_deref(),
            _ => None,
        };
        let d = draft_for(ft, cur, minor, "RUB", &format!("corr_{cur}"), orig);
        let fact = project(&p, &d);
        assert_eq!(inbox.ingest(&p, fact.canonical_bytes()).unwrap(), "applied");
        match ft {
            "invoice.issued" => inv_ref = Some(fact.source_fact_ref().to_owned()),
            "payment.captured" => {
                pay_ref = Some(fact.source_fact_ref().to_owned());
                net_cash += minor;
            }
            "allocation.applied" => {
                alloc_ref = Some(fact.source_fact_ref().to_owned());
                net_alloc += minor;
            }
            "allocation.reversed" => net_alloc -= minor,
            "refund.succeeded" => {
                net_cash -= minor;
                ref_d = Some(d);
            }
            _ => {}
        }
        total = fold(total, fact.canonical_bytes(), rub).unwrap().0;
    }
    assert_eq!((net_cash, net_alloc), (8_000, 8_000));
    assert_snap(6, rub, total, (0, 0, 0));

    let mut replay_ref = ref_d.expect("refund draft");
    replay_ref["cursorSeq"] = json!("7");
    assert_eq!(
        inbox
            .ingest(&p, project(&p, &replay_ref).canonical_bytes())
            .unwrap(),
        "noopAlreadyApplied"
    );
    assert_snap(6, rub, total, (0, 0, 0));

    let wo = BalanceAmounts::movement(FactType::WriteOffRecorded, 1_000).unwrap();
    assert_eq!(wo, BalanceAmounts::new(-1_000, 0, 0));
    let wo_tot = BalanceAmounts::movement(FactType::InvoiceIssued, 1_000)
        .unwrap()
        .checked_add(wo)
        .unwrap();
    assert_snap(2, rub, wo_tot, (0, 0, 0));
}

#[test]
fn j18_excess_and_disputes_keep_cash_and_exposure_separate() {
    let (p, rub) = (FactProjector::new().expect("projector"), ccy("RUB"));
    let pay = project(
        &p,
        &draft_for("payment.captured", 1, 10_000, "RUB", "exc_p", None),
    );
    let exc = project(
        &p,
        &draft_for("exposure.over_capture", 2, 500, "RUB", "exc_e", None),
    );
    let (t1, m1) = fold(BalanceAmounts::default(), pay.canonical_bytes(), rub).unwrap();
    assert_eq!(m1, Some(BalanceAmounts::new(0, 10_000, 0)));
    assert_snap(1, rub, t1, (0, 10_000, 0));
    let (t2, m2) = fold(t1, exc.canonical_bytes(), rub).unwrap();
    assert_eq!(m2, Some(BalanceAmounts::new(0, 0, 500)));
    assert_snap(2, rub, t2, (0, 10_000, 500));

    let exc_str = std::str::from_utf8(exc.canonical_bytes()).unwrap();
    for gl in [
        format!("{}.{}", "62", "02"),
        format!("{}.{}", "76", "09"),
        format!("{}{}", "debit", "Account"),
        format!("{}{}", "credit", "Account"),
        format!("{}{}", "rsbu", "Account"),
    ] {
        assert!(!exc_str.contains(&gl), "forbidden GL token: {gl}");
    }
    assert_eq!(
        (9_500 + 500, 500),
        (t2.unapplied_cash_minor, t2.open_exposures_minor)
    );

    let d1 = project(
        &p,
        &draft_for("exposure.over_refund", 1, 200, "RUB", "dsp_1", None),
    );
    let d2 = project(
        &p,
        &draft_for("exposure.discrepancy", 2, 300, "RUB", "dsp_2", None),
    );
    let (dt1, dm1) = fold(BalanceAmounts::default(), d1.canonical_bytes(), rub).unwrap();
    assert_eq!(dm1, Some(BalanceAmounts::new(0, 0, 200)));
    assert_snap(1, rub, dt1, (0, 0, 200));
    let (dt2, dm2) = fold(dt1, d2.canonical_bytes(), rub).unwrap();
    assert_eq!(dm2, Some(BalanceAmounts::new(0, 0, 300)));
    assert_snap(2, rub, dt2, (0, 0, 500));
}
