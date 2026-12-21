use billium_core::{PrefixedUlid, ProblemCode};
use billium_store_pg::{PgStore, TenantScope};
use billium_usage::{
    AdmissionEvidence, AttributionSnapshot, FactDocument, Interval, LegacyInputs, MetricModel,
    SourceFact, SubmitUsage, UsageAttribution, UsageValue,
};
use std::{
    error::Error,
    sync::atomic::{AtomicUsize, Ordering},
};

pub(super) const ENRICHED: &[u8] = include_bytes!("../fixtures/usage.fact.v2.json");
pub(super) const NOW: &str = "2026-10-17T10:00:05Z";

pub(super) async fn install_modules(
    store: &PgStore,
    scope: &TenantScope,
) -> Result<(), Box<dyn Error>> {
    let mut setup = store.begin_write(scope).await?;
    sqlx::query(
        "INSERT INTO billium_module_state (id,tenant_id,installation_ref,module_id,state,config_revision,schema_version,generation)
         VALUES ('mod_01J00000000000000000000000',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'platform','accepting',1,1,1),
                ('mod_01J00000000000000000000001',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'usage','accepting',1,1,1),
                ('mod_01J00000000000000000000002',current_setting('billium.tenant_id'),current_setting('billium.installation_ref'),'rating','accepting',1,2,1)",
    )
    .execute(setup.conn()).await?;
    setup.commit().await?;
    Ok(())
}

pub(super) fn submission(number: u64, original: &[u8]) -> Result<SubmitUsage, Box<dyn Error>> {
    Ok(SubmitUsage {
        id: PrefixedUlid::from_parts("cmd", 0, 0, number)?,
        received_at: NOW.parse()?,
        original: original.to_vec(),
    })
}

pub(super) struct HostEvidence {
    pub(super) lookups: AtomicUsize,
}

impl UsageAttribution<TenantScope> for &HostEvidence {
    async fn resolve(
        &self,
        scope: &TenantScope,
        input: SourceFact<'_>,
    ) -> Result<AdmissionEvidence, ProblemCode> {
        self.lookups.fetch_add(1, Ordering::Relaxed);
        let FactDocument::V2(fact) =
            serde_json::from_slice(ENRICHED).map_err(|_| ProblemCode::PolicyUnknown)?
        else {
            return Err(ProblemCode::PolicyUnknown);
        };
        let (metric_version, legacy) = match input {
            SourceFact::V1(_) => (
                "v1".into(),
                Some(LegacyInputs {
                    source_digest: fact.metric_digest.clone(),
                    value: UsageValue::Decimal {
                        quantity: "1200".into(),
                    },
                    grouping: fact.grouping.clone(),
                    correction_ref: None,
                }),
            ),
            SourceFact::V2(_) => (fact.key.metric_version, None),
        };
        let period = fact.interval;
        Ok(AdmissionEvidence {
            metric_ref: fact.key.metric_ref,
            metric_version,
            unit: fact.key.unit,
            sources: vec![fact.key.source],
            metric_digest: fact.metric_digest,
            model: MetricModel::AdditiveSum,
            dimensions: vec!["region".into()],
            stream: fact.billable_stream,
            snapshot: AttributionSnapshot {
                seller_ref: scope.parts().2.into(),
                attribution: fact.attribution,
                mapping_ref: "mapping-1".into(),
                validity: Interval {
                    start: period.start,
                    end: period.end,
                },
                period_ref: "period-1".into(),
                period,
            },
            max_revision: None,
            legacy,
        })
    }
}
