use std::error::Error;

use billium_core::{CurrencyCode, Money, ProblemCode};
use billium_execution::{
    AttemptState, RefundAllocationPolicy, RefundAllocationRequest, RefundCapacityState,
    RefundLineBasis, RefundTarget,
};

fn l09_basis(cur: CurrencyCode, lines: &[(&str, i64)]) -> Vec<RefundLineBasis> {
    let z = Money::new(0, cur);
    lines
        .iter()
        .map(|(r, m)| RefundLineBasis {
            obligation_ref: (*r).into(),
            confirmed: Money::new(*m, cur),
            refunded: z,
            held: z,
        })
        .collect()
}

fn l09_req(cur: CurrencyCode, op: &str, m: i64, target: RefundTarget) -> RefundAllocationRequest {
    RefundAllocationRequest {
        operation_ref: op.into(),
        amount: Money::new(m, cur),
        policy: RefundAllocationPolicy::ProportionalRemainingL09,
        target,
    }
}

/// Pure E51a L09 reference scenarios (Z73, Z58, Z59, Z60) compared against PG19 `refund/1`.
pub(super) fn verify_l09_scenarios(cur: CurrencyCode) -> Result<(), Box<dyn Error>> {
    // Z73: L09 gives (4000, 6500) and remaining (8000, 13000) in both orders (total 21000).
    for lines in [
        [("obl-a", 12_000), ("obl-b", 19_500)],
        [("obl-b", 19_500), ("obl-a", 12_000)],
    ] {
        let mut st = RefundCapacityState::from_confirmed(&l09_basis(cur, &lines))?;
        let (p, rep) =
            st.reserve_refund(&l09_req(cur, "z73-l09", 10_500, RefundTarget::AllEligible))?;
        assert!(!rep && p.total_capacity_after.minor == 21_000);
        let shares: Vec<_> = p.lines.iter().map(|l| l.share.minor).collect();
        let rem: Vec<_> = p.lines.iter().map(|l| l.remaining_after.minor).collect();
        assert_eq!((shares, rem), (vec![4_000, 6_500], vec![8_000, 13_000]));
    }
    // Z58: 10500 -> 7000 -> replay -> 14001 rejected -> exact 14000.
    let mut z58 = RefundCapacityState::from_confirmed(&l09_basis(
        cur,
        &[("obl-a", 12_000), ("obl-b", 19_500)],
    ))?;
    let (p1, _) = z58.reserve_refund(&l09_req(cur, "z58-1", 10_500, RefundTarget::AllEligible))?;
    assert_eq!(
        (p1.lines[0].share.minor, p1.lines[1].share.minor),
        (4_000, 6_500)
    );
    z58.confirm_refund("z58-1")?;
    let (p2, _) = z58.reserve_refund(&l09_req(cur, "z58-2", 7_000, RefundTarget::AllEligible))?;
    assert_eq!(
        (p2.lines[0].share.minor, p2.lines[1].share.minor),
        (2_667, 4_333)
    );
    assert_eq!(
        (
            p2.lines[0].remaining_after.minor,
            p2.lines[1].remaining_after.minor
        ),
        (5_333, 8_667)
    );
    z58.confirm_refund("z58-2")?;
    let (first_replay, replayed) =
        z58.reserve_refund(&l09_req(cur, "z58-1", 10_500, RefundTarget::AllEligible))?;
    assert!(replayed && first_replay == p1);
    assert_eq!(
        z58.reserve_refund(&l09_req(cur, "z58-over", 14_001, RefundTarget::AllEligible)),
        Err(ProblemCode::RefundCapacityExceeded)
    );
    let (p3, _) = z58.reserve_refund(&l09_req(cur, "z58-3", 14_000, RefundTarget::AllEligible))?;
    assert_eq!(
        (
            p3.lines[0].remaining_after.minor,
            p3.lines[1].remaining_after.minor
        ),
        (0, 0)
    );
    // Z59: all 6 permutations yield (2,2,1) -> (448,448,99) -> (1,0,0) -> (447,448,99); conflict 2.
    let base = [("obl-a", 450), ("obl-b", 450), ("obl-c", 100)];
    for perm in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let ord = [base[perm[0]], base[perm[1]], base[perm[2]]];
        let mut st = RefundCapacityState::from_confirmed(&l09_basis(cur, &ord))?;
        let (s1, _) = st.reserve_refund(&l09_req(cur, "z59-1", 5, RefundTarget::AllEligible))?;
        assert_eq!(
            s1.lines.iter().map(|l| l.share.minor).collect::<Vec<_>>(),
            vec![2, 2, 1]
        );
        st.confirm_refund("z59-1")?;
        let (s2, _) = st.reserve_refund(&l09_req(cur, "z59-2", 1, RefundTarget::AllEligible))?;
        assert_eq!(
            s2.lines.iter().map(|l| l.share.minor).collect::<Vec<_>>(),
            vec![1, 0, 0]
        );
        st.confirm_refund("z59-2")?;
        assert_eq!(
            st.reserve_refund(&l09_req(cur, "z59-2", 2, RefundTarget::AllEligible)),
            Err(ProblemCode::IdempotencyConflict)
        );
        let rem: Vec<_> = st
            .current_basis()?
            .iter()
            .map(|l| Ok::<_, ProblemCode>(l.remaining()?.minor))
            .collect::<Result<_, _>>()?;
        assert_eq!(rem, vec![447, 448, 99]);
    }
    // Z60: targeted B=19500 holds B, leaves A=12000 available, reads original & adjustment separately.
    let mut z60 = RefundCapacityState::from_confirmed(&l09_basis(
        cur,
        &[("obl-a", 12_000), ("obl-b", 19_500)],
    ))?;
    let t_b = RefundTarget::SelectedLines {
        obligation_refs: vec!["obl-b".into()],
    };
    z60.reserve_refund(&l09_req(cur, "z60-b", 19_500, t_b.clone()))?;
    assert!(!z60.can_issue_line("obl-b")? && z60.can_issue_line("obl-a")?);
    assert_eq!(
        z60.reserve_refund(&l09_req(cur, "z60-b-dup", 19_500, t_b)),
        Err(ProblemCode::RefundCapacityExceeded)
    );
    z60.confirm_refund("z60-b")?;
    assert_eq!(z60.adjustments().len(), 1);
    assert_eq!(z60.adjustments()[0].state, AttemptState::Confirmed);
    assert_eq!(z60.original_distribution()[1].confirmed.minor, 19_500);
    Ok(())
}
