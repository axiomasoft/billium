use billium_core::PrefixedUlid;
use billium_ledger::RecordObligation;
use serde::{Deserialize, Serialize};

use crate::{DocumentType, IssueLegalDocument};

/// Create a new receivable and its positive correction document atomically.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssuePositiveDocumentCorrection {
    /// Numbering and approved correction basis.
    pub document: IssueLegalDocument,
    /// Original issued invoice document.
    pub original_legal_document_ref: PrefixedUlid,
    /// New obligation whose amount equals the approved correction gross.
    pub obligation: RecordObligation,
}

/// Replace document presentation while conserving its frozen economics.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VoidAndReissueLegalDocument {
    /// Original invoice document to replace.
    pub original_legal_document_ref: PrefixedUlid,
    /// Approved replacement basis, new identity and new legal number.
    pub document: IssueLegalDocument,
    /// Reason retained with the immutable replacement record.
    pub reason: String,
}

/// Issue an act or billing UPD linked to an issued invoice.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssueClosingDocument {
    /// Act or UPD, without FNS-specific formatting or accounting rules.
    pub document_type: DocumentType,
    /// Issued invoice used as the approved basis economic reference.
    pub linked_invoice_ref: PrefixedUlid,
    /// Approved closing basis and numbering coordinates.
    pub document: IssueLegalDocument,
}

/// Link and number a single legal credit note document for an already-credited
/// E52e `ReallocationMode::CreditNote` refund receipt without decrementing debt again.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssueRefundCreditNoteDocument {
    /// Whether to conserve the original tax or use a newly approved host snapshot.
    pub tax_treatment: crate::DocumentCreditTaxTreatment,
    /// Approved legal issue coordinates and finalization snapshot.
    pub document: IssueLegalDocument,
    /// Original legal invoice issued by the same seller.
    pub original_legal_document_ref: PrefixedUlid,
    /// Accepted E52e `ReallocationMode::CreditNote` receipt reference (`reallocation:...`).
    pub reallocation_receipt_ref: String,
}
