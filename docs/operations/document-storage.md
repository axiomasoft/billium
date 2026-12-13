# Document rendering and orphan storage

The signed `documents.host.render.v1` command endpoint accepts `requestRender`,
`recordDeliveryAttempt`, and `cleanupDocumentBlob`. All commands require the
caller's write grant and the authenticated tenant, installation, seller and
environment. Cleanup input is `{ "blobRef": "blb_…", "asOf": "…Z" }`;
`asOf` cannot exceed the server clock. The result is `{ "blobRef": "blb_…", "deleted": true|false }`.

Render coordinates optionally include `assetRefs` and `retentionPinnedUntil`.
Only local `asset://` resources without traversal, percent escapes or backslashes
are allowed, including resources reported by the renderer. Renderer diagnostics
are untrusted: keys are retained but all values are replaced with `[REDACTED]`.
No temporary storage URL is persisted. Storage must enforce the explicit UTC
`expiresAt` carried by `document.readGrant`, not merely include it in a URL.

An issued document serializes render revisions per template name and locale.
A late output cannot replace a newer request. Its durable object becomes orphaned;
already attached historical output remains readable. Upload reservation precedes
storage egress, including responses lost after the object was written. Superseding
an incomplete request makes that reservation eligible for orphan cleanup.
Void/reissue also orphans unfinished uploads atomically; a reservation arriving
after replacement never starts a new storage upload.

Cleanup retains attached objects and objects pinned beyond `asOf`. It commits a
`deleting` fence before external I/O. False responses or transport errors leave
that fence intact; retry the command after recovery. A confirmed deletion commits
the `deleted` state, command receipt and outbox event together. Storage calls run
outside database transactions. A subsequent render retry cannot attach either a
deleting or deleted object.

The storage SPI implements signed operation `document.deleteOrphan`, binding
`storage`, with `{ "blob": <StoredBlob> }`. Both `Idempotency-Key` and the signed
`idempotencyKey` equal `blob.blobRef`. Return the signed result object
`{ "deleted": true }` only after deletion or when already absent; return
`{ "deleted": false }` when deletion needs retry. Retain an irreversible tombstone
for this scoped blob identity: subsequent or in-flight `document.store` calls
must not recreate it. This storage-side fence closes the external late-write race
that a database transaction alone cannot fence. Older storage adapters remain
compatible for rendering and grants; cleanup fails closed until this operation
is implemented. The Laravel driver only forwards these typed signed messages.
