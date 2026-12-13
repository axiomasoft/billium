use std::error::Error;

use billium_core::{DecimalId, Money, UtcTimestamp};
use billium_documents::{
    DocumentLine, DocumentProfile, DocumentSeries, DocumentType, IssueClosingDocument,
    IssuePositiveDocumentCorrection, LegalDocument, LegalDocumentStatus, ReadLegalDocument,
    SeriesPeriodPolicy, VoidAndReissueLegalDocument,
};
use billium_ledger::RecordObligation;
use billium_platform::JsonObject;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{FinancialContext, PgDocuments, PgStore};
use serde_json::json;

pub(super) async fn verify(
    store: &PgStore,
    restart: &PgStore,
    ctx: &FinancialContext,
    at: UtcTimestamp,
    original: &LegalDocument,
) -> Result<(), Box<dyn Error>> {
    let docs = PgDocuments::new(store.clone());
    let profile = DocumentProfile {
        profile_ref: super::entity("dpr", 1)?,
        version: DecimalId::new(2)?,
        legal_entity_revision: DecimalId::new(1)?,
        supported_types: vec![
            DocumentType::Invoice,
            DocumentType::Correction,
            DocumentType::Act,
            DocumentType::Upd,
        ],
        seller_snapshot: JsonObject::encode(&json!({"legalName":"Seller"}))?,
    };
    super::accepted(
        &docs
            .dispatch(ctx, "profile-revisions", super::command(2000, at, profile)?)
            .await
            .map_err(|p| p.title)?,
    )?;
    for (number, document_type, prefix) in [
        (3, DocumentType::Correction, "CORR"),
        (4, DocumentType::Act, "ACT"),
        (5, DocumentType::Upd, "UPD"),
    ] {
        let series = DocumentSeries {
            series_ref: super::entity("ser", number)?,
            document_type,
            period_key: "2026".into(),
            period_policy: SeriesPeriodPolicy::Yearly,
            timezone: "UTC".into(),
            prefix: prefix.into(),
            padding: 6,
            legal_entity_revision: DecimalId::new(1)?,
        };
        super::accepted(
            &docs
                .dispatch(
                    ctx,
                    &format!("series-{prefix}"),
                    super::command(2000 + number, at, series)?,
                )
                .await
                .map_err(|p| p.title)?,
        )?;
    }
    let currency = original.total.currency;
    let mut positive = super::approved_snapshot(
        2010,
        DocumentType::Correction,
        "positive-obligation".into(),
        DocumentLine {
            rounding_mode: None,
            obligation_ref: "positive-obligation".into(),
            net: Money::new(1000, currency),
            tax: Money::new(200, currency),
        },
    )?;
    positive.profile_version = DecimalId::new(2)?;
    let document = super::approve(&docs, ctx, at, 2010, positive, 3).await?;
    let input = IssuePositiveDocumentCorrection {
        document,
        original_legal_document_ref: original.legal_document_ref.clone(),
        obligation: RecordObligation {
            billing_account_ref: super::ACCOUNT.into(),
            obligation_ref: "positive-obligation".into(),
            basis_ref: "positive-basis".into(),
            customer_ref: "buyer-1".into(),
            component_ref: "item".into(),
            money: Money::new(1200, currency),
            terms_digest: format!("sha256:{}", "a".repeat(64)),
            price_version_ref: None,
            tax_snapshot_ref: None,
            due_policy: None,
        },
    };
    let result = docs
        .dispatch(ctx, "positive", super::command(2011, at, input)?)
        .await
        .map_err(|p| p.title)?;
    let positive: LegalDocument = super::accepted(&result)?.decode()?;
    assert_eq!(positive.total.minor, 1200);
    assert_eq!(positive.number.legal_number, "CORR-2026-000001");
    assert_eq!(
        positive.original_legal_document_ref.as_ref(),
        Some(&original.legal_document_ref)
    );
    let mut tx = store.begin_read(&ctx.scope).await?;
    let amounts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT obligation_ref,amount_due_minor FROM billium_obligation
         WHERE obligation_ref IN ('obligation-1','positive-obligation') ORDER BY obligation_ref",
    )
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(
        amounts,
        vec![
            ("obligation-1".into(), 12000),
            ("positive-obligation".into(), 1200)
        ]
    );
    for (number, kind, prefix) in [(4, DocumentType::Act, "ACT"), (5, DocumentType::Upd, "UPD")] {
        let identifier = 2020 + number;
        let mut basis = super::approved_snapshot(
            identifier,
            kind,
            original.legal_document_ref.to_string(),
            DocumentLine {
                rounding_mode: None,
                obligation_ref: "obligation-1".into(),
                net: original.subtotal,
                tax: original.tax,
            },
        )?;
        basis.profile_version = DecimalId::new(2)?;
        let document = super::approve(&docs, ctx, at, identifier, basis, number).await?;
        let result = docs
            .dispatch(
                ctx,
                &format!("closing-{prefix}"),
                super::command(
                    identifier + 10,
                    at,
                    IssueClosingDocument {
                        document_type: kind,
                        linked_invoice_ref: original.legal_document_ref.clone(),
                        document,
                    },
                )?,
            )
            .await
            .map_err(|p| p.title)?;
        let closed: LegalDocument = super::accepted(&result)?.decode()?;
        assert_eq!(closed.document_type, kind);
        assert_eq!(closed.economic_ref, original.legal_document_ref.to_string());
        assert_eq!(closed.number.legal_number, format!("{prefix}-2026-000001"));
    }
    let mut basis = super::approved_snapshot(
        2050,
        DocumentType::Invoice,
        original.economic_ref.clone(),
        DocumentLine {
            rounding_mode: None,
            obligation_ref: "obligation-1".into(),
            net: original.subtotal,
            tax: original.tax,
        },
    )?;
    basis.profile_version = DecimalId::new(2)?;
    basis.basis_revision = DecimalId::new(2)?;
    basis.buyer_snapshot = JsonObject::encode(&json!({"legalName":"Corrected buyer"}))?;
    let mut document = super::approve(&docs, ctx, at, 2050, basis, 1).await?;
    document.document_revision = DecimalId::new(2)?;
    let input = VoidAndReissueLegalDocument {
        original_legal_document_ref: original.legal_document_ref.clone(),
        document,
        reason: "Buyer legal name corrected".into(),
    };
    let bytes = serde_json::to_vec(&input)?;
    let result = docs
        .dispatch(ctx, "reissue", super::command(2051, at, input)?)
        .await
        .map_err(|p| p.title)?;
    let replacement: LegalDocument = super::accepted(&result)?.decode()?;
    assert_eq!(replacement.total, original.total);
    assert_eq!(replacement.document_revision.get(), 2);
    assert_ne!(
        replacement.number.legal_number,
        original.number.legal_number
    );
    billium_testkit::TestPg19::shared()?.restart()?;
    let recovered = PgDocuments::new(restart.clone());
    let voided = recovered
        .execute(
            &ctx.scope,
            ReadLegalDocument(original.legal_document_ref.clone()),
        )
        .await
        .map_err(|p| p.title)?
        .ok_or("missing original")?;
    assert_eq!(voided.status, LegalDocumentStatus::Voided);
    assert_eq!(voided.total, original.total);
    assert_eq!(voided.number, original.number);
    let input: VoidAndReissueLegalDocument = serde_json::from_slice(&bytes)?;
    let replay = recovered
        .dispatch(ctx, "reissue", super::command(2052, at, input)?)
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        super::accepted(&replay)?.decode::<LegalDocument>()?,
        replacement
    );
    let input: VoidAndReissueLegalDocument = serde_json::from_slice(&bytes)?;
    let duplicate = recovered
        .dispatch(ctx, "reissue-duplicate", super::command(2053, at, input)?)
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        super::accepted(&duplicate).err(),
        Some(billium_core::ProblemCode::InvoiceFrozen)
    );
    Ok(())
}
