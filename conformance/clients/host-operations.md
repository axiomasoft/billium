# Migrating host-only calls from PHP Billium

The source is Billium revision a3910f4. The PHP manifests under packages/*/resources/contracts and packages/core/modules/*/resources/contracts enumerate library DTOs and SPI alongside application calls.

## Access and retry

Enable the required grant under host_operations in BILLIUM_HOST_CONFIG. The commercial, receivables and documents grants default to false. The configured key authenticates one tenant, installation, seller and environment. Use operator-specific verification keys for module lifecycle. Export the [host OpenAPI](../../contracts/openapi/host-operations.json) using billium-server --host-openapi. Rendering uses the [embedded document contract](../../contracts/openapi/documents.yaml).

Send a signed JSON POST to /billium/v1/sellers/{sellerRef}/ followed by the appropriate suffix. In the body include schema, installationRef, environment and sellerRef. Sign [billium.http.request.v1](../../docs/operations/server.md#single-seller-request-signatures) with the digest of the complete JCS body and verify the server signature on the response. Place operation and input inside command or query as indicated below. On commands, include commandKey in the envelope. If supplied, Idempotency-Key must match commandKey. After a timeout resend the same scoped command, input and key with a fresh nonce, expiry and signature. The signed billium.host.receipt.v1 returns receiptRef, receiptClass, replayed and the result. Queries omit the key.

| Suffix and request schema | Authority | Result |
| --- | --- | --- |
| commercial-commands, commercial.command.v1 | commercial seller | Publication, rating, revision, occurrence, correction or sponsored booking receipt |
| commercial-queries, commercial.query.v1 | commercial seller | commercial.result.v1 containing price, quote, replay, occurrence and amendments, correction history or booking |
| receivable-commands, ledger.receivable.command.v1 | receivables seller and adopted financial session | Ledger receipt |
| legal-document-commands, documents.legal.command.v1 | documents seller and adopted financial session | Registration, approved basis or issuance receipt |
| legal-document-queries, documents.legal.query.v1 | documents seller | documents.legal.result.v1 containing issued document or number journal |
| document-commands, documents.command.v1 | Embedded document principal and adopted financial session | Ready artifact or queued delivery |
| queries, billium.query.v1 | Embedded document principal for readRender | documents.render.read.v1 containing the scoped temporary URL |
| module-transitions, platform.module.transition.v1 | Embedded installation operator | Receipt with the complete transition journal |
| module-queries, platform.module.query.v1 | Embedded installation operator | platform.module.result.v1 containing state and generation, or the preview |
| collection-commands, collection.host.command.v1 | Configured collection SPI principal | Consent, dunning, recurring-owner or reminder receipt |
| collection-queries, collection.host.query.v1 | Collection SPI principal with manage=true | collection.host.result.v1 with case, optional reminder step and active charge authorization |

## Collection and recurring charges

Configure `host_spi.collection` with the execution namespace, management privilege, signed consent-authority endpoint and signed notification endpoint. The payment namespace must match. Embedded hosts install `HostSpi.collection` with `PgCollection`, `PgDunning` and the authenticated `ExecutionContext`; use the same live consent guard for dunning admission and payment egress.

Commands use `{"operation":"consent","input":{"action":"bind|revoke|authorize","input":{...}}}` or `{"operation":"dunning","input":{"action":"register_policy|open_case|migrate_policy|intervene|register_owner|authorize_charge|reconcile_charge|evaluate_signals","input":{...}}}`. Each action name is one enum value, not the combined alternatives shown here. Inputs are the corresponding typed `billium-collection` commands. Query directly with `{"caseRef":"dnc_...","stepNo":1}` inside `query`. Send `{"operation":"runReminder","input":{"caseRef":"dnc_..."}}` to run a due notification through the configured transport.

Register an active recurring owner with agreement/component references, owner reference, decimal-string revision and generation, and mode `billium_scheduler` or `provider_autonomous_subscription`. Revisions advance consecutively; changing the owner or reactivating a retired owner requires a newer generation. Saved-method cases pin the exact `ConsentKey` and owner snapshot in `collection`. Billium scheduling refuses autonomous provider ownership and stale or retired generations, including at payment egress.

A notification policy step retains its existing `delaySeconds`, `templateRef`, `templateRevision` and `channel` fields. A charge step uses `delaySeconds` and `charge: {maxBusinessDeclines, retryableDeclines, backoffMultiplierBps, maxBackoffSeconds, jitterMaxSeconds}`. Omitted jitter defaults to zero. The next step uses the donor's integer-floor basis-point backoff, plus deterministic SHA-256 jitter over the case, completed authorization identity and UTC-microsecond outcome-processing time. Both are capped by the next step's maximum and the original recovery horizon; receipt replay never resamples.

Call `authorize_charge` with `caseRef` and decimal-string `expectedRevision`. Its receipt contains a `CollectionAuthorization`; feed its exact `intent` to execution `reserve`, then dispatch the returned reservation as `execute`. Recover this authorization through the collection query after a restart. Unknown execution effects retain the pending authorization and prohibit another charge. After a definitive result, `reconcile_charge` takes the case revision and `declineCategory` for a persisted decline, or null for a confirmed charge. The decline classification is supplied by the authenticated management principal; execution independently proves that the operation was declined. A renewal success signal requires both a confirmed execution result and zero actual ledger outstanding balance.

Classification is intentionally host-specific: donor `CollectionRecoveryWorker::project` at `a3910f4` calls an optional host `Closure(MaterialSnapshot): ?DeclineCategory` and parks when classification is absent. Rust likewise never invents a decline category from a generic refusal. Scheduling these signed operations belongs to the host's job runner; execution's persisted attempts remain the sole provider-effect/recovery owner. No alternative payment engine or timer is required to complete the collection protocol.

`evaluate_signals` takes `caseRef` and `asOf`. Policy `graceSignalAfterSeconds` and `readOnlySignalAfterSeconds` are measured from case opening and deduplicated per policy version. Signals and renewal outcomes are advisory: `signalOnly=true`, `hostResourceMutationPermitted=false`. They never change host access or licensing state. Notification transport acknowledgements never settle debt.

## Commercial calls

Tax-policy publication is a host-approved billing authority, not a tax-rule engine. Send `publishTaxPolicy` with `{expectedRevision, policy:{policyRef,policyVersion,effectiveFrom,effectiveTo}}`; dates are ISO business dates, the end is inclusive and may be null. First publication omits `expectedRevision`; later editions require the current decimal-string revision. `readTaxPolicy` takes the policy reference string and returns `{pin:{policyRef,revision,digest},policy}`. Editions are immutable; unchanged publication is idempotent and only new heads emit publication events.

**Replacement-tax compatibility:** `correctOccurrenceUsage` with a replacement `tax` now requires the current `taxPolicy` pin from that query. Its selected `tax.effectiveDate` must fall within the policy interval, and jurisdiction/tax code must match the original billing treatment. Missing, stale, expired or unknown authority fails before financial booking. Corrections retaining their original tax omit both fields and retain their existing contract. Applied corrections retain the exact policy pin; historical receipt replay remains valid after a new policy is published.

| PHP source call | HTTP operation, input and migration |
| --- | --- |
| PriceVersionStore::publish/find | publishPrice with PriceVersion. Read it with readPrice and PriceKey (priceRef and decimal-string version). |
| RatingQuoter::quote | quotePrice with {key, input}. The inner input takes optional exact decimal quantity and commitmentBasis. The result includes the exact amount and rounded subtotal. |
| RatingBooking::book and RatingQueries::replay | bookRating with BookRatingInput. Pass the returned run reference as the string input to replayRating. |
| AgreementRevisionCommit::preview/commit and OccurrenceService::applyScheduleRevision | quotePeriod with {terms, ordinal}. Carry its digest and ordinal into applyScheduleRevision (ApplyScheduleRevision), together with the expected prior revision when replacing one. |
| OccurrenceService::ensureOccurrence/ensureBillingOccurrence and RatingBooking::prepareObligation | ensureOccurrence with EnsureOccurrence. Pass the schedule and pinned revision, period ordinal and approved tax and rating inputs. The command books the occurrence and its billing result atomically. |
| RatingCorrection::prepare/apply for late usage | correctOccurrenceUsage with CorrectOccurrenceUsage. First read readOccurrenceCorrections with the parent occurrence reference, then supply the expected basis and replacement usage revision. |
| ScheduleQueries::occurrence/correctionHead | readOccurrence and readOccurrenceCorrections with the occurrence reference as a string. |
| Sponsored base and customer add-on | bookSponsoredSlot with BookSponsoredSlot books both bill-to legs atomically. Pass the returned ULID to readSponsoredSlot. |

The operation inputs are the existing types from billium-rating and billium-schedule. Resolve attribution and tax evidence through the owning ports before sending inputs that require frozen evidence.

## Receivables and documents

| PHP source call | HTTP operation, input and migration |
| --- | --- |
| Ledger::recordObligation/adjustObligation/createInvoice/declareSettlementIntent/allocate/reverseAllocation/markUncollectible/recordCustomerCredit | The same camelCase operation on receivable-commands takes the corresponding billium-ledger input. Use string minor units for monetary inputs. |
| Ledger::issueInvoice/issueCreditNote for ledger-only issuance | issueInvoice or issueCreditNote with IssueInvoice or IssueCreditNote. Where numbering is required, use the atomic legal issuance operation below. |
| LedgerIssuePolicy::issue, LegalDocumentIssuer::issueInvoiceDocument and DocumentCorrectionService::issueCreditNote with numbering | issueInvoiceDocument with IssueInvoiceDocument, or issueDocumentCreditNote with IssueDocumentCreditNote. Each atomically joins numbering and its ledger mutation. |
| DocumentProfileRegistry::register and DocumentSeriesRegistry::createSeries | registerProfile with DocumentProfile and createSeries with DocumentSeries. The receipts identify the profile version or series period. |
| DocumentFinalizationService::finalizeWithTaxPort and staged finalization | Resolve tax through the owning port, then send approveFinalization with a complete DocumentFinalization. Use the resulting approvedSnapshotDigest in legal issuance. |
| LegalDocumentQueries::find/numberJournal | readLegalDocument with the document ULID as a string, or readNumberJournal with {seriesRef, periodKey}. Keep the native document reference returned by issuance. |
| DocumentCorrectionService::recordWriteOff for its ledger effect | recordWriteOff with RecordWriteOff. |
| No donor operation: restore written-off debt by hand | reverseWriteOff with ReverseWriteOff. allocate and issueCreditNote restore the part they settle themselves, except on an uncollectible invoice, where this command must come first. |
| DocumentCorrectionService::issuePositiveCorrection | issuePositiveCorrection with IssuePositiveDocumentCorrection creates a new obligation and its numbered correction in one transaction. The original invoice remains unchanged. |
| DocumentCorrectionService::voidAndReissue | voidAndReissue with VoidAndReissueLegalDocument requires the original exact economic lines and the next document revision. The new approved buyer/terms snapshot receives a fresh number; reads project the old document as voided. |
| LegalDocumentIssuer::issueClosingDocument | issueClosingDocument with IssueClosingDocument accepts act/upd; its approved finalization economicRef must be the linked issued invoice's native document reference. This does not produce tax-authority XML. |
| PartialCreditAllocator::allocateLine | issueDocumentCreditNote requires an explicit `taxTreatment`. With `original_rate` it checks each approved credit against the remaining original line net/tax. It uses the frozen line roundingMode when present, otherwise the finalization's explicit roundingMode; the last partial credit receives the exact remainder. approved_current_rate accepts a separately approved current-policy tax snapshot. |
| DocumentRenderService::requestRender/executeRender/attachRenderResult | Pass requestRender with RequestRender to router_with_documents. It sequences request admission, the host SPI and attachment. For this existing endpoint put idempotencyKey in the body and omit the idempotency header. |
| TrackableDocumentDelivery::recordAttempt | Send recordDeliveryAttempt to that same endpoint with renderRequestRef. The embedded delivery SPI configures the channel. |
| TrackableDocumentDelivery::transition | Send recordDeliveryTransition to legal-document-commands with attemptRef, status, optional externalEnvelopeId, signedAt (required for signed), and rejectionReason. Read the immutable queued/sent/delivered/signed/rejected/failed history using readDeliveryHistory with {attemptRef} on legal-document-queries. Envelope identity cannot change; replay does not add another state. |
| DocumentRenderService::readRender/dispatchReadRenderQuery | POST the [render query](read-render.json) with the issued `documentRef`, `templateId` and `locale`. Optional `ttlSeconds` is a decimal string from `"1"` to `"900"`, defaulting to `"300"`. Read result.blobRef, outputDigest, contentType, byteSize, temporaryUrl and expiresAt. The response specifies Cache-Control no-store. |

Use PgDocumentRendering with the embedded host's renderer, scoped storage, delivery and tax adapters. The fixture follows the request in the pinned DocumentRenderTest::test_read_render_auth_ttl_expiry_query_and_disabled_renderer_history_read. Retain the document reference from issuance or resolve a migrated opaque alias to its native ULID before transport.

Laravel hosts can resolve `Billium\Laravel\LedgerClient` through package discovery. Replace `LedgerIssuePolicy::issue` or `LegalDocumentIssuer::issueInvoiceDocument` with `issueInvoiceDocument($commandKey, IssueInvoiceDocument $issue)` for a numbered invoice over an approved basis. Replace `LegalDocumentQueries::find` with `readLegalDocument($legalDocumentRef)`; the DTO follows the Rust result and carries its native reference, string revisions, exact minor-unit totals and UTC issuance time. Use the existing HTTP operations above for draft preparation, credit notes and the number journal. [Laravel installation and smoke](../../php/laravel/README.md)

## Module lifecycle

Mount billium_api::module_lifecycle_routes on an operator listener. Pass an operator-only verification key map, an authenticated actor identity and the owning modules' transactional ModuleTransitionEvidence implementation. The grant covers the tenant and installation, including all its modules. The seller URL and body still identify the preconfigured principal.

| PHP source call | Migration |
| --- | --- |
| ModuleStateReader::read | Query {"operation":"read","input":"documents"} for state and decimal-string generation. |
| ModuleTransitionPlanner::previewTransition/previewUninstall | Query preview with {moduleId,target,evidenceRef}. Omit target for an uninstall preview. Review blockers, cascade and stillServed. |
| Installation::transitionModule | Put {moduleId,target,expectedGeneration,evidenceRef,reason,cascadeModules} directly in command. Use the prior state generation and reviewed cascade. PostgreSQL rechecks generation and evidence inside the transaction. |
| Installation session custody and authority handoff | The embedded host provisions and supplies its adopted session and authority. Existing recovery and handoff tooling retains ownership of those operations. |

Export the [seller HTTP contract](../../contracts/openapi/seller-http.json) with `billium-server --openapi`. For a single seller, read `GET /billium/v1/capabilities/v2` to discover the enabled operations. When the usage port is installed, send `usage.fact.v2` with its idempotency key to `POST /billium/v1/sellers/{sellerRef}/usage/facts/v2`. Fiscal host calls use [the fiscal router](../../contracts/openapi/fiscal.yaml).

## Pending release parity

The live Rust adapters cover approved immutable issuance. PHP also exposes closing documents, display metadata updates, void/reissue, positive legal correction, draft revision, delivery transitions and orphan cleanup. The ledger write-off route covers the ledger effect. PHP schedule cancellation, materialize-next and specialized contract lookups lack equivalent scoped adapters at the base SHA. Match any production uses of these calls against the owning implementations and PHP fixtures during the release parity audit. Clients that deserialize the entire PHP ReadRenderResult DTO need compatibility for its documentRevision, renderRevision and integer byteSize fields.
