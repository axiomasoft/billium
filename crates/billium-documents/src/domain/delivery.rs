use billium_core::{DecimalId, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

/// Delivery states shared with the host's document channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentDeliveryStatus {
    /// Attempt committed for relay.
    Queued,
    /// Channel accepted the document.
    Sent,
    /// Recipient received the document.
    Delivered,
    /// Recipient signed the external envelope.
    Signed,
    /// Recipient rejected the external envelope.
    Rejected,
    /// Channel permanently failed this attempt.
    Failed,
}

impl DocumentDeliveryStatus {
    /// Whether a callback repeats an already passed state.
    pub fn already_passed(self, next: Self) -> bool {
        self == next
            || match self {
                Self::Queued => false,
                Self::Sent => next == Self::Queued,
                Self::Delivered => matches!(next, Self::Queued | Self::Sent),
                Self::Signed | Self::Rejected | Self::Failed => {
                    matches!(next, Self::Queued | Self::Sent | Self::Delivered)
                }
            }
    }

    /// Donor transition graph, including terminal outcomes.
    pub fn can_advance_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Queued, Self::Sent | Self::Failed)
                | (Self::Sent, Self::Delivered | Self::Failed)
                | (
                    Self::Delivered,
                    Self::Signed | Self::Rejected | Self::Failed
                )
        )
    }
}

/// Callback from an authenticated document channel.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentDeliveryTransition {
    /// Attempt returned by queueing the delivery.
    pub attempt_ref: PrefixedUlid,
    /// New observed state.
    pub status: DocumentDeliveryStatus,
    /// Immutable external envelope identity, when known.
    pub external_envelope_id: Option<String>,
    /// Recipient signature time, required exactly for signed outcomes.
    pub signed_at: Option<UtcTimestamp>,
    /// Channel's reason for rejecting the document.
    pub rejection_reason: Option<String>,
}

impl DocumentDeliveryTransition {
    /// Validate callback material before replay or state shortcuts.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if self.attempt_ref.prefix() != "dly"
            || (self.status == DocumentDeliveryStatus::Signed) != self.signed_at.is_some()
            || self
                .external_envelope_id
                .as_deref()
                .is_some_and(|reference| !valid_reference(reference))
            || self.rejection_reason.as_deref().is_some_and(|reason| {
                self.status != DocumentDeliveryStatus::Rejected
                    || reason.is_empty()
                    || reason.len() > 1000
                    || reason.chars().any(char::is_control)
            })
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }
}

/// One immutable state in an attempt's complete delivery history.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentDeliveryEntry {
    /// Callback material; the initial entry has queued state.
    #[serde(flatten)]
    pub transition: DocumentDeliveryTransition,
    /// Monotonic state version, serialized as a decimal string.
    pub version: DecimalId,
    /// Trusted recording time supplied by the host.
    pub recorded_at: UtcTimestamp,
}

impl DocumentDeliveryEntry {
    /// Resolve replay and validate the next immutable state.
    pub fn advance(
        &self,
        mut next: DocumentDeliveryTransition,
        at: UtcTimestamp,
    ) -> Result<Self, ProblemCode> {
        next.validate()?;
        let current = &self.transition;
        if next.attempt_ref != current.attempt_ref
            || matches!(
                (&current.external_envelope_id, &next.external_envelope_id),
                (Some(original), Some(incoming)) if original != incoming
            )
        {
            return Err(ProblemCode::IdempotencyConflict);
        }
        if current.status == next.status
            && (current.signed_at != next.signed_at
                || current.rejection_reason != next.rejection_reason)
        {
            return Err(ProblemCode::IdempotencyConflict);
        }
        if current.status.already_passed(next.status) {
            return Ok(self.clone());
        }
        if !current.status.can_advance_to(next.status) {
            return Err(ProblemCode::ValidationInvalid);
        }
        next.external_envelope_id = next
            .external_envelope_id
            .or_else(|| current.external_envelope_id.clone());
        Ok(Self {
            transition: next,
            version: DecimalId::new(
                self.version
                    .get()
                    .checked_add(1)
                    .ok_or(ProblemCode::ValidationInvalid)?,
            )
            .map_err(|_| ProblemCode::ValidationInvalid)?,
            recorded_at: at,
        })
    }
}

/// Read complete delivery history for one scoped attempt.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadDocumentDeliveryHistory {
    /// Queue receipt's attempt identity.
    pub attempt_ref: PrefixedUlid,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_states_and_replay_preserve_envelope_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let at: UtcTimestamp = "2026-12-01T10:00:00Z".parse()?;
        let queued = DocumentDeliveryEntry {
            transition: DocumentDeliveryTransition {
                attempt_ref: PrefixedUlid::from_parts("dly", 0, 0, 1)?,
                status: DocumentDeliveryStatus::Queued,
                external_envelope_id: None,
                signed_at: None,
                rejection_reason: None,
            },
            version: DecimalId::new(1)?,
            recorded_at: at,
        };
        for terminal in [
            DocumentDeliveryStatus::Signed,
            DocumentDeliveryStatus::Rejected,
        ] {
            let mut state = queued.clone();
            for status in [
                DocumentDeliveryStatus::Sent,
                DocumentDeliveryStatus::Delivered,
                terminal,
            ] {
                let mut next = state.transition.clone();
                next.status = status;
                next.external_envelope_id = Some("external-envelope".into());
                next.signed_at = (status == DocumentDeliveryStatus::Signed).then_some(at);
                state = state.advance(next, at)?;
            }
            assert_eq!(state.version.get(), 4);
            assert_eq!(state.advance(state.transition.clone(), at)?, state);
            let mut changed = state.transition.clone();
            changed.external_envelope_id = Some("other-envelope".into());
            assert_eq!(
                state.advance(changed, at),
                Err(ProblemCode::IdempotencyConflict)
            );
            let mut delayed = queued.transition.clone();
            delayed.status = DocumentDeliveryStatus::Sent;
            assert_eq!(state.advance(delayed, at)?, state);
            let mut invalid = state.transition.clone();
            invalid.status = DocumentDeliveryStatus::Failed;
            invalid.signed_at = None;
            assert_eq!(
                state.advance(invalid, at),
                Err(ProblemCode::ValidationInvalid)
            );
        }
        let mut skipped = queued.transition.clone();
        skipped.status = DocumentDeliveryStatus::Delivered;
        assert_eq!(
            queued.advance(skipped, at),
            Err(ProblemCode::ValidationInvalid)
        );
        Ok(())
    }
}
