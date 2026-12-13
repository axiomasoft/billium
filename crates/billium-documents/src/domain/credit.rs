use billium_core::{Money, ProblemCode, RationalRate, RoundingMode, apply_rational_rate};
use serde::{Deserialize, Serialize};

use crate::DocumentLine;

/// Source of tax amounts on a credit document; tax policy remains host-owned.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentCreditTaxTreatment {
    /// Conserve the original frozen tax across cumulative partial credits.
    #[default]
    OriginalRate,
    /// Use the separately approved finalization from the host's current tax policy.
    ApprovedCurrentRate,
}

impl DocumentCreditTaxTreatment {
    /// Omit the compatibility policy from legacy command bytes.
    pub fn is_original_rate(&self) -> bool {
        *self == Self::OriginalRate
    }
}

impl DocumentLine {
    /// Allocate a partial credit, capping it by the remaining frozen net and tax.
    pub fn cumulative_credit_tax(
        &self,
        prior_gross: Money,
        prior_tax: Money,
        credit_gross: Money,
        rounding: RoundingMode,
    ) -> Result<Money, ProblemCode> {
        let gross = self
            .net
            .checked_add(self.tax)
            .map_err(|_| ProblemCode::MoneyCurrencyMismatch)?;
        if [prior_gross, prior_tax, credit_gross]
            .iter()
            .any(|money| money.currency != gross.currency)
        {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        let cumulative = prior_gross
            .checked_add(credit_gross)
            .map_err(|_| ProblemCode::ValidationInvalid)?;
        if gross.minor <= 0
            || credit_gross.minor <= 0
            || prior_gross.minor < 0
            || prior_tax.minor < 0
            || prior_tax.minor > self.tax.minor
            || cumulative.minor > gross.minor
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        let prior_net = prior_gross
            .minor
            .checked_sub(prior_tax.minor)
            .ok_or(ProblemCode::ValidationInvalid)?;
        if prior_net < 0 || prior_net > self.net.minor {
            return Err(ProblemCode::ValidationInvalid);
        }
        let remaining_tax = self.tax.minor - prior_tax.minor;
        let remaining_net = self.net.minor - prior_net;
        let mut tax = if cumulative == gross {
            remaining_tax
        } else {
            apply_rational_rate(
                credit_gross.minor,
                RationalRate::new(self.tax.minor, gross.minor)
                    .map_err(|_| ProblemCode::ValidationInvalid)?,
                rounding,
            )
            .map_err(|_| ProblemCode::ValidationInvalid)?
            .min(remaining_tax)
        };
        if credit_gross.minor - tax > remaining_net {
            tax = credit_gross.minor - remaining_net;
        }
        if tax < 0 || tax > credit_gross.minor {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(Money::new(tax, gross.currency))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cumulative_rounding_conserves_last_minor() -> Result<(), Box<dyn std::error::Error>> {
        let currency = "RUB".parse()?;
        for (rounding, expected) in [
            (RoundingMode::HalfUp, [1, 1, 0, 0]),
            (RoundingMode::HalfEven, [0, 0, 1, 1]),
        ] {
            let line = DocumentLine {
                rounding_mode: Some(rounding),
                obligation_ref: "original".into(),
                net: Money::new(2, currency),
                tax: Money::new(2, currency),
            };
            let mut gross = Money::new(0, currency);
            let mut tax = Money::new(0, currency);
            for minor in expected {
                let part =
                    line.cumulative_credit_tax(gross, tax, Money::new(1, currency), rounding)?;
                assert_eq!(part.minor, minor);
                gross = gross.checked_add(Money::new(1, currency))?;
                tax = tax.checked_add(part)?;
            }
            assert_eq!(tax, line.tax);
            assert_eq!(
                line.cumulative_credit_tax(gross, tax, Money::new(1, currency), rounding),
                Err(ProblemCode::ValidationInvalid)
            );
        }
        Ok(())
    }
}
