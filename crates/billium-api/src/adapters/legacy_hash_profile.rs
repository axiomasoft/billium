//! Original receipt bytes are evidence, never input to a new signature.
use billium_store_pg::MultiSellerScope;
use serde_json::{Value, json};

pub(crate) const LEGACY: &str = "2027-01-legacy-39cf0ef4";
const HASH: &str = "sha256:1795bcd7665d30de73b9591f42dd016f163f29e57a017072ad3829e4516fb8de";

pub(crate) fn write_error(body: &Value) -> Option<(u16, Value)> {
    let hashes = [
        body.get("specHash"),
        body["command"].get("specHash"),
        body["command"]["input"].get("specHash"),
    ];
    let code = if hashes.into_iter().flatten().any(|hash| hash == HASH) {
        "legacy_profile_verify_only"
    } else if hashes
        .into_iter()
        .flatten()
        .any(|hash| hash != super::CURRENT_HASH)
    {
        "unsupported_spec_hash"
    } else {
        return None;
    };
    Some((
        409,
        json!({"code":code,"title":code,"status":409,"retryable":false,"sameKey":false}),
    ))
}

pub(crate) fn active_profile() -> Value {
    json!({"query":"readHashProfile","profile_id":"2027-01"})
}

pub(crate) fn is_active(row: &Value) -> bool {
    row["profile_id"] == "2027-01"
        && row["schema_hash"] == super::CURRENT_HASH
        && row["mode"] == "active"
}

pub(crate) fn lookup(digest: &str) -> Value {
    json!({"query":"verifyLegacyReceipt","hash_profile":LEGACY,"schema_hash":HASH,"opaque_digest":digest})
}

pub(crate) fn verify<'a>(
    scope: &MultiSellerScope,
    digest: &str,
    row: &'a Value,
) -> Option<&'a Value> {
    (row["tenant_id"] == scope.tenant_id
        && row["installation_ref"] == scope.installation_ref
        && row["environment"] == scope.environment
        && row["seller_ref"] == scope.seller_ref
        && row["opaque_digest"] == digest
        && row["hash_profile"] == LEGACY
        && row["schema_hash"] == HASH)
        .then_some(row)
}

pub(crate) fn references(digest: &str) -> Value {
    json!({"legacy_digest":digest,"profile":LEGACY})
}

#[cfg(test)]
mod tests {
    use super::*;
    use billium_wire::{Ed25519Verifier, verify_json};
    use ed25519_dalek::SigningKey;
    use std::collections::HashMap;

    #[test]
    fn legacy_write_conflicts_and_read_is_immutable() {
        assert!(write_error(&json!({"specHash":super::super::CURRENT_HASH, "command":{"input":{"specHash":HASH}}})).is_some());
        assert!(!is_active(
            &json!({"profile_id":LEGACY,"schema_hash":HASH,"mode":"verify_only"})
        ));
        let conflict = write_error(&json!({"specHash":HASH}));
        assert_eq!(conflict.as_ref().map(|r| r.0), Some(409));
        assert_eq!(
            conflict.map(|r| r.1["code"].clone()),
            Some(json!("legacy_profile_verify_only"))
        );
        assert!(write_error(&json!({"specHash":super::super::CURRENT_HASH})).is_none());
        let mut scope = MultiSellerScope {
            tenant_id: "tenant".into(),
            installation_ref: "inst".into(),
            environment: "test".into(),
            seller_ref: "school:A".into(),
        };
        let row = json!({"tenant_id":"tenant","installation_ref":"inst","environment":"test","seller_ref":"school:A",
            "opaque_digest":"original","hash_profile":LEGACY,"schema_hash":HASH,"target_pk":"1"});
        let before = row.clone();
        assert_eq!(verify(&scope, "original", &row), Some(&before));
        assert!(verify(&scope, "other", &row).is_none());
        scope.seller_ref = "school:B".into();
        assert!(verify(&scope, "original", &row).is_none());
        assert_eq!(
            references("original"),
            json!({"profile":LEGACY,"legacy_digest":"original"})
        );
        assert_eq!(row, before);
    }

    #[test]
    fn verifies_the_original_import_row() -> Result<(), &'static str> {
        use crate::application::direct_import::{
            AcceptanceToken, LookupRow, ReceiptSource, Scope, synthesize,
        };
        let scope = Scope {
            tenant_id: "tenant".into(),
            installation_ref: "inst".into(),
            environment: "test".into(),
            seller_ref: "school:A".into(),
        };
        let row = ReceiptSource {
            scope: scope.clone(),
            token: b"abc".to_vec(),
            command_class: "allocate".into(),
            command_key: "allocation-1".into(),
            causation_ref: None,
            target_table: "allocations".into(),
            target_pk: "1".into(),
            kid: "legacy".into(),
            journal_seq: 1,
        };
        let rows: Vec<LookupRow> = synthesize(
            &scope,
            "batch",
            [row],
            &[AcceptanceToken {
                scope: &scope,
                token: b"abc",
                command_key: "allocation-1",
            }],
        )?;
        let seller = MultiSellerScope {
            tenant_id: scope.tenant_id,
            installation_ref: scope.installation_ref,
            environment: scope.environment,
            seller_ref: scope.seller_ref,
        };
        let receipt = json!(rows[0]);
        let digest = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(verify(&seller, digest, &receipt), Some(&receipt));
        assert_eq!(receipt["journal_seq"], "1");
        assert!(receipt.get("token").is_none());
        Ok(())
    }

    #[test]
    fn verifies_laravel_envelope_and_all_signed_fields() -> Result<(), Box<dyn std::error::Error>> {
        let key = SigningKey::from_bytes(&[11; 32]).verifying_key();
        let verifier = Ed25519Verifier::new(HashMap::from([("host".into(), key)]));
        let signature = "ed25519;kid=host;sig=ln-sI-Aq0IBSOt5RfQl4vR1C15jVaAG_N8HkZXmb5Wcpb5E8gaAnaB5s3XMpdYOTyovAagZ-yLuUDcsPYcN0Dw";
        let mut envelope = json!({
            "schema":"billium.request.envelope.v2","method":"POST","kid":"host",
            "tenant":"tenant","installation":"inst","environment":"test",
            "path":"/billium/v1/sellers/seller%3Aone/receivable-commands",
            "seller_ref":"seller:one","authority_epoch":7,"nonce":"0123456789abcdef",
            "ts":1800000000,"command_key":"c1","causation_ref":"cause",
            "body_sha256":"sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        });
        assert_eq!(
            verify_json(&verifier, signature, &serde_json::to_vec(&envelope)?)?.0,
            "host"
        );
        envelope["authority_epoch"] = json!(8);
        assert!(verify_json(&verifier, signature, &serde_json::to_vec(&envelope)?).is_err());
        Ok(())
    }
}
