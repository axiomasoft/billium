use billium_core::{PrefixedUlid, ProblemCode, ProblemDetails};
use serde::Deserialize;

use crate::{
    DocumentCommand, DocumentRenderer, DocumentScope, RenderDocumentInput, RenderedArtifact,
    RequestRender, TaxSnapshotPort,
};

/// Execute a durable render request and attach its result under a second receipt.
pub struct RenderDocument {
    /// Render request and its candidate receipt.
    pub request: DocumentCommand<RequestRender>,
    /// Candidate receipt for attaching the artifact.
    pub completion_id: PrefixedUlid,
}

/// Record a delivery attempt for a ready render using the installed channel.
/// The command bus idempotency key is the attempt key.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordDocumentDeliveryAttempt {
    /// Ready render selected by the host.
    pub render_request_ref: PrefixedUlid,
}

/// Run host ports only after persistence has loaded and committed the approved basis.
pub async fn produce_artifact(
    scope: DocumentScope<'_>,
    input: &RenderDocumentInput,
    renderer: &dyn DocumentRenderer,
    tax: &dyn TaxSnapshotPort,
) -> Result<RenderedArtifact, ProblemDetails> {
    crate::validate_render_assets(&input.request.asset_refs)?;
    if !renderer.supports(&input.request.renderer) {
        return Err(ProblemCode::CapabilityUnsupported.into());
    }
    let snapshot = tax.resolve(scope, input).await.map_err(|p| p.code())?;
    if snapshot != input.finalization.tax_snapshot {
        return Err(ProblemCode::InvoiceFrozen.into());
    }
    let artifact = renderer.render(scope, input).await.map_err(|p| p.code())?;
    crate::validate_render_assets(&artifact.asset_refs)?;
    Ok(artifact)
}
