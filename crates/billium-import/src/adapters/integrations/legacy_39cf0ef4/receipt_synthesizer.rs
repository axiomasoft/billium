use super::{PROFILE, SCHEMA_HASH};
use billium_platform::valid_reference;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const UNREPRODUCIBLE: &str = "DIRECT_IMPORT_UNREPRODUCIBLE_TOKEN";

/// Coordinates of the authorized source export and destination lookup.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Scope {
    /// Tenant identifier.
    pub tenant_id: String,
    /// Source installation.
    pub installation_ref: String,
    /// Deployment environment.
    pub environment: String,
    /// Seller within the installation.
    pub seller_ref: String,
}

/// A token retained by the consumer, independent of the historical row export.
pub struct AcceptanceToken<'a> {
    /// Original coordinates of the saved token.
    pub scope: &'a Scope,
    /// Exact opaque bytes without any decoding or re-signing.
    pub token: &'a [u8],
    /// Expected original command.
    pub command_key: &'a str,
}

/// Evidence recovered from a historical command record.
#[derive(Clone, Debug, Serialize)]
pub struct ReceiptSource {
    /// Original scope, checked before mapping.
    #[serde(flatten)]
    pub scope: Scope,
    /// Exact token recovered from the original record. Never exported.
    #[serde(skip)]
    pub token: Vec<u8>,
    /// Original operation.
    pub command_class: String,
    /// Original idempotency key.
    pub command_key: String,
    /// Workflow identity when available.
    pub causation_ref: Option<String>,
    /// Historical table.
    pub target_table: String,
    /// Exact historical primary key.
    pub target_pk: String,
    /// Historical signer.
    pub kid: String,
    /// Original seller sequence.
    #[serde(with = "billium_core::decimal_i64")]
    pub journal_seq: i64,
}

/// A row of billium_opaque_receipt_lookup with database-generated created_at.
#[derive(Debug, Serialize)]
pub struct LookupRow {
    #[serde(flatten)]
    source: ReceiptSource,
    hash_profile: &'static str,
    schema_hash: &'static str,
    opaque_digest: String,
    import_batch_id: String,
}

impl LookupRow {
    /// Validated source columns with the opaque token removed.
    pub fn source(&self) -> &ReceiptSource {
        &self.source
    }

    /// Profile and schema hash to bind without changing the historical identity.
    pub fn profile(&self) -> (&str, &str) {
        (self.hash_profile, self.schema_hash)
    }

    /// Lookup key derived from the exact original bytes.
    pub fn opaque_digest(&self) -> &str {
        &self.opaque_digest
    }

    /// Batch responsible for importing this row.
    pub fn import_batch_id(&self) -> &str {
        &self.import_batch_id
    }
}

fn opaque_digest(token: &[u8]) -> Result<String, &'static str> {
    if token.is_empty() {
        return Err(UNREPRODUCIBLE);
    }
    Ok(format!("sha256:{:x}", Sha256::digest(token)))
}

/// Return the entire validated batch or fail before publishing any rows.
pub fn synthesize(
    scope: &Scope,
    batch: &str,
    rows: impl IntoIterator<Item = ReceiptSource>,
    acceptance: &[AcceptanceToken<'_>],
) -> Result<Vec<LookupRow>, &'static str> {
    if ![
        batch,
        &scope.tenant_id,
        &scope.installation_ref,
        &scope.environment,
        &scope.seller_ref,
    ]
    .into_iter()
    .all(valid_reference)
    {
        return Err(UNREPRODUCIBLE);
    }
    let mut keys = BTreeSet::new();
    let mut index = BTreeMap::new();
    for mut source in rows {
        let digest = opaque_digest(&source.token)?;
        if &source.scope != scope
            || source.journal_seq < 1
            || [
                &source.command_class,
                &source.command_key,
                &source.target_table,
                &source.target_pk,
                &source.kid,
            ]
            .into_iter()
            .chain(source.causation_ref.iter())
            .any(|s| !valid_reference(s))
            || !keys.insert(source.command_key.clone())
            || index.contains_key(&digest)
        {
            return Err(UNREPRODUCIBLE);
        }
        source.token = Vec::new();
        index.insert(
            digest.clone(),
            LookupRow {
                source,
                hash_profile: PROFILE,
                schema_hash: SCHEMA_HASH,
                opaque_digest: digest,
                import_batch_id: batch.into(),
            },
        );
    }
    for saved in acceptance {
        if saved.scope != scope
            || index
                .get(&opaque_digest(saved.token)?)
                .is_none_or(|row| row.source.command_key != saved.command_key)
        {
            return Err(UNREPRODUCIBLE);
        }
    }
    Ok(index.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_exact_tokens_in_the_original_scope() -> Result<(), &'static str> {
        let scope = Scope {
            tenant_id: "t".into(),
            installation_ref: "i".into(),
            environment: "test".into(),
            seller_ref: "school:A".into(),
        };
        let row = ReceiptSource {
            scope: scope.clone(),
            token: b"abc".to_vec(),
            command_class: "allocate".into(),
            command_key: "k".into(),
            causation_ref: None,
            target_table: "allocations".into(),
            target_pk: "1".into(),
            kid: "legacy".into(),
            journal_seq: 1,
        };
        let other = Scope {
            seller_ref: "school:B".into(),
            ..scope.clone()
        };
        let run = |scope_for_token, token| {
            synthesize(
                &scope,
                "batch",
                [row.clone()],
                &[AcceptanceToken {
                    scope: scope_for_token,
                    token,
                    command_key: "k",
                }],
            )
        };
        let rows = run(&scope, b"abc")?;
        assert_eq!(
            rows[0].opaque_digest(),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(rows[0].profile(), (PROFILE, SCHEMA_HASH));
        assert_eq!(rows[0].import_batch_id(), "batch");
        assert!(rows[0].source().token.is_empty());
        assert_eq!(run(&scope, b"").err(), Some(UNREPRODUCIBLE));
        assert_eq!(run(&scope, b"abd").err(), Some(UNREPRODUCIBLE));
        assert_eq!(run(&other, b"abc").err(), Some(UNREPRODUCIBLE));
        Ok(())
    }
}
