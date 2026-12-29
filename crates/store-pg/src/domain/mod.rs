use billium_core::{PrefixedUlid, ProblemCode};

/// Billing coordinates supplied by trusted admission. Legacy installation and seller
/// references are opaque identifiers. The internal tenant identifier is a prefixed ULID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TenantScope {
    pub(crate) tenant: PrefixedUlid,
    pub(crate) installation: String,
    pub(crate) seller: String,
    pub(crate) environment: String,
}

impl TenantScope {
    /// Trusted tenant, installation, seller and environment, in that order.
    pub fn parts(&self) -> (&str, &str, &str, &str) {
        (
            self.tenant.as_str(),
            &self.installation,
            &self.seller,
            &self.environment,
        )
    }

    /// Validates the complete RLS prologue before a connection is checked out.
    pub fn new(
        tenant: &str,
        installation: &str,
        seller: &str,
        environment: &str,
    ) -> Result<Self, ProblemCode> {
        let _ = axioma_tenant_core::TenantId::parse(tenant)
            .map_err(|_| ProblemCode::ValidationInvalid)?;
        let tenant = PrefixedUlid::parse_with_prefix("ten", tenant)
            .map_err(|_| ProblemCode::ValidationInvalid)?;
        for value in [installation, seller] {
            if !(1..=200).contains(&value.chars().count()) || value.contains('\0') {
                return Err(ProblemCode::ValidationInvalid);
            }
        }
        if !matches!(environment, "test" | "live") {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(Self {
            tenant,
            installation: installation.to_owned(),
            seller: seller.to_owned(),
            environment: environment.to_owned(),
        })
    }

    /// Returns the shared [`axioma_tenant_core::TenantId`] validated for this scope.
    pub fn tenant_id(&self) -> Result<axioma_tenant_core::TenantId, ProblemCode> {
        axioma_tenant_core::TenantId::parse(self.tenant.as_str())
            .map_err(|_| ProblemCode::ValidationInvalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_the_trusted_scope_before_checkout() {
        let tenant = "ten_01J00000000000000000000000";
        assert!(TenantScope::new(tenant, "inst", "seller-a", "test").is_ok());
        assert!(TenantScope::new(tenant, "inst", "seller-a", "live").is_ok());
        for (tenant, installation, seller, environment) in [
            ("sel_01J00000000000000000000000", "inst", "seller-a", "test"),
            (tenant, "", "seller-a", "test"),
            (tenant, "inst", "", "test"),
            (tenant, "inst", "seller-a", ""),
            (tenant, "in\0st", "seller-a", "test"),
        ] {
            assert_eq!(
                TenantScope::new(tenant, installation, seller, environment),
                Err(ProblemCode::ValidationInvalid)
            );
        }
    }
}

/// Financial admission supplied by the host after verifying the process token and
/// its activation certificate for this caller's complete tenant/seller scope.
#[derive(Clone, Debug)]
pub struct FinancialContext {
    /// Authenticated billing coordinates.
    pub scope: TenantScope,
    /// Host-adopted session. A historical replay only needs the authenticated scope.
    pub session: Option<AdoptedSession>,
}

/// Verified active financial session expected by this process.
#[derive(Clone, Debug)]
pub struct AdoptedSession {
    /// Scope covered by the verified host authorization.
    pub scope: TenantScope,
    /// Host owner of the process token.
    pub owner_session_ref: String,
    /// Deployment generation covered by the token.
    pub deployment_generation: i64,
    /// Attachment generation covered by the token.
    pub attachment_generation: i64,
    /// Authority epoch covered by the token.
    pub authority_epoch: i64,
    /// Earliest expiry of the host token and its activation evidence.
    pub expires_at: billium_core::UtcTimestamp,
    /// Local financial-session epoch authorized by the host.
    pub epoch: i64,
    /// Immutable activation certificate supplied independently of the local store.
    pub certificate: String,
}

/// Registry scope for envelope v2. Installation and seller references are opaque.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MultiSellerScope {
    /// Tenant bound to the signing key.
    pub tenant_id: String,
    /// Installation bound to the signing key.
    pub installation_ref: String,
    /// Deployment environment.
    pub environment: String,
    /// Signed seller reference.
    pub seller_ref: String,
}

/// Deployment ceiling before resolving individual seller entitlements.
#[derive(Clone, Copy, Default, Debug, serde::Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct CapabilityFlags {
    /// Accept provider observations.
    pub incoming_observations: bool,
    /// Dispatch payments.
    pub outgoing_payments: bool,
    /// Commercial operations.
    pub commercial: bool,
    /// Manage receivables.
    pub receivables: bool,
    /// Manage legal documents.
    pub documents: bool,
    /// Ingest usage.
    pub usage: bool,
    /// Run collections.
    pub collection: bool,
    /// Manage execution and worker leases.
    pub execution: bool,
}

impl CapabilityFlags {
    /// Check deployment dependencies before serving requests.
    pub fn validate(self, pull_enabled: bool) -> Result<(), &'static str> {
        if self.outgoing_payments && !(self.execution && pull_enabled) {
            return Err("outgoing_payments requires execution and pull host tasks");
        }
        Ok(())
    }

    /// Restrict deployment features to granted modules.
    pub fn intersect(self, modules: &[String]) -> Self {
        let has = |name| modules.iter().any(|m| m == name);
        let execution = self.execution && has("execution");
        Self {
            incoming_observations: self.incoming_observations && has("incoming_observations"),
            outgoing_payments: self.outgoing_payments && has("outgoing_payments") && execution,
            commercial: self.commercial && has("commercial"),
            receivables: self.receivables && has("receivables"),
            documents: self.documents && has("documents"),
            usage: self.usage && has("usage"),
            collection: self.collection && has("collection"),
            execution,
        }
    }
}

#[cfg(test)]
mod capability_tests {
    use super::CapabilityFlags;

    #[test]
    fn outgoing_requires_execution_and_pull() {
        let mut flags = CapabilityFlags {
            outgoing_payments: true,
            ..Default::default()
        };
        assert!(flags.validate(true).is_err());
        flags.execution = true;
        assert!(flags.validate(false).is_err());
        assert!(flags.validate(true).is_ok());
        assert!(
            !flags
                .intersect(&["outgoing_payments".into()])
                .outgoing_payments
        );
        assert!(
            flags
                .intersect(&["outgoing_payments".into(), "execution".into()])
                .outgoing_payments
        );
    }
}
