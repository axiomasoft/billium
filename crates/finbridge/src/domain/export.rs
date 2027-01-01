use billium_core::{DecimalId, ProblemCode, scan_json_strict, sha256_digest};
use serde::Deserialize;

/// Minimum allowed page size for fact stream reads.
pub const MIN_PAGE_LIMIT: u16 = 1;
/// Maximum allowed page size for fact stream reads.
pub const MAX_PAGE_LIMIT: u16 = 100;
/// Canonical schema identifier for H03 local read bounds contract.
pub const READ_BOUNDS_SCHEMA_V1: &str = "billium.accounting.read_bounds.v1";

/// Exclusive lower bound and maximum number of committed envelopes to read.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadFacts {
    /// Zero starts the stream. Positive positions are stored BIGINT cursors.
    #[serde(with = "billium_core::decimal_i64")]
    pub after_cursor: i64,
    /// Mandatory bound, from one to one hundred inclusive.
    pub limit: u16,
}

impl ReadFacts {
    /// Enforce the same bounds on both HTTP and embedded calls.
    pub fn validate(self) -> Result<Self, ProblemCode> {
        if self.after_cursor < 0 || !(MIN_PAGE_LIMIT..=MAX_PAGE_LIMIT).contains(&self.limit) {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(self)
    }
}

/// Committed canonical envelope bytes, ordered by cursor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FactPage {
    /// Last returned cursor, or the requested lower bound for an empty page.
    pub through: i64,
    /// Each element is one complete stored RFC 8785 envelope.
    pub envelopes: Vec<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvelopeCursorView {
    cursor_seq: DecimalId,
}

fn envelope_cursor(raw: &[u8]) -> Result<i64, ProblemCode> {
    let doc = scan_json_strict(raw).map_err(|_| ProblemCode::ValidationInvalid)?;
    let view: EnvelopeCursorView = doc.decode().map_err(|_| ProblemCode::ValidationInvalid)?;
    Ok(view.cursor_seq.get())
}

impl FactPage {
    /// Build a validated page from committed `(cursor_seq, envelope)` rows.
    pub fn from_rows(query: ReadFacts, rows: Vec<(i64, Vec<u8>)>) -> Result<Self, ProblemCode> {
        let query = query.validate()?;
        if rows.len() > usize::from(query.limit) {
            return Err(ProblemCode::ValidationInvalid);
        }
        let mut prev = query.after_cursor;
        let mut envelopes = Vec::with_capacity(rows.len());
        for (cursor, raw) in rows {
            if cursor <= prev || envelope_cursor(&raw)? != cursor {
                return Err(ProblemCode::ValidationInvalid);
            }
            prev = cursor;
            envelopes.push(raw);
        }
        Ok(Self {
            through: prev,
            envelopes,
        })
    }

    /// Validate page bounds, ordering, completeness, and returned `through`.
    /// Empty pages must preserve `after_cursor`.
    pub fn validate(&self, query: ReadFacts) -> Result<Vec<i64>, ProblemCode> {
        let query = query.validate()?;
        if self.envelopes.len() > usize::from(query.limit) {
            return Err(ProblemCode::ValidationInvalid);
        }
        if self.envelopes.is_empty() {
            if self.through != query.after_cursor {
                return Err(ProblemCode::ValidationInvalid);
            }
            return Ok(Vec::new());
        }
        let mut prev = query.after_cursor;
        let mut cursors = Vec::with_capacity(self.envelopes.len());
        for raw in &self.envelopes {
            let cursor = envelope_cursor(raw)?;
            if cursor <= prev {
                return Err(ProblemCode::ValidationInvalid);
            }
            prev = cursor;
            cursors.push(cursor);
        }
        if self.through != prev {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(cursors)
    }
}

/// Parse an LF-terminated NDJSON archive page, rejecting truncated final lines,
/// digest mismatches, over-limit payloads, and non-monotonic cursors.
pub fn parse_archive_ndjson(
    query: ReadFacts,
    bytes: &[u8],
    expected_sha256: Option<&str>,
) -> Result<FactPage, ProblemCode> {
    let query = query.validate()?;
    if let Some(expected) = expected_sha256
        && sha256_digest(bytes) != expected
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    if bytes.is_empty() {
        return Ok(FactPage {
            through: query.after_cursor,
            envelopes: Vec::new(),
        });
    }
    let body = bytes
        .strip_suffix(b"\n")
        .ok_or(ProblemCode::ValidationInvalid)?;
    let mut rows = Vec::new();
    for line in body.split(|b| *b == b'\n') {
        if line.is_empty() {
            return Err(ProblemCode::ValidationInvalid);
        }
        let cursor = envelope_cursor(line)?;
        rows.push((cursor, line.to_vec()));
    }
    FactPage::from_rows(query, rows)
}

/// Validate that an ACK targets an actually persisted, gap-free prefix without
/// moving the saved watermark backward.
pub fn validate_ack_prefix(
    committed_cursors: &[i64],
    current_ack: i64,
    requested: &AckFacts,
) -> Result<i64, ProblemCode> {
    if current_ack < 0 || requested.subscriber.is_empty() || requested.subscriber.len() > 200 {
        return Err(ProblemCode::ValidationInvalid);
    }
    if requested.subscriber.contains('\0') {
        return Err(ProblemCode::ValidationInvalid);
    }
    let target = requested.through.get();
    let Some(idx) = committed_cursors.iter().position(|&c| c == target) else {
        return Err(ProblemCode::ValidationInvalid);
    };
    if current_ack > 0
        && committed_cursors[0] > current_ack
        && committed_cursors[0] != current_ack + 1
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    if !committed_cursors[..=idx]
        .windows(2)
        .all(|w| w[1] == w[0] + 1)
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(current_ack.max(target))
}

/// A subscriber acknowledges this inclusive, committed position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AckFacts {
    /// Stable host-admitted subscriber identity, independent of key rotation.
    pub subscriber: String,
    /// A positive position observed by the consumer.
    pub through: DecimalId,
}

/// Highest committed position visible in the authorized seller scope.
pub struct FactWatermark;

/// Recover the accounting projection of an immutable outbox event. No writer may be active:
/// the installation's latest financial session has to be sealed or in recovery.
pub struct BackfillAccountingEvent(pub billium_core::PrefixedUlid);

/// Retained outbox events that can carry accounting facts, in the order to backfill them.
pub struct ReadExportableEvents;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_and_page_bounds() {
        for (cursor, limit, valid) in [
            ("0", 1, true),
            ("9223372036854775807", 100, true),
            ("-1", 1, false),
            ("01", 1, false),
            ("0", 0, false),
            ("0", 101, false),
        ] {
            let input = serde_json::json!({"afterCursor":cursor,"limit":limit});
            assert_eq!(
                serde_json::from_value::<ReadFacts>(input)
                    .ok()
                    .and_then(|q| q.validate().ok())
                    .is_some(),
                valid
            );
        }
    }
}
