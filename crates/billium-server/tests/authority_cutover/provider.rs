#![cfg(test)]

use billium_core::{DecimalId, ProblemCode, scan_json_strict};
use billium_execution::{
    ArchivedCallback, CallbackVerifier, MerchantRevision, PaymentAttempt, PaymentDriver,
    PaymentIntent, ProviderOutcome, VerifiedCharge, WriterAdmission, WriterLease,
};
use billium_platform::ExecutionRoute;
use billium_ports::PortFuture;
use billium_store_pg::FinancialContext;
use billium_wire::{Ed25519Signer, Ed25519Verifier, sign_json, verify_json};
use ed25519_dalek::SigningKey;
use serde_json::json;
use std::{collections::HashMap, error::Error, sync::Mutex};

pub(super) struct Provider {
    archive: Mutex<HashMap<String, (Vec<u8>, String)>>,
    pub(super) calls: Mutex<Vec<(i64, PaymentAttempt)>>,
    signer: Ed25519Signer,
    verifier: Ed25519Verifier,
}

impl Provider {
    pub(super) fn new() -> Self {
        let key = SigningKey::from_bytes(&[47; 32]);
        Self {
            archive: Mutex::default(),
            calls: Mutex::default(),
            verifier: Ed25519Verifier::new(HashMap::from([(
                "payment-provider".into(),
                key.verifying_key(),
            )])),
            signer: Ed25519Signer::new("payment-provider".into(), key),
        }
    }

    pub(super) fn evidence(&self, refund: bool) -> Result<ArchivedCallback, Box<dyn Error>> {
        let operation = if refund {
            "refund-cutover"
        } else {
            "payment-cutover"
        };
        let event = format!("event-{operation}");
        let money = |minor: &str| json!({"minor":minor,"currency":"RUB"});
        let body = json!({"providerEventId":event,"stableEffectId":format!("cash-{operation}"),
            "operationRef":operation,"merchantAccountRef":"account-v1",
            "money":money(if refund {"3000"} else {"12000"}),"observedAt":"2026-12-09T00:00:00Z",
            "material":{"state":"succeeded","action":if refund {"refund"} else {"execute"},
                "providerRevision":if refund {"2"} else {"1"},"authorizedTotal":money("12000"),
                "capturedTotal":money("12000"),"refundedTotal":money(if refund {"3000"} else {"0"}),
                "voidedTotal":money("0")}});
        let document = scan_json_strict(body.to_string().as_bytes())?;
        let bytes = document.canonical_bytes()?;
        self.archive.lock().unwrap().insert(
            event.clone(),
            (bytes.clone(), sign_json(&self.signer, &bytes)?),
        );
        Ok(ArchivedCallback {
            merchant_revision_ref: "v1".into(),
            secure_payload_ref: event.clone(),
            payload_digest: document.envelope_digest("")?,
            provider_event_id: event,
        })
    }
}

pub(super) fn merchant(revision: &str) -> MerchantRevision {
    MerchantRevision {
        account_ref: format!("account-{revision}"),
        revision_ref: revision.into(),
        route: ExecutionRoute {
            executor_ref: if revision == "v1" {
                "embedded-commerz"
            } else {
                "remote-billium"
            }
            .into(),
            routing_epoch: DecimalId::new(if revision == "v1" { 1 } else { 2 }).unwrap(),
        },
        credential_revision_ref: format!("credential-{revision}"),
        credential_ref: format!("secret://fixture/{revision}"),
        driver_ref: format!("driver-{revision}"),
        qualification_evidence_ref: format!("qualification-{revision}"),
    }
}

impl WriterAdmission<FinancialContext> for Provider {
    fn verify<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        namespace: &'a str,
        intent: &'a PaymentIntent,
    ) -> PortFuture<'a, WriterLease> {
        Box::pin(async move {
            assert_eq!(namespace, "checkout");
            let session = ctx.session.as_ref().unwrap();
            Ok(WriterLease {
                lease_ref: "cutover-lease".into(),
                owner_session_ref: session.owner_session_ref.clone(),
                authority_epoch: DecimalId::new(session.authority_epoch).unwrap(),
                expires_at: session.expires_at,
                merchant: merchant(&intent.merchant_revision_ref),
            })
        })
    }
}

impl PaymentDriver<FinancialContext> for Provider {
    fn perform<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        namespace: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            assert_eq!(namespace, "checkout");
            assert_eq!(attempt.reservation.admission.merchant, merchant("v1"));
            self.calls
                .lock()
                .unwrap()
                .push((ctx.session.as_ref().unwrap().epoch, attempt.clone()));
            Ok(ProviderOutcome::Confirmed)
        })
    }

    fn find<'a>(
        &'a self,
        ctx: &'a FinancialContext,
        namespace: &'a str,
        attempt: &'a PaymentAttempt,
    ) -> PortFuture<'a, ProviderOutcome> {
        self.perform(ctx, namespace, attempt)
    }
}

impl CallbackVerifier<FinancialContext> for Provider {
    fn verify_charge<'a>(
        &'a self,
        _: &'a FinancialContext,
        namespace: &'a str,
        binding: &'a MerchantRevision,
        evidence: &'a ArchivedCallback,
    ) -> PortFuture<'a, VerifiedCharge> {
        Box::pin(async move {
            assert_eq!(namespace, "checkout");
            assert_eq!(binding, &merchant("v1"));
            let archive = self.archive.lock().unwrap();
            let (bytes, signature) = archive
                .get(&evidence.secure_payload_ref)
                .ok_or(ProblemCode::ReferenceUnknown)?;
            let (_, document) = verify_json(&self.verifier, signature, bytes)
                .map_err(|_| ProblemCode::AuthDenied)?;
            assert_eq!(
                document.envelope_digest("").unwrap(),
                evidence.payload_digest
            );
            let charge: VerifiedCharge = document
                .decode()
                .map_err(|_| ProblemCode::ValidationInvalid)?;
            assert_eq!(charge.provider_event_id, evidence.provider_event_id);
            Ok(charge)
        })
    }
}
