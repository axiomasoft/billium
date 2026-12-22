//! Test client for the published single-seller signing contract.
use axum::http::HeaderMap;
use billium_core::{scan_json_strict, sha256_digest};
use billium_wire::{Ed25519Signer, WIRE_SIGNATURE_HEADER, sign_json};
use serde_json::json;
use std::{error::Error, time::Duration};

pub(crate) fn headers(
    signer: &Ed25519Signer,
    scope: (&str, &str, &str, &str),
    method: &str,
    target: &str,
    input: &[u8],
    key: Option<&str>,
) -> Result<HeaderMap, Box<dyn Error>> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| "nonce generation failed")?;
    let nonce = format!("{:032x}", u128::from_be_bytes(random));
    let expires = format!("{:.0}", jiff::Timestamp::now() + Duration::from_secs(30));
    signed(
        signer,
        scope,
        (method, target),
        input,
        key,
        &nonce,
        &expires,
    )
}

pub(crate) fn signed(
    signer: &Ed25519Signer,
    (tenant, installation, seller, environment): (&str, &str, &str, &str),
    (method, target): (&str, &str),
    input: &[u8],
    key: Option<&str>,
    nonce: &str,
    expires: &str,
) -> Result<HeaderMap, Box<dyn Error>> {
    let bytes = scan_json_strict(input)?.canonical_bytes()?;
    let frame = json!({
        "schema":"billium.http.request.v1", "method":method, "target":target,
        "tenantRef":tenant, "installationRef":installation, "sellerRef":seller,
        "environment":environment, "idempotencyKey":key, "requestSha256":sha256_digest(&bytes),
        "nonce":nonce, "expiresAt":expires
    });
    let mut headers = HeaderMap::new();
    headers.insert("x-billium-nonce", nonce.parse()?);
    headers.insert("x-billium-expires-at", expires.parse()?);
    headers.insert(
        WIRE_SIGNATURE_HEADER,
        sign_json(signer, frame.to_string().as_bytes())?.parse()?,
    );
    if let Some(key) = key {
        headers.insert("idempotency-key", key.parse()?);
    }
    Ok(headers)
}
