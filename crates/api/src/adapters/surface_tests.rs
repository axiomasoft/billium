use super::*;
use std::collections::BTreeSet;

fn matrix_dispatch(_: &ObservationContext, _: SellerRequest) -> PortFuture<'_, SellerResponse> {
    unreachable!("matrix only binds routes")
}

#[test]
fn seller_route_matrix() {
    let donor: Value = serde_json::from_str(include_str!(
        "../../../../contracts/reference/billium/specs/server/openapi.v1.json"
    ))
    .unwrap();
    let installed: Vec<_> = donor["x-billium-installed-routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["path"].as_str().unwrap(), row["name"].as_str().unwrap()))
        .filter(|(_, name)| {
            !matches!(
                *name,
                "billium.server.capabilities" | "billium.server.usage.accept"
            )
        })
        .collect();
    assert_eq!(
        routes()
            .map(|(path, route)| (path, route.name.as_str()))
            .collect::<Vec<_>>(),
        installed
    );
    let mut bindings = SellerBindings::default();
    for (_, route) in routes().filter(|(_, route)| !builtin(&route.name)) {
        bindings.bind(&route.name, matrix_dispatch).unwrap();
    }
    let expected = donor["paths"].as_object().unwrap();
    assert_eq!(routes().count(), 22);
    assert_eq!(catalog().paths.len(), installed.len());
    for (path, route) in routes() {
        let donor = &expected[path][if route.schema.is_none() {
            "get"
        } else {
            "post"
        }];
        assert_eq!(json!(route.schema), donor["x-billium-request-schema"]);
        assert_eq!(json!(route.result), donor["x-billium-result-schema"]);
        assert_eq!(json!(route.statuses), donor["x-billium-statuses"]);
        assert_eq!(
            json!(route.idempotency_header),
            donor["x-billium-idempotency-header"]
        );
    }
    // All optional operations are bound. The profile still restricts availability.
    let observations = BTreeSet::from(["payment.observation.v1"]);
    let remote_only = BTreeSet::from([
        "payment.execute.v1",
        "payment.refund.v1",
        "payment.authorize.v1",
        "payment.capture.v1",
        "payment.void_authorization.v1",
        "payment.cancel.v1",
        "payment.find.v1",
        "collection.authorize.v1",
    ]);
    for profile in [
        HttpProfile::Embedded,
        HttpProfile::LedgerOnly,
        HttpProfile::StandaloneBillium,
        HttpProfile::RemoteBillium,
    ] {
        for (path, route) in routes() {
            let schema = route.schema.as_deref().unwrap_or_default();
            let expected = match profile {
                HttpProfile::StandaloneBillium => false,
                HttpProfile::RemoteBillium => !observations.contains(schema),
                _ => !remote_only.contains(schema),
            };
            assert_eq!(
                available(profile, route, |name| bindings.0.contains_key(name)),
                expected,
                "{profile:?} {path}"
            );
            assert_eq!(
                available(profile, route, |_| false),
                expected && builtin(&route.name)
            );
        }
    }
}

#[test]
fn usage_is_advertised_only_when_its_current_port_is_bound() {
    let mut bindings = SellerBindings::default();
    assert_eq!(
        bindings.bind("billium.server.usage.accept", matrix_dispatch),
        Err(ProblemCode::CapabilityUnsupported)
    );
    bindings
        .bind("billium.server.usage.accept.v2", matrix_dispatch)
        .unwrap();
    for bound in [false, true] {
        let enabled = routes()
            .map(|(_, route)| route)
            .filter(|route| {
                available(HttpProfile::LedgerOnly, route, |name| {
                    bound && bindings.0.contains_key(name)
                })
            })
            .collect();
        let mut body = json!({
            "acceptedCommandSchemas":[], "producedResponseSchemas":[], "usageIngressSchemas":[]
        });
        Published { enabled }.add_capabilities(&mut body);
        let facts = if bound {
            json!(["usage.fact.v2"])
        } else {
            json!([])
        };
        assert_eq!(body["acceptedCommandSchemas"], facts);
        assert_eq!(body["usageIngressSchemas"], facts);
        assert_eq!(
            body["producedResponseSchemas"],
            if bound {
                json!(["usage.receipt.v2"])
            } else {
                json!([])
            }
        );
    }
}
