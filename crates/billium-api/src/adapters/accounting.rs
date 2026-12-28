use super::request_auth::{authenticate_with_kid, unique};
use super::{BODY_LIMIT, Input, authenticate, sign_outcome};
use axum::{
    Extension, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use billium_core::{DecimalId, ProblemCode, ProblemDetails, scan_json_strict};
use billium_finbridge::{AckFacts, FactPage, FactWatermark, ReadBalance, ReadFacts};
use billium_platform::valid_reference;
use billium_ports::{CommandBus, SemanticQuery, WireSigner};
use billium_store_pg::{AdmittedAckFacts, PgStore, TenantScope};
use billium_wire::{Ed25519Signer, Ed25519Verifier, WIRE_SIGNATURE_HEADER, sign_json};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

/// Host-provisioned exporter grant for a single seller and subscriber.
pub struct AccountingSubscriber {
    pub(super) store: PgStore,
    pub(super) scope: TenantScope,
    pub(super) subscriber: String,
    pub(super) verifier: Ed25519Verifier,
    pub(super) signer: Ed25519Signer,
    owner_keys: BTreeMap<String, String>,
}

impl AccountingSubscriber {
    /// Bind one stable subscription to its own ingress keys and scoped PG store.
    pub fn new(
        store: PgStore,
        scope: TenantScope,
        subscriber: String,
        verifier: Ed25519Verifier,
        signer: Ed25519Signer,
    ) -> Result<Self, ProblemCode> {
        if subscriber.is_empty() || subscriber.len() > 200 || subscriber.contains('\0') {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(Self {
            store,
            scope,
            subscriber,
            verifier,
            signer,
            owner_keys: BTreeMap::new(),
        })
    }

    /// Bind verified Ed25519 key identifiers (`kid`) to authenticated ACK owner references.
    /// Each `kid` maps to at most one owner; multiple `kid`s may share an owner for rotation.
    pub fn with_owner_keys(
        mut self,
        bindings: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, ProblemCode> {
        for (kid, owner) in bindings {
            if kid.is_empty()
                || !kid.bytes().all(|b| b.is_ascii_graphic() && b != b';')
                || !valid_reference(&owner)
            {
                return Err(ProblemCode::ValidationInvalid);
            }
            match self.owner_keys.get(&kid) {
                Some(existing) if existing != &owner => return Err(ProblemCode::ValidationInvalid),
                Some(_) => {}
                None => {
                    self.owner_keys.insert(kid, owner);
                }
            }
        }
        Ok(self)
    }

    pub(super) fn envelope(&self, schema: &str) -> Value {
        let (tenant, installation, seller, environment) = self.scope.parts();
        json!({"schema":schema,"tenantRef":tenant,"installationRef":installation,"sellerRef":seller,"environment":environment,"subscriberRef":self.subscriber})
    }

    /// The sole registered target for accounting wakeup POSTs (queries are forbidden).
    pub const WAKEUP_TARGET: &str = "/api/v1/seams/finbridge/wakeup";

    /// Bind one delivery attempt to the committed scoped head and the producer's key.
    pub async fn wakeup(
        &self,
        timestamp_secs: i64,
        nonce: [u8; 16],
    ) -> Result<(i64, Vec<u8>, HeaderMap), ProblemDetails> {
        let head = self.store.execute(&self.scope, FactWatermark).await?;
        let mut body = self.envelope("billium.accounting.wakeup.v1");
        body["cursorSeq"] = json!(head.to_string());
        let bytes = canonical_body(&body)?;
        let nonce = URL_SAFE_NO_PAD.encode(nonce);
        let mut frame = format!(
            "AXIOMA-WIRE-V1\nPOST\n{}\n{timestamp_secs}\n{nonce}\n",
            Self::WAKEUP_TARGET
        )
        .into_bytes();
        frame.extend_from_slice(&bytes);
        let (kid, signature) = self
            .signer
            .sign(&frame)
            .map_err(|_| ProblemCode::LookupUnavailable)?;
        if kid.is_empty() || !kid.bytes().all(|b| b.is_ascii_graphic() && b != b';') {
            return Err(ProblemCode::LookupUnavailable.into());
        }
        let signature = format!(
            "ed25519;kid={kid};ts={timestamp_secs};nonce={nonce};sig={}",
            URL_SAFE_NO_PAD.encode(signature)
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            WIRE_SIGNATURE_HEADER,
            HeaderValue::from_str(&signature).map_err(|_| ProblemCode::LookupUnavailable)?,
        );
        // The canonical hint identifies the source cursor within its installation and subscription.
        let key = billium_core::sha256_hex(&bytes);
        headers.insert(
            "Idempotency-Key",
            HeaderValue::from_str(&key).map_err(|_| ProblemCode::LookupUnavailable)?,
        );
        Ok((head, bytes, headers))
    }

    fn signed(&self, body: &Value) -> Result<(Vec<u8>, String), ProblemCode> {
        let bytes = canonical_body(body)?;
        let signature =
            sign_json(&self.signer, &bytes).map_err(|_| ProblemCode::LookupUnavailable)?;
        Ok((bytes, signature))
    }

    /// Handle a signed facts-page request without path-seller extraction (used by compatibility aliases).
    pub async fn handle_facts(&self, req: Request) -> Response {
        self.handle_read(None, View::Facts, req).await
    }

    /// Handle a signed subledger-balance request without path-seller extraction (used by compatibility aliases).
    pub async fn handle_balance(&self, req: Request) -> Response {
        self.handle_read(None, View::Balance, req).await
    }

    /// Handle a signed ACK (v1 or v2) request without path-seller extraction (used by compatibility aliases).
    pub async fn handle_ack(&self, req: Request) -> Response {
        let outcome = self.process_ack(None, req).await;
        let mut response = sign_outcome(&self.signer, outcome);
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        response
    }

    async fn handle_read(&self, seller: Option<&str>, view: View, req: Request) -> Response {
        let outcome = self.read_page(seller, view, req).await;
        let mut response = outcome.unwrap_or_else(|p| sign_outcome(&self.signer, Err(p)));
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        response
    }

    async fn read_page(
        &self,
        seller: Option<&str>,
        view: View,
        req: Request,
    ) -> Result<Response, ProblemDetails> {
        let uri = req.uri().clone();
        let mut context = self.envelope("billium.accounting.request.v1");
        context["method"] = json!("GET");
        context["target"] = json!(uri.path_and_query().map(|pq| pq.as_str()));
        authenticate(
            req,
            &self.verifier,
            &self.scope,
            &self.store,
            Input::Get(context.to_string()),
        )
        .await?;
        if let Some(seller) = seller {
            check_seller(self, seller)?;
        }
        if matches!(view, View::Balance) {
            let Query(query) = Query::<ReadBalance>::try_from_uri(&uri)
                .map_err(|_| ProblemCode::ValidationInvalid)?;
            let query = query.validate()?;
            let snapshot = self.store.execute(&self.scope, query).await?;
            return Ok(sign_outcome(&self.signer, Ok((200, json!(snapshot)))));
        }
        let Query(query) =
            Query::<ReadFacts>::try_from_uri(&uri).map_err(|_| ProblemCode::ValidationInvalid)?;
        let query = query.validate()?;
        let page = self.store.execute(&self.scope, query).await?;
        page.validate(query)?;
        let mut response = self.envelope("billium.accounting.page.v1");
        response["afterCursor"] = json!(query.after_cursor.to_string());
        response["throughCursor"] = json!(page.through.to_string());
        response["limit"] = json!(query.limit);
        response["count"] = json!(page.envelopes.len());
        if matches!(view, View::Archive) {
            return Ok(self.archive(response, page)?);
        }
        let facts: Result<Vec<Value>, _> = page
            .envelopes
            .iter()
            .map(|row| serde_json::from_slice(row))
            .collect();
        response["facts"] = json!(facts.map_err(|_| ProblemCode::LookupUnavailable)?);
        Ok(sign_outcome(&self.signer, Ok((200, response))))
    }

    async fn process_ack(
        &self,
        seller: Option<&str>,
        req: Request,
    ) -> Result<(u16, Value), ProblemDetails> {
        let idempotency_header = unique(req.headers(), "idempotency-key")?.map(str::to_owned);
        let (kid, doc) = authenticate_with_kid(
            req,
            &self.verifier,
            &self.scope,
            &self.store,
            Input::Post(BODY_LIMIT),
        )
        .await?;
        if let Some(seller) = seller {
            check_seller(self, seller)?;
        }
        let raw: Value = doc.decode().map_err(|_| ProblemCode::ValidationInvalid)?;
        let schema = raw
            .get("schema")
            .and_then(Value::as_str)
            .ok_or(ProblemCode::ValidationInvalid)?;
        match schema {
            "billium.accounting.ack.v1" => {
                let ack: AckV1 =
                    serde_json::from_value(raw).map_err(|_| ProblemCode::ValidationInvalid)?;
                check_ack_scope(
                    self,
                    &ack.tenant_ref,
                    &ack.installation_ref,
                    &ack.seller_ref,
                    &ack.environment,
                    &ack.subscriber_ref,
                )?;
                let through = self
                    .store
                    .dispatch(
                        &self.scope,
                        &ack.acked_cursor_seq.to_string(),
                        AckFacts {
                            subscriber: ack.subscriber_ref,
                            through: ack.acked_cursor_seq,
                        },
                    )
                    .await?;
                if through.get() < ack.acked_cursor_seq.get() {
                    return Err(ProblemCode::LookupUnavailable.into());
                }
                let mut receipt = self.envelope("billium.accounting.ack_receipt.v1");
                receipt["ackedCursorSeq"] = json!(through);
                Ok((200, receipt))
            }
            "billium.accounting.ack.v2" => {
                let ack: AckV2 =
                    serde_json::from_value(raw).map_err(|_| ProblemCode::ValidationInvalid)?;
                check_ack_scope(
                    self,
                    &ack.tenant_ref,
                    &ack.installation_ref,
                    &ack.seller_ref,
                    &ack.environment,
                    &ack.subscriber_ref,
                )?;
                if !valid_reference(&ack.owner_ref)
                    || !valid_reference(&ack.attempt_ref)
                    || idempotency_header
                        .as_deref()
                        .is_some_and(|hdr| hdr != ack.attempt_ref)
                {
                    return Err(ProblemCode::ValidationInvalid.into());
                }
                // Bind the claimed owner to the verified Ed25519 key identifier.
                if self.owner_keys.get(&kid).map(String::as_str) != Some(ack.owner_ref.as_str()) {
                    return Err(ProblemCode::AuthDenied.into());
                }
                let saved = self
                    .store
                    .dispatch(
                        &self.scope,
                        &ack.attempt_ref,
                        AdmittedAckFacts {
                            subscriber: ack.subscriber_ref,
                            owner_ref: ack.owner_ref,
                            generation: ack.generation.get(),
                            through: ack.acked_cursor_seq,
                        },
                    )
                    .await?;
                let mut receipt = self.envelope("billium.accounting.ack_receipt.v2");
                receipt["attemptRef"] = json!(saved.attempt_ref);
                receipt["ownerRef"] = json!(saved.owner_ref);
                receipt["generation"] = json!(saved.generation.to_string());
                receipt["requestedSeq"] = json!(saved.requested_seq.to_string());
                receipt["acceptedSeq"] = json!(saved.accepted_seq.to_string());
                Ok((200, receipt))
            }
            _ => Err(ProblemCode::SchemaUnsupported.into()),
        }
    }

    fn archive(&self, range: Value, page: FactPage) -> Result<Response, ProblemCode> {
        let mut bytes = Vec::new();
        for row in page.envelopes {
            bytes.extend(row);
            bytes.push(b'\n');
        }
        let mut manifest = range;
        manifest["schema"] = json!("billium.accounting.archive.v1");
        manifest["sha256"] = json!(billium_core::sha256_digest(&bytes));
        let (canonical, sig) = self.signed(&manifest)?;
        Ok((
            [
                (header::CONTENT_TYPE.as_str(), "application/x-ndjson"),
                ("x-billium-manifest", &URL_SAFE_NO_PAD.encode(canonical)),
                (WIRE_SIGNATURE_HEADER, &sig),
            ],
            bytes,
        )
            .into_response())
    }
}

fn canonical_body(body: &Value) -> Result<Vec<u8>, ProblemCode> {
    scan_json_strict(body.to_string().as_bytes())
        .and_then(|d| d.canonical_bytes())
        .map_err(|_| ProblemCode::LookupUnavailable)
}

#[derive(Clone, Copy)]
enum View {
    Facts,
    Archive,
    Balance,
}

/// Signed, seller-scoped accounting endpoints for independent hosts.
pub fn accounting_router(service: Arc<AccountingSubscriber>) -> Router {
    Router::new()
        .route(
            "/billium/v1/sellers/{sellerRef}/accounting/reconciliation/subledger-balance",
            get(read).layer(Extension(View::Balance)),
        )
        .route(
            "/billium/v1/sellers/{sellerRef}/accounting/facts",
            get(read).layer(Extension(View::Facts)),
        )
        .route(
            "/billium/v1/sellers/{sellerRef}/accounting/facts.jcs.ndjson",
            get(read).layer(Extension(View::Archive)),
        )
        .route(
            "/billium/v1/sellers/{sellerRef}/accounting/cursors/ack",
            post(ack),
        )
        .route(
            "/billium/v1/sellers/{sellerRef}/accounting/cursors/ack/outcome",
            get(super::accounting_outcome::read_outcome),
        )
        .with_state(service)
}

pub(super) fn check_seller(
    service: &AccountingSubscriber,
    seller: &str,
) -> Result<(), ProblemCode> {
    if seller != service.scope.parts().2 {
        return Err(ProblemCode::AuthDenied);
    }
    Ok(())
}

async fn read(
    Extension(view): Extension<View>,
    State(service): State<Arc<AccountingSubscriber>>,
    Path(seller): Path<String>,
    req: Request,
) -> Response {
    service.handle_read(Some(&seller), view, req).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AckV1 {
    #[expect(
        dead_code,
        reason = "validated by schema discriminator before decoding"
    )]
    schema: String,
    tenant_ref: String,
    installation_ref: String,
    seller_ref: String,
    environment: String,
    subscriber_ref: String,
    acked_cursor_seq: DecimalId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AckV2 {
    #[expect(
        dead_code,
        reason = "validated by schema discriminator before decoding"
    )]
    schema: String,
    tenant_ref: String,
    installation_ref: String,
    seller_ref: String,
    environment: String,
    subscriber_ref: String,
    owner_ref: String,
    generation: DecimalId,
    attempt_ref: String,
    acked_cursor_seq: DecimalId,
}

fn check_ack_scope(
    service: &AccountingSubscriber,
    tenant: &str,
    installation: &str,
    seller: &str,
    environment: &str,
    subscriber: &str,
) -> Result<(), ProblemCode> {
    if (tenant, installation, seller, environment) != service.scope.parts()
        || subscriber != service.subscriber
    {
        return Err(ProblemCode::AuthDenied);
    }
    Ok(())
}

async fn ack(
    State(service): State<Arc<AccountingSubscriber>>,
    Path(seller): Path<String>,
    req: Request,
) -> Response {
    let outcome = service.process_ack(Some(&seller), req).await;
    let mut response = sign_outcome(&service.signer, outcome);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}
