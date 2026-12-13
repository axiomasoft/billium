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
