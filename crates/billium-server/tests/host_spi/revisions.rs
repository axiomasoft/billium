use serde_json::{Value, json};

use super::{Client, DIGEST, DOCUMENT};

pub(super) async fn verify(client: &Client) {
    let profile = "dpr_00000000000000000000000002";
    client.accept("legal-document", "revision-profile", "registerProfile", json!({
        "profileRef":profile, "version":"1", "legalEntityRevision":"1",
        "supportedTypes":["invoice","correction","act","upd"], "sellerSnapshot":{"legalName":"Seller"},
    })).await;
    for (index, kind, operation) in [
        (1, "correction", "issuePositiveCorrection"),
        (2, "act", "issueClosingDocument"),
        (3, "upd", "issueClosingDocument"),
        (4, "invoice", "voidAndReissue"),
    ] {
        let series = format!("ser_{:026}", index + 10);
        let finalization = format!("fin_{:026}", index + 10);
        client.accept("legal-document", &format!("series-{kind}"), "createSeries", json!({
            "seriesRef":series,"documentType":kind,"periodKey":"2026","periodPolicy":"yearly","timezone":"UTC",
            "prefix":kind.to_uppercase(),"padding":6,"legalEntityRevision":"1",
        })).await;
        let (economic_ref, obligation_ref, net, tax, gross) = match kind {
            "correction" => ("positive-http", "positive-http", "1000", "200", "1200"),
            "invoice" => (
                "inv-char-issue",
                "obl_01J00000000000000000000001",
                "10000",
                "2000",
                "12000",
            ),
            _ => (
                DOCUMENT,
                "obl_01J00000000000000000000001",
                "10000",
                "2000",
                "12000",
            ),
        };
        let approval = client.accept("legal-document", &format!("approve-{kind}"), "approveFinalization", json!({
            "finalizationRef":finalization,"documentType":kind,"economicRef":economic_ref,"basisRevision":"2","basisDigest":DIGEST,
            "profileRef":profile,"profileVersion":"1","buyerSnapshot":{"legalName":"Corrected buyer"},"termsSnapshot":{},
            "taxSnapshot":{"evidenceRef":"approved-tax"},"roundingMode":"HALF_UP",
            "lines":[{"obligationRef":obligation_ref,"net":{"minor":net,"currency":"RUB"},"tax":{"minor":tax,"currency":"RUB"}}],
        })).await;
        let document = json!({
            "legalDocumentRef":format!("doc_{:026}", index + 10),
            "documentRevision":if kind == "invoice" { "2" } else { "1" },
            "finalizationRef":finalization,"approvedSnapshotDigest":approval["approvedSnapshotDigest"],
            "seriesRef":series,"periodKey":"2026",
        });
        let input: Value = match kind {
            "correction" => json!({
                "document":document,"originalLegalDocumentRef":DOCUMENT,
                "obligation":{"billingAccountRef":"account-1","obligationRef":obligation_ref,"basisRef":"positive-http-basis",
                    "customerRef":"buyer-1","componentRef":"item","money":{"minor":gross,"currency":"RUB"},"termsDigest":DIGEST},
            }),
            "invoice" => {
                json!({"document":document,"originalLegalDocumentRef":DOCUMENT,"reason":"Correct buyer"})
            }
            _ => json!({"document":document,"linkedInvoiceRef":DOCUMENT,"documentType":kind}),
        };
        let key = format!("issue-{kind}");
        let result = client
            .accept("legal-document", &key, operation, input.clone())
            .await;
        assert_eq!(result["total"]["minor"], gross);
        assert_eq!(result["documentType"], kind);
        assert_eq!(result["originalLegalDocumentRef"], DOCUMENT);
        assert_eq!(
            result,
            client
                .accept("legal-document", &key, operation, input)
                .await
        );
    }
}
