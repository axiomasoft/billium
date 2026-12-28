use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

use axum::{Extension, Router, routing::post};
use billium_core::ProblemCode;
use billium_platform::JsonObject;
use billium_ports::PortFuture;
use billium_store_pg::ObservationContext;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{HttpProfile, LedgerHost, Outcome, seller};

/// Self-contained OpenAPI 3.1 export of the single-seller route and schema catalog.
pub const SELLER_OPENAPI: &str = include_str!("../../../../contracts/openapi/seller-http.json");

#[derive(Deserialize)]
struct Catalog {
    paths: BTreeMap<String, BTreeMap<String, Route>>,
    components: Value,
    #[serde(rename = "x-billium-installed-routes")]
    installed: Vec<Installed>,
}

#[derive(Deserialize)]
struct Installed {
    path: String,
    method: String,
}

#[derive(Deserialize)]
pub(super) struct Route {
    #[serde(rename = "x-billium-route-name")]
    pub name: String,
    #[serde(rename = "x-billium-profiles")]
    profiles: Vec<HttpProfile>,
    #[serde(rename = "x-billium-request-schema")]
    pub schema: Option<String>,
    #[serde(rename = "x-billium-idempotency-header")]
    pub idempotency_header: bool,
    #[serde(rename = "x-billium-result-schema")]
    result: Option<String>,
    #[serde(rename = "x-billium-outcome-schema")]
    outcome: Option<String>,
    #[serde(rename = "x-billium-statuses")]
    statuses: Vec<u16>,
    #[serde(rename = "requestBody")]
    request: Option<RequestBody>,
}

#[derive(Deserialize)]
struct RequestBody {
    content: BTreeMap<String, Schema>,
}

#[derive(Deserialize)]
struct Schema {
    schema: Value,
}

#[expect(
    clippy::expect_used,
    reason = "The embedded route catalog is validated by seller_route_matrix"
)]
fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(SELLER_OPENAPI).expect("packaged seller OpenAPI"))
}

fn routes() -> impl Iterator<Item = (&'static str, &'static Route)> {
    let catalog = catalog();
    catalog.installed.iter().map(|row| {
        let path = row.path.as_str();
        (
            path,
            &catalog.paths[path][if row.method == "GET" { "get" } else { "post" }],
        )
    })
}

fn builtin(name: &str) -> bool {
    matches!(
        name,
        "billium.server.live"
            | "billium.server.ready"
            | "billium.server.capabilities.v2"
            | "billium.server.ledger.observations"
            | "billium.server.ledger.query"
            | "billium.server.receipts.find"
    )
}

pub(super) fn builtin_paths(profile: HttpProfile) -> impl Iterator<Item = (&'static str, bool)> {
    routes()
        .filter(move |(_, route)| available(profile, route, |_| false))
        .map(|(path, route)| (path, route.schema.is_none()))
}

/// The verified, schema-checked input to a bound seller operation.
pub struct SellerRequest {
    /// Original JSON object, including the scope selectors.
    pub body: JsonObject,
    /// Envelope command key or computed usage identity, when applicable.
    pub command_key: Option<String>,
}

/// Response from the host's command or query adapter.
pub enum SellerResponse {
    /// A completed command or query.
    Ok(JsonObject),
    /// A newly admitted payment command.
    Accepted(JsonObject),
    /// An acknowledged feed bootstrap.
    NoContent,
}

type Dispatch = dyn for<'a> Fn(&'a ObservationContext, SellerRequest) -> PortFuture<'a, SellerResponse>
    + Send
    + Sync;
struct Binding {
    validate: jsonschema::Validator,
    dispatch: Box<Dispatch>,
}

/// Verified transport bindings for the operations wired by a host.
/// Each binding invokes its existing command bus or query port under the supplied scope.
#[derive(Default)]
pub struct SellerBindings(BTreeMap<&'static str, Arc<Binding>>);

impl SellerBindings {
    /// Bind one optional seller operation by its OpenAPI route name.
    pub fn bind(
        &mut self,
        name: &str,
        dispatch: impl for<'a> Fn(
            &'a ObservationContext,
            SellerRequest,
        ) -> PortFuture<'a, SellerResponse>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), ProblemCode> {
        let (_, route) = routes()
            .find(|(_, route)| route.name == name && !builtin(name))
            .ok_or(ProblemCode::CapabilityUnsupported)?;
        if self.0.contains_key(name) {
            return Err(ProblemCode::ValidationInvalid);
        }
        let schema = &route
            .request
            .as_ref()
            .ok_or(ProblemCode::SchemaUnsupported)?
            .content["application/json"]
            .schema;
        // The bundled schemas use refs relative to the document root.
        let mut schema = schema.clone();
        schema["components"] = catalog().components.clone();
        let validate =
            jsonschema::draft202012::new(&schema).map_err(|_| ProblemCode::SchemaUnsupported)?;
        self.0.insert(
            &route.name,
            Arc::new(Binding {
                validate,
                dispatch: Box::new(dispatch),
            }),
        );
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Endpoint {
    pub route: &'static Route,
    binding: Arc<Binding>,
}

impl Endpoint {
    pub(super) async fn dispatch(
        &self,
        context: &ObservationContext,
        body: Value,
        command_key: Option<String>,
    ) -> Outcome {
        if !self.binding.validate.is_valid(&body) {
            return Err(ProblemCode::ValidationInvalid.into());
        }
        let request = SellerRequest {
            body: JsonObject::encode(&body)?,
            command_key,
        };
        let response = (self.binding.dispatch)(context, request).await?;
        let (status, body) = match response {
            SellerResponse::Ok(body) => (200, json!(body)),
            SellerResponse::Accepted(body) => (202, json!(body)),
            SellerResponse::NoContent => (204, Value::Null),
        };
        if !self.route.statuses.contains(&status)
            || self
                .route
                .result
                .as_ref()
                .is_some_and(|schema| body["schema"] != *schema)
        {
            return Err(ProblemCode::LookupUnavailable.into());
        }
        Ok((status, body))
    }
}

#[derive(Default)]
pub(super) struct Published {
    enabled: Vec<&'static Route>,
}

impl Published {
    pub(super) fn has(&self, name: &str) -> bool {
        self.enabled.iter().any(|route| route.name == name)
    }

    pub(super) fn add_capabilities(&self, body: &mut Value) {
        for route in &self.enabled {
            // Existing ledger-only responses retain their published order and wire fields.
            if builtin(&route.name) {
                continue;
            }
            for (field, schema) in [
                ("acceptedCommandSchemas", &route.schema),
                ("producedResponseSchemas", &route.result),
                ("producedResponseSchemas", &route.outcome),
            ] {
                if let Some(schema) = schema
                    && let Some(entries) = body[field].as_array_mut()
                    && !entries.iter().any(|entry| entry == schema)
                {
                    entries.push(json!(schema));
                }
            }
        }
        if !self.has("billium.server.ledger.observations") {
            for (field, excluded) in [
                ("acceptedCommandSchemas", &["payment.observation.v1"][..]),
                (
                    "producedResponseSchemas",
                    &["ledger.observation_custody.v1"][..],
                ),
            ] {
                if let Some(entries) = body[field].as_array_mut() {
                    entries.retain(|entry| !excluded.iter().any(|schema| entry == *schema));
                }
            }
            if !self.has("billium.server.ledger.reallocate")
                && let Some(entries) = body["producedResponseSchemas"].as_array_mut()
            {
                entries.retain(|entry| entry != "ledger.allocation_receipt.v1");
            }
        }
        let sale = self.has("billium.server.execution.execute");
        body["features"]["charge"] = json!(sale);
        body["features"]["execution"] = json!(sale);
        body["effects"]["sale"] = json!(sale);
        for (group, field, suffix) in [
            ("features", "refund", "refund"),
            ("features", "find", "find"),
            ("effects", "authorize", "authorize"),
            ("effects", "capture", "capture"),
            ("effects", "voidAuthorization", "void-authorization"),
            ("effects", "cancel", "cancel"),
        ] {
            body[group][field] = json!(self.has(&format!("billium.server.execution.{suffix}")));
        }
        if self.has("billium.server.usage.accept.v2") {
            body["usageIngressSchemas"] = json!(["usage.fact.v2"]);
        }
    }
}

fn available(profile: HttpProfile, route: &Route, bound: impl Fn(&str) -> bool) -> bool {
    if !route.profiles.contains(&profile) {
        return false;
    }
    let name = route.name.as_str();
    if matches!(
        name,
        "billium.server.execution.refund"
            | "billium.server.execution.capture"
            | "billium.server.execution.void-authorization"
    ) && !bound("billium.server.execution.execute")
    {
        return false;
    }
    builtin(name) || bound(name)
}

/// Mount tenant-bound execution and rendering backed by installed host drivers.
pub fn router_with_host_spi(
    host: LedgerHost,
    profile: HttpProfile,
    bindings: SellerBindings,
    operations: super::HostOperations,
    spi: super::HostSpi,
) -> Result<Router, ProblemCode> {
    let bound = |name: &str| bindings.0.contains_key(name);
    if profile == HttpProfile::RemoteBillium
        && !bound("billium.server.execution.execute")
        && spi.execution.is_none()
    {
        return Err(ProblemCode::ModuleUnavailable);
    }
    Ok(assemble(host, profile, bindings, operations, spi))
}

/// Mount the remote HTTP surface during recovery or before outgoing execution is enabled.
pub fn router_with_remote_operations(
    host: LedgerHost,
    operations: super::HostOperations,
) -> Result<Router, ProblemCode> {
    let bindings = super::ledger_bindings(host.store.clone())?;
    Ok(assemble(
        host,
        HttpProfile::RemoteBillium,
        bindings,
        operations,
        super::HostSpi::default(),
    ))
}

fn assemble(
    host: LedgerHost,
    profile: HttpProfile,
    bindings: SellerBindings,
    operations: super::HostOperations,
    spi: super::HostSpi,
) -> Router {
    let bound = |name: &str| bindings.0.contains_key(name);
    let mut published = Published::default();
    let mut router = super::ledger_routes(profile);
    for (path, route) in routes().filter(|(_, route)| available(profile, route, bound)) {
        published.enabled.push(route);
        if let Some(binding) = bindings.0.get(route.name.as_str()) {
            router = router.route(
                path,
                post(seller).layer(Extension(Endpoint {
                    route,
                    binding: binding.clone(),
                })),
            );
        }
    }
    spi.mount(operations.mount(router))
        .layer(Extension(Arc::new(published)))
        .with_state(Arc::new(host))
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod surface_tests;
