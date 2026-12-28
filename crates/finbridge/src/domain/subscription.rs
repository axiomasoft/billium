use std::collections::BTreeSet;

use billium_core::{CurrencyCode, PrefixedUlid, ProblemCode, scan_json_strict};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::export::AckFacts;

/// Canonical schema identifier for H02 subscription scope bindings.
pub const SUBSCRIPTION_SCHEMA_V1: &str = "billium.accounting.subscription.v1";

fn valid_ref(value: &str) -> bool {
    (1..=200).contains(&value.len()) && value.trim() == value && !value.contains('\0')
}

/// Producer-side five-tuple identifying an accounting export subscription.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubscriptionCoordinates {
    /// Prefixed tenant ULID (`ten_...`).
    pub tenant_ref: String,
    /// Opaque installation identifier.
    pub installation_ref: String,
    /// Opaque seller identifier.
    pub seller_ref: String,
    /// Deployment environment (`test`, `live`, `stage`, or `prod`).
    pub environment: String,
    /// Stable host-admitted subscriber identifier independent of key rotation.
    pub subscriber_ref: String,
}

impl SubscriptionCoordinates {
    /// Validate syntax and bounds of all five coordinates.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        PrefixedUlid::parse_with_prefix("ten", &self.tenant_ref)
            .map_err(|_| ProblemCode::ValidationInvalid)?;
        for value in [
            &self.installation_ref,
            &self.seller_ref,
            &self.environment,
            &self.subscriber_ref,
        ] {
            if !valid_ref(value) {
                return Err(ProblemCode::ValidationInvalid);
            }
        }
        Ok(())
    }
}

/// Consumer-side destination mapped to a subscription.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecipientTarget {
    /// Logical consumer/recipient identifier.
    pub recipient_ref: String,
    /// Target ledger book identifier owned by the recipient.
    pub book_ref: String,
}

impl RecipientTarget {
    /// Validate syntax and bounds of recipient and book identifiers.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if !valid_ref(&self.recipient_ref) || !valid_ref(&self.book_ref) {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }
}

/// Independently granted permissions for reading, posting, and acknowledging facts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubscriptionPermissions {
    /// May read fact pages, archives, and balance snapshots.
    pub read: bool,
    /// May post/reflect facts into the consumer ledger book.
    pub post: bool,
    /// May advance the producer subscriber cursor via ACK.
    pub ack: bool,
}

impl SubscriptionPermissions {
    /// Construct explicit, independent capability flags.
    pub const fn new(read: bool, post: bool, ack: bool) -> Self {
        Self { read, post, ack }
    }

    /// Read-only comparison profile (B3): forbids posting and ACK.
    pub const fn read_only() -> Self {
        Self::new(true, false, false)
    }

    /// Full delivery profile permitting read, post, and ACK.
    pub const fn full() -> Self {
        Self::new(true, true, true)
    }

    /// Check whether the requested operation is explicitly permitted.
    pub const fn allows(self, op: SubscriptionOperation) -> bool {
        match op {
            SubscriptionOperation::Read => self.read,
            SubscriptionOperation::Post => self.post,
            SubscriptionOperation::Ack => self.ack,
        }
    }
}

/// Distinct accounting export operations guarded by separate permissions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubscriptionOperation {
    /// Pull fact pages, archives, or balance snapshots.
    Read,
    /// Post/reflect facts into the target ledger book.
    Post,
    /// Advance the producer's durable subscriber cursor.
    Ack,
}

/// Complete organization and currency scope sharing the subscription cursor.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubscriptionCoverage {
    /// Buyer/organization references included in this subscription stream.
    pub organizations: BTreeSet<String>,
    /// ISO 4217 currencies included in this subscription stream.
    pub currencies: BTreeSet<CurrencyCode>,
}

impl SubscriptionCoverage {
    /// Validate that coverage is non-empty and all organization refs are well-formed.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if self.organizations.is_empty()
            || self.currencies.is_empty()
            || !self.organizations.iter().all(|org| valid_ref(org))
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }

    /// Returns true iff all covered organizations and currencies are included.
    pub fn is_fully_covered_by(
        &self,
        verified_organizations: &BTreeSet<String>,
        verified_currencies: &BTreeSet<CurrencyCode>,
    ) -> bool {
        self.organizations.is_subset(verified_organizations)
            && self.currencies.is_subset(verified_currencies)
    }
}

/// Versioned binding between a Billium subscription scope, recipient book,
/// separated permissions, and full cursor coverage.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubscriptionScope {
    /// Must equal [`SUBSCRIPTION_SCHEMA_V1`].
    pub schema: String,
    /// Producer five-tuple bound to this subscription.
    #[serde(flatten)]
    pub coordinates: SubscriptionCoordinates,
    /// Consumer recipient and ledger book bound to this subscription.
    #[serde(flatten)]
    pub recipient: RecipientTarget,
    /// Separated read, post, and ACK grants.
    pub permissions: SubscriptionPermissions,
    /// Full set of organizations and currencies sharing the subscription cursor.
    pub coverage: SubscriptionCoverage,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvelopeScopeView {
    installation_ref: String,
    environment: String,
    seller_ref: String,
    buyer_party_ref: String,
    money: EnvelopeMoneyView,
}

#[derive(Deserialize)]
struct EnvelopeMoneyView {
    currency: CurrencyCode,
}

impl SubscriptionScope {
    /// Construct and validate a v1 subscription scope binding.
    pub fn new(
        coordinates: SubscriptionCoordinates,
        recipient: RecipientTarget,
        permissions: SubscriptionPermissions,
        coverage: SubscriptionCoverage,
    ) -> Result<Self, ProblemCode> {
        let scope = Self {
            schema: SUBSCRIPTION_SCHEMA_V1.to_owned(),
            coordinates,
            recipient,
            permissions,
            coverage,
        };
        scope.validate()?;
        Ok(scope)
    }

    /// Validate schema discriminator, coordinates, recipient, and non-empty coverage.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if self.schema != SUBSCRIPTION_SCHEMA_V1 {
            return Err(ProblemCode::SchemaUnsupported);
        }
        self.coordinates.validate()?;
        self.recipient.validate()?;
        self.coverage.validate()?;
        Ok(())
    }

    /// Verify exact five-tuple coordinates, recipient/book target, and operation permission.
    pub fn authorize(
        &self,
        coordinates: &SubscriptionCoordinates,
        recipient: &RecipientTarget,
        op: SubscriptionOperation,
    ) -> Result<(), ProblemCode> {
        self.validate()?;
        if coordinates != &self.coordinates || recipient != &self.recipient {
            return Err(ProblemCode::AuthDenied);
        }
        if !self.permissions.allows(op) {
            return Err(ProblemCode::AuthDenied);
        }
        Ok(())
    }

    /// Return a read-only slice restricted to one covered currency without
    /// altering this subscription's coverage or ACK requirements.
    pub fn slice_by_currency(
        &self,
        coordinates: &SubscriptionCoordinates,
        recipient: &RecipientTarget,
        envelopes: &[Vec<u8>],
        currency: CurrencyCode,
    ) -> Result<Vec<Vec<u8>>, ProblemCode> {
        self.authorize(coordinates, recipient, SubscriptionOperation::Read)?;
        if !self.coverage.currencies.contains(&currency) {
            return Err(ProblemCode::AuthDenied);
        }
        let mut sliced = Vec::new();
        for raw in envelopes {
            let view: EnvelopeScopeView =
                serde_json::from_slice(raw).map_err(|_| ProblemCode::ValidationInvalid)?;
            if view.installation_ref != self.coordinates.installation_ref
                || view.environment != self.coordinates.environment
                || view.seller_ref != self.coordinates.seller_ref
                || !self.coverage.organizations.contains(&view.buyer_party_ref)
                || !self.coverage.currencies.contains(&view.money.currency)
            {
                return Err(ProblemCode::AuthDenied);
            }
            if view.money.currency == currency {
                sliced.push(raw.clone());
            }
        }
        Ok(sliced)
    }

    /// Authorize an ACK only when coordinates, recipient/book, `ack` permission,
    /// subscriber identity, and **full** cursor coverage are all satisfied.
    pub fn authorize_ack(
        &self,
        coordinates: &SubscriptionCoordinates,
        recipient: &RecipientTarget,
        ack: &AckFacts,
        verified_organizations: &BTreeSet<String>,
        verified_currencies: &BTreeSet<CurrencyCode>,
    ) -> Result<AckFacts, ProblemCode> {
        self.authorize(coordinates, recipient, SubscriptionOperation::Ack)?;
        if !valid_ref(&ack.subscriber) || ack.subscriber != self.coordinates.subscriber_ref {
            return Err(ProblemCode::AuthDenied);
        }
        if !self
            .coverage
            .is_fully_covered_by(verified_organizations, verified_currencies)
        {
            return Err(ProblemCode::AuthDenied);
        }
        Ok(ack.clone())
    }

    /// Serialize this binding as canonical RFC 8785 JCS bytes.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, ProblemCode> {
        self.validate()?;
        let value: Value =
            serde_json::to_value(self).map_err(|_| ProblemCode::LookupUnavailable)?;
        scan_json_strict(value.to_string().as_bytes())
            .and_then(|doc| doc.canonical_bytes())
            .map_err(|_| ProblemCode::LookupUnavailable)
    }

    /// Compute the canonical `sha256:...` digest of this binding.
    pub fn digest(&self) -> Result<String, ProblemCode> {
        let bytes = self.canonical_bytes()?;
        scan_json_strict(&bytes)
            .and_then(|doc| doc.envelope_digest("digest"))
            .map_err(|_| ProblemCode::LookupUnavailable)
    }
}
