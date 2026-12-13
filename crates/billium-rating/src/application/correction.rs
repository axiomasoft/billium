use billium_core::{PrefixedUlid, ProblemCode};

use crate::{FrozenUsage, RatedMoney, RatingEngine, RatingRun, TaxSnapshot};

/// Replace the source of a single metered line and calculate its delta against
/// the last effective booking using frozen prices and tax evidence.
pub fn rerate_usage(
    previous: &RatingRun,
    run_ref: PrefixedUlid,
    usage: FrozenUsage,
) -> Result<(RatingRun, RatedMoney), ProblemCode> {
    rerate_usage_with_tax(previous, run_ref, usage, None)
}

/// Recalculate usage and optionally replace the frozen resolver evidence.
pub fn rerate_usage_with_tax(
    previous: &RatingRun,
    run_ref: PrefixedUlid,
    usage: FrozenUsage,
    tax: Option<TaxSnapshot>,
) -> Result<(RatingRun, RatedMoney), ProblemCode> {
    let mut basis = previous.basis.clone();
    let [component] = basis.components.as_mut_slice() else {
        return Err(ProblemCode::ValidationInvalid);
    };
    let original = component
        .usage
        .as_ref()
        .ok_or(ProblemCode::ValidationInvalid)?;
    if usage.revision < original.revision
        || (usage.revision == original.revision
            && (usage != *original || tax.as_ref().is_none_or(|tax| tax == &component.input.tax)))
        || usage.metric_ref != original.metric_ref
        || usage.metric_version != original.metric_version
        || usage.source.group != original.source.group
    {
        return Err(ProblemCode::UsageConflict);
    }
    basis.occurrence.source_digest = usage.source.snapshot_digest.clone();
    component.input.usage = Some(usage.source.clone());
    component.usage = Some(usage);
    if let Some(tax) = tax {
        if tax.snapshot_ref == component.input.tax.snapshot_ref && tax != component.input.tax {
            return Err(ProblemCode::UsageConflict);
        }
        component.input.tax = tax;
    }
    let corrected = RatingEngine::run(run_ref, basis)?;
    let delta = difference(corrected.result.totals, previous.result.totals)?;
    Ok((corrected, delta))
}

fn difference(current: RatedMoney, prior: RatedMoney) -> Result<RatedMoney, ProblemCode> {
    let invalid = |_| ProblemCode::ValidationInvalid;
    let delta = RatedMoney {
        net: current.net.checked_sub(prior.net).map_err(invalid)?,
        tax: current.tax.checked_sub(prior.tax).map_err(invalid)?,
        gross: current.gross.checked_sub(prior.gross).map_err(invalid)?,
    };
    if current.gross.minor < 0
        || [delta.net.minor, delta.tax.minor]
            .into_iter()
            .any(|minor| minor != 0 && minor.signum() != delta.gross.minor.signum())
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(delta)
}
