use billium_core::{PrefixedUlid, ProblemCode};
use billium_platform::valid_reference;

use crate::RecordObligation;

/// Canonical prefix tying an obligation basis to a booked rating charge.
pub const CHARGE_BASIS_PREFIX: &str = "charge:";

/// Parsed economic basis classification for charge-backed obligations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChargeBasis<'a> {
    /// Non-charge basis (legacy or schedule-rated origin).
    None,
    /// Per-line basis `charge:<chg_id>:line:<line_ref>`.
    Line {
        /// Booked charge identifier (`chg_...`).
        charge_id: PrefixedUlid,
        /// Exact line reference inside the booked quote snapshot.
        line_ref: &'a str,
    },
    /// Unresolved charge-level/aggregate basis (e.g. `charge:<chg_id>` or `charge:<chg_id>:total`).
    Aggregate(PrefixedUlid),
    /// Starts with `charge:` but does not match a valid charge or line identity.
    Malformed,
}

/// Format a canonical per-line basis reference `charge:<chg_id>:line:<line_ref>`.
pub fn format_charge_line_basis(
    charge_id: &PrefixedUlid,
    line_ref: &str,
) -> Result<String, ProblemCode> {
    if charge_id.prefix() != "chg" || !valid_reference(line_ref) || line_ref.contains(":line:") {
        return Err(ProblemCode::ValidationInvalid);
    }
    let basis = format!("{CHARGE_BASIS_PREFIX}{charge_id}:line:{line_ref}");
    if !valid_reference(&basis) {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(basis)
}

/// Classify a `basis_ref` as non-charge, per-line charge basis, aggregate charge basis, or malformed.
pub fn parse_charge_basis(basis_ref: &str) -> ChargeBasis<'_> {
    let Some(rest) = basis_ref.strip_prefix(CHARGE_BASIS_PREFIX) else {
        return ChargeBasis::None;
    };
    let Some((raw_id, tail)) = rest.split_once(':') else {
        return PrefixedUlid::parse_with_prefix("chg", rest)
            .map_or(ChargeBasis::Malformed, ChargeBasis::Aggregate);
    };
    let Ok(charge_id) = PrefixedUlid::parse_with_prefix("chg", raw_id) else {
        return ChargeBasis::Malformed;
    };
    if let Some(line_ref) = tail.strip_prefix("line:") {
        if valid_reference(basis_ref) && valid_reference(line_ref) && !line_ref.contains(":line:") {
            ChargeBasis::Line {
                charge_id,
                line_ref,
            }
        } else {
            ChargeBasis::Malformed
        }
    } else if valid_reference(tail) {
        ChargeBasis::Aggregate(charge_id)
    } else {
        ChargeBasis::Malformed
    }
}

/// Immutable economic attributes read from a persisted obligation row for replay verification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExistingObligationTerms<'a> {
    /// Billing account owning the persisted obligation.
    pub billing_account_ref: &'a str,
    /// Business obligation reference.
    pub obligation_ref: &'a str,
    /// Economic basis reference.
    pub basis_ref: &'a str,
    /// Debtor reference.
    pub customer_ref: &'a str,
    /// Charged component reference.
    pub component_ref: &'a str,
    /// SHA-256 digest of agreed commercial terms.
    pub terms_digest: &'a str,
    /// Optional price version reference.
    pub price_version_ref: Option<&'a str>,
    /// Optional tax snapshot reference.
    pub tax_snapshot_ref: Option<&'a str>,
    /// Original recorded amount in minor units (before adjustments/credits).
    pub amount_minor: i64,
    /// ISO 4217 currency code.
    pub currency: &'a str,
}

impl RecordObligation {
    /// Verify that an incoming obligation command matches every immutable economic field
    /// of an already-persisted obligation (account, ref, basis, debtor, component, terms, price, tax, money).
    pub fn matches_existing(&self, existing: &ExistingObligationTerms<'_>) -> bool {
        self.billing_account_ref == existing.billing_account_ref
            && self.obligation_ref == existing.obligation_ref
            && self.basis_ref == existing.basis_ref
            && self.customer_ref == existing.customer_ref
            && self.component_ref == existing.component_ref
            && self.terms_digest == existing.terms_digest
            && self.price_version_ref.as_deref() == existing.price_version_ref
            && self.tax_snapshot_ref.as_deref() == existing.tax_snapshot_ref
            && self.money.minor == existing.amount_minor
            && self.money.currency.as_str() == existing.currency
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use billium_core::{CurrencyCode, Money};

    fn sample_charge_id() -> Result<PrefixedUlid, Box<dyn std::error::Error>> {
        Ok(PrefixedUlid::from_parts("chg", 1_700_000_000_000, 0, 42)?)
    }

    #[test]
    fn parses_charge_line_aggregate_and_malformed_bases() -> Result<(), Box<dyn std::error::Error>>
    {
        let chg = sample_charge_id()?;
        let line_basis = format_charge_line_basis(&chg, "site-a-point-2")?;
        assert_eq!(line_basis, format!("charge:{chg}:line:site-a-point-2"));
        assert_eq!(
            parse_charge_basis(&line_basis),
            ChargeBasis::Line {
                charge_id: chg.clone(),
                line_ref: "site-a-point-2"
            }
        );
        assert_eq!(parse_charge_basis("basis-o1"), ChargeBasis::None);
        assert_eq!(parse_charge_basis("rating:run_01"), ChargeBasis::None);
        assert_eq!(
            parse_charge_basis(&format!("charge:{chg}")),
            ChargeBasis::Aggregate(chg.clone())
        );
        assert_eq!(
            parse_charge_basis(&format!("charge:{chg}:total")),
            ChargeBasis::Aggregate(chg.clone())
        );
        for bad in [
            "charge:".to_owned(),
            "charge:inv_01J00000000000000000000000".to_owned(),
            format!("charge:{chg}:"),
            format!("charge:{chg}:line:"),
            format!("charge:{chg}:line:a:line:b"),
        ] {
            assert_eq!(parse_charge_basis(&bad), ChargeBasis::Malformed, "{bad}");
        }
        let inv = PrefixedUlid::from_parts("inv", 1_700_000_000_000, 0, 1)?;
        assert_eq!(
            format_charge_line_basis(&inv, "a"),
            Err(ProblemCode::ValidationInvalid)
        );
        assert_eq!(
            format_charge_line_basis(&chg, ""),
            Err(ProblemCode::ValidationInvalid)
        );
        assert_eq!(
            format_charge_line_basis(&chg, "a:line:b"),
            Err(ProblemCode::ValidationInvalid)
        );
        assert_eq!(
            format_charge_line_basis(&chg, &"x".repeat(180)),
            Err(ProblemCode::ValidationInvalid)
        );
        Ok(())
    }

    #[test]
    fn matches_existing_rejects_every_field_drift() -> Result<(), Box<dyn std::error::Error>> {
        let chg = sample_charge_id()?;
        let basis = format_charge_line_basis(&chg, "site-b-point-5")?;
        let digest = format!("sha256:{}", "a".repeat(64));
        let rub = CurrencyCode::parse("RUB")?;
        let cmd = RecordObligation {
            billing_account_ref: "acct-p".into(),
            obligation_ref: "obl-b".into(),
            basis_ref: basis.clone(),
            customer_ref: "cust-p".into(),
            component_ref: "site-b-point-5".into(),
            money: Money::new(19_500, rub),
            terms_digest: digest.clone(),
            price_version_ref: Some("price-v1".into()),
            tax_snapshot_ref: Some("tax-v1".into()),
            due_policy: None,
        };
        let exact = ExistingObligationTerms {
            billing_account_ref: "acct-p",
            obligation_ref: "obl-b",
            basis_ref: &basis,
            customer_ref: "cust-p",
            component_ref: "site-b-point-5",
            terms_digest: &digest,
            price_version_ref: Some("price-v1"),
            tax_snapshot_ref: Some("tax-v1"),
            amount_minor: 19_500,
            currency: "RUB",
        };
        assert!(cmd.matches_existing(&exact));
        let other_digest = format!("sha256:{}", "b".repeat(64));
        let drifts = [
            ExistingObligationTerms {
                billing_account_ref: "acct-other",
                ..exact
            },
            ExistingObligationTerms {
                obligation_ref: "obl-other",
                ..exact
            },
            ExistingObligationTerms {
                basis_ref: "charge:other",
                ..exact
            },
            ExistingObligationTerms {
                customer_ref: "cust-other",
                ..exact
            },
            ExistingObligationTerms {
                component_ref: "site-b-point-3",
                ..exact
            },
            ExistingObligationTerms {
                terms_digest: &other_digest,
                ..exact
            },
            ExistingObligationTerms {
                price_version_ref: Some("price-v2"),
                ..exact
            },
            ExistingObligationTerms {
                tax_snapshot_ref: None,
                ..exact
            },
            ExistingObligationTerms {
                amount_minor: 19_499,
                ..exact
            },
            ExistingObligationTerms {
                currency: "USD",
                ..exact
            },
        ];
        for (i, drift) in drifts.iter().enumerate() {
            assert!(!cmd.matches_existing(drift), "drift case {i}");
        }
        Ok(())
    }
}
