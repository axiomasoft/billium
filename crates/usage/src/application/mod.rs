use billium_core::ProblemCode;
use billium_platform::valid_reference;

use crate::{
    AdmissionEvidence, AttributionSnapshot, FactV2, MetricModel, UsageValue,
    domain::scaled_quantity,
};

/// Validate the complete source fact against the host snapshot and predecessor.
pub fn validate_fact(
    fact: &FactV2,
    evidence: &AdmissionEvidence,
    previous: Option<(&FactV2, &AttributionSnapshot)>,
) -> Result<(), ProblemCode> {
    validate(fact, evidence)?;
    match (previous, &fact.correction) {
        (None, None) if fact.key.revision == 1 => {}
        (Some((prior, snapshot)), Some(correction))
            if fact.key.revision == prior.key.revision + 1
                && correction.supersedes_revision == prior.key.revision
                && correction.original_fact_digest == prior.digest
                && valid_reference(&correction.correction_ref)
                && fact.key.metric_ref == prior.key.metric_ref
                && fact.key.metric_version == prior.key.metric_version
                && fact.event_at == prior.event_at
                && fact.interval == prior.interval
                && fact.grouping == prior.grouping
                && &evidence.snapshot == snapshot => {}
        (None, _) => return Err(ProblemCode::ValidationInvalid),
        _ => return Err(ProblemCode::UsageConflict),
    }
    Ok(())
}

fn validate(fact: &FactV2, evidence: &AdmissionEvidence) -> Result<(), ProblemCode> {
    let key = &fact.key;
    let snapshot = &evidence.snapshot;
    let attribution = &fact.attribution;
    let stream = &fact.billable_stream;
    let mut dimensions: Vec<_> = fact.grouping.iter().map(|d| d.name.as_str()).collect();
    dimensions.sort_unstable();
    let mut expected = evidence.dimensions.clone();
    expected.sort_unstable();
    let refs = [
        key.seller_ref.as_str(),
        &key.source,
        &key.fact_id,
        &key.metric_ref,
        &key.metric_version,
        &attribution.customer_ref,
        &attribution.billing_account_ref,
        &attribution.subject_ref,
        &attribution.component_ref,
        &attribution.agreement_ref,
        &snapshot.mapping_ref,
        &snapshot.period_ref,
        &stream.commercial_basis_ref,
        &stream.normalization_ref,
        &fact.provenance.collector,
        &fact.provenance.version,
        &fact.provenance.source_ref,
    ];
    if !refs.into_iter().all(valid_reference)
        || (
            key.metric_ref.as_str(),
            key.metric_version.as_str(),
            key.unit.as_str(),
        ) != (
            evidence.metric_ref.as_str(),
            evidence.metric_version.as_str(),
            evidence.unit.as_str(),
        )
        || !evidence.sources.contains(&key.source)
        || evidence.max_revision.is_some_and(|max| key.revision > max)
        || fact.metric_digest != evidence.metric_digest
        || !valid_digest(&fact.metric_digest)
        || attribution.attribution_version != "host_snapshot/1"
        || attribution.agreement_revision < 0
        || !valid_digest(&fact.digest)
        || !valid_digest(&fact.provenance.source_digest)
        || stream != &evidence.stream
        || !matches!(
            stream.mode.as_str(),
            "gross_usage" | "normalized_net_billable"
        )
        || stream.policy != "exclusive_commercial_basis/1"
        || dimensions != expected
        || dimensions.windows(2).any(|pair| pair[0] == pair[1])
        || fact
            .grouping
            .iter()
            .any(|d| !valid_reference(&d.name) || !valid_reference(&d.value))
        || !matches!(
            key.unit.as_str(),
            "call" | "seat" | "byte" | "member" | "second" | "event" | "token" | "credit"
        )
        || snapshot.seller_ref != key.seller_ref
        || snapshot.attribution != *attribution
        || snapshot.validity.start.inner() > fact.interval.start.inner()
        || snapshot.validity.end.inner() < fact.interval.end.inner()
        || snapshot.period.start.inner() > fact.interval.start.inner()
        || snapshot.period.end.inner() < fact.interval.end.inner()
        || attribution.effective_at.inner() > fact.event_at.inner()
        || fact.interval.start.inner() > fact.event_at.inner()
        || fact.event_at.inner() >= fact.interval.end.inner()
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    match (evidence.model, &fact.value) {
        (MetricModel::AdditiveSum | MetricModel::Gauge, UsageValue::Decimal { quantity }) => {
            let scaled = scaled_quantity(quantity)?;
            if key.unit == "token" && scaled % 1_000_000_000 != 0 {
                return Err(ProblemCode::ValidationInvalid);
            }
        }
        (MetricModel::AdditiveCount, UsageValue::Count { quantity }) if quantity == "1" => {}
        (MetricModel::ExactDistinct, UsageValue::Members { members })
            if !members.is_empty() && members.iter().all(|member| valid_reference(member)) => {}
        _ => return Err(ProblemCode::ValidationInvalid),
    }
    Ok(())
}

pub(crate) fn valid_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|digits| {
        digits.len() == 64
            && digits
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

mod aggregation;
mod reducers;

pub use aggregation::aggregate_content;
pub use reducers::MetricReducerRegistry;
