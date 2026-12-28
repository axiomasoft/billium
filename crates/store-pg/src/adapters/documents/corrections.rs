use billium_core::{PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_documents::{
    DocumentFinalization, DocumentType, IssueClosingDocument, IssuePositiveDocumentCorrection,
    LegalDocument, LegalDocumentStatus, VoidAndReissueLegalDocument,
};
use billium_platform::{AppliedCommand, FinancialCommand};

use super::{
    DocumentMutation, accepted, decode,
    issue::{issue, load_basis, load_document},
};
use crate::{
    TenantTx,
    adapters::{receipt::unavailable, receivables::write_linked_ledger},
};

pub(super) async fn issued_invoice(
    tx: &mut TenantTx,
    reference: &PrefixedUlid,
) -> Result<LegalDocument, ProblemCode> {
    let locked: Option<String> =
        sqlx::query_scalar("SELECT id FROM billium_document_legal WHERE id=$1 FOR UPDATE")
            .bind(reference.as_str())
            .fetch_optional(tx.conn())
            .await
            .map_err(unavailable)?;
    if locked.is_none() {
        return Err(ProblemCode::ReferenceUnknown);
    }
    let original = load_document(tx, reference)
        .await?
        .ok_or(ProblemCode::ReferenceUnknown)?;
    if original.document_type != DocumentType::Invoice
        || original.status != LegalDocumentStatus::Issued
    {
        return Err(ProblemCode::InvoiceFrozen);
    }
    Ok(original)
}

pub(super) async fn snapshot(
    tx: &mut TenantTx,
    document: &LegalDocument,
) -> Result<DocumentFinalization, ProblemCode> {
    let body: String =
        sqlx::query_scalar("SELECT body FROM billium_document_finalization WHERE id=$1")
            .bind(document.finalization_ref.as_str())
            .fetch_one(tx.conn())
            .await
            .map_err(unavailable)?;
    decode(&body)
}

impl DocumentMutation for IssuePositiveDocumentCorrection {
    const KIND: &'static str = "documents.correction.positive.v1";

    async fn apply(
        self,
        tx: &mut TenantTx,
        command: &FinancialCommand,
        at: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        let basis = load_basis(
            tx,
            &self.document,
            DocumentType::Correction,
            &self.obligation.obligation_ref,
        )
        .await?;
        if basis.snapshot.lines.len() != 1
            || basis.snapshot.lines[0].obligation_ref != self.obligation.obligation_ref
            || basis.totals.total() != self.obligation.money
            || self.obligation.money.minor <= 0
        {
            return Err(ProblemCode::InvoiceFrozen);
        }
        let ledger = write_linked_ledger(tx, command, &self.obligation, at).await?;
        let original = issued_invoice(tx, &self.original_legal_document_ref).await?;
        if original.total.currency != self.obligation.money.currency {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        let same_owner: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM billium_invoice
             WHERE invoice_ref=$1 AND billing_account_ref=$2 AND customer_ref=$3)",
        )
        .bind(&original.economic_ref)
        .bind(&self.obligation.billing_account_ref)
        .bind(&self.obligation.customer_ref)
        .fetch_one(tx.conn())
        .await
        .map_err(unavailable)?;
        if !same_owner {
            return Err(ProblemCode::ReferenceUnknown);
        }
        issue(
            tx,
            command,
            at,
            self.document,
            basis,
            Some(self.original_legal_document_ref),
            ledger,
        )
        .await
    }
}

impl DocumentMutation for VoidAndReissueLegalDocument {
    const KIND: &'static str = "documents.correction.void_reissue.v1";

    async fn apply(
        self,
        tx: &mut TenantTx,
        command: &FinancialCommand,
        at: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        if self.reason.is_empty()
            || self.reason.len() > 1000
            || self.reason.chars().any(char::is_control)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        let original = issued_invoice(tx, &self.original_legal_document_ref).await?;
        let basis = load_basis(
            tx,
            &self.document,
            DocumentType::Invoice,
            &original.economic_ref,
        )
        .await?;
        let frozen = snapshot(tx, &original).await?;
        if original.document_revision.get().checked_add(1)
            != Some(self.document.document_revision.get())
            || basis.snapshot.lines != frozen.lines
            || basis.snapshot.rounding_mode != frozen.rounding_mode
            || basis.snapshot.basis_revision.get() <= frozen.basis_revision.get()
        {
            return Err(ProblemCode::InvoiceFrozen);
        }
        let replacement = self.document.legal_document_ref.clone();
        let applied = issue(
            tx,
            command,
            at,
            self.document,
            basis,
            Some(self.original_legal_document_ref.clone()),
            accepted("documents.replacement", &original)?,
        )
        .await?;
        sqlx::query(
            "INSERT INTO billium_document_replacement (original_id,replacement_id,reason,recorded_at)
             VALUES ($1,$2,$3,$4::text::timestamptz)",
        )
        .bind(self.original_legal_document_ref.as_str())
        .bind(replacement.as_str())
        .bind(self.reason)
        .bind(at.to_string())
        .execute(tx.conn()).await.map_err(unavailable)?;
        sqlx::query(
            "UPDATE billium_document_storage storage SET status='orphaned'
             FROM billium_document_render_request request
             WHERE storage.request_id=request.id AND request.document_id=$1
             AND storage.status IN ('uploading','uploaded')",
        )
        .bind(self.original_legal_document_ref.as_str())
        .execute(tx.conn())
        .await
        .map_err(unavailable)?;
        Ok(applied)
    }
}

impl DocumentMutation for IssueClosingDocument {
    const KIND: &'static str = "documents.closing.issue.v1";

    async fn apply(
        self,
        tx: &mut TenantTx,
        command: &FinancialCommand,
        at: UtcTimestamp,
    ) -> Result<AppliedCommand, ProblemCode> {
        if !matches!(self.document_type, DocumentType::Act | DocumentType::Upd) {
            return Err(ProblemCode::ValidationInvalid);
        }
        let original = issued_invoice(tx, &self.linked_invoice_ref).await?;
        let basis = load_basis(
            tx,
            &self.document,
            self.document_type,
            self.linked_invoice_ref.as_str(),
        )
        .await?;
        if basis.totals.total().currency != original.total.currency {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        issue(
            tx,
            command,
            at,
            self.document,
            basis,
            Some(self.linked_invoice_ref),
            accepted("documents.closing", &original)?,
        )
        .await
    }
}
