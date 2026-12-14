//! One async request state for repo-scoped surfaces.
//!
//! Files and Changes both fetch data through RPCs that can reply out of order
//! after a repo switch, a refresh or a revision change. This module keeps the
//! stale-reply rule in one place: a request gets a monotonically increasing id,
//! and only the current id may resolve the state. Older replies are dropped
//! without touching what is on screen.
//!
//! Refresh keeps the previous data visible ([`Loadable::Refreshing`]), and a
//! failure keeps it too ([`Loadable::Error::previous`]) so a transient error
//! never blanks a surface. The terminal's PTY status is a separate state
//! machine and deliberately does not use this type.
#![allow(dead_code)] // Consumed by the Files/Changes loading slices.

use std::sync::atomic::{AtomicU64, Ordering};

/// The next request id handed out by [`Loadable::begin`].
///
/// A process-wide counter is enough: ids only need to be unique and monotonic
/// for stale-reply detection, not contiguous per state.
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

fn next_request_id() -> u64 {
    NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

/// The state of one async read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Loadable<T> {
    /// No request has started yet.
    #[default]
    Idle,
    /// The first request is in flight. `previous` is data from an earlier
    /// error/refresh, kept visible while the retry runs.
    Loading {
        /// The id a reply must carry to be accepted.
        request_id: u64,
        /// Data that was already visible when this request started.
        previous: Option<T>,
    },
    /// A refresh is in flight; the previous data stays visible.
    Refreshing {
        /// The id a reply must carry to be accepted.
        request_id: u64,
        /// The data currently on screen.
        data: T,
    },
    /// The current request resolved successfully.
    Ready(T),
    /// The current request failed; `previous` is the data to keep visible.
    Error {
        /// The id of the failed request.
        request_id: u64,
        /// A user-readable error message.
        message: String,
        /// Data that was visible before the failure.
        previous: Option<T>,
    },
}

/// A descriptive alias for callers that name the whole state machine.
pub type RequestState<T> = Loadable<T>;

impl<T> Loadable<T> {
    /// Start a request and return its id.
    ///
    /// With data already on screen this transitions to [`Loadable::Refreshing`]
    /// so the surface does not flicker; from an error or an earlier load it
    /// starts a new [`Loadable::Loading`] while keeping the old data.
    pub fn begin(&mut self) -> u64 {
        let request_id = next_request_id();
        match std::mem::replace(self, Self::Idle) {
            Self::Ready(data) | Self::Refreshing { data, .. } => {
                *self = Self::Refreshing { request_id, data };
            }
            Self::Loading { previous, .. } | Self::Error { previous, .. } => {
                *self = Self::Loading {
                    request_id,
                    previous,
                };
            }
            Self::Idle => {
                *self = Self::Loading {
                    request_id,
                    previous: None,
                };
            }
        }
        request_id
    }

    /// Accept a successful reply if `request_id` is the current pending request.
    ///
    /// Returns whether the reply was applied. A reply for an older id, or for
    /// an already resolved request, is dropped.
    pub fn accept(&mut self, request_id: u64, value: T) -> bool {
        let matches_current = matches!(
            self,
            Self::Loading { request_id: current, .. }
                | Self::Refreshing { request_id: current, .. }
                if *current == request_id
        );
        if matches_current {
            *self = Self::Ready(value);
        }
        matches_current
    }

    /// Accept an error reply if `request_id` is the current pending request.
    ///
    /// Error is terminal for that request: a duplicate success with the same id
    /// cannot replace it. Call [`Self::begin`] to retry. The previous data is
    /// retained in [`Loadable::Error::previous`].
    pub fn fail(&mut self, request_id: u64, message: impl Into<String>) -> bool {
        let state = std::mem::replace(self, Self::Idle);
        let (applied, next) = match state {
            Self::Loading {
                request_id: current,
                previous,
            } if current == request_id => (
                true,
                Self::Error {
                    request_id,
                    message: message.into(),
                    previous,
                },
            ),
            Self::Refreshing {
                request_id: current,
                data,
            } if current == request_id => (
                true,
                Self::Error {
                    request_id,
                    message: message.into(),
                    previous: Some(data),
                },
            ),
            other => (false, other),
        };
        *self = next;
        applied
    }

    /// The current request id, if a request is pending or failed.
    pub fn request_id(&self) -> Option<u64> {
        match self {
            Self::Idle | Self::Ready(_) => None,
            Self::Loading { request_id, .. }
            | Self::Refreshing { request_id, .. }
            | Self::Error { request_id, .. } => Some(*request_id),
        }
    }

    /// The best data currently available.
    ///
    /// This returns refresh data, resolved data, or the previous value retained
    /// during loading/error, so callers render the last good snapshot rather
    /// than a blank surface.
    pub fn data(&self) -> Option<&T> {
        match self {
            Self::Refreshing { data, .. } | Self::Ready(data) => Some(data),
            Self::Loading { previous, .. } | Self::Error { previous, .. } => previous.as_ref(),
            Self::Idle => None,
        }
    }

    /// Whether no request has started.
    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    /// Whether the first request (or a retry without data) is in flight.
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    /// Whether a refresh is in flight over existing data.
    pub fn is_refreshing(&self) -> bool {
        matches!(self, Self::Refreshing { .. })
    }

    /// Whether a request is in flight.
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Loading { .. } | Self::Refreshing { .. })
    }

    /// Whether the current request resolved successfully.
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    /// Whether the current request failed.
    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error { .. })
    }

    /// The current error message.
    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Error { message, .. } => Some(message),
            _ => None,
        }
    }

    /// Drop the state and any in-flight request.
    pub fn clear(&mut self) {
        *self = Self::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_starts_loading_with_a_monotonic_id() {
        let mut loadable = Loadable::<&str>::default();
        assert!(loadable.is_idle());
        assert_eq!(loadable.data(), None);

        let first = loadable.begin();
        assert!(loadable.is_loading());
        assert_eq!(loadable.request_id(), Some(first));
        assert_eq!(loadable.data(), None);

        let second = loadable.begin();
        assert!(
            second > first,
            "every request gets a newer id than the previous one"
        );
        assert_eq!(loadable.request_id(), Some(second));
    }

    #[test]
    fn out_of_order_replies_are_dropped() {
        let mut loadable = Loadable::default();
        let first = loadable.begin();
        let second = loadable.begin();

        assert!(!loadable.accept(first, "stale"));
        assert!(loadable.is_loading(), "the stale reply did not resolve it");
        assert!(!loadable.fail(first, "stale error"));
        assert!(loadable.error().is_none());

        assert!(loadable.accept(second, "fresh"));
        assert!(loadable.is_ready());
        assert_eq!(loadable.data(), Some(&"fresh"));
        assert!(!loadable.accept(second, "duplicate"));
        assert_eq!(
            loadable.data(),
            Some(&"fresh"),
            "a resolved request ignores duplicate replies"
        );
    }

    #[test]
    fn refresh_keeps_the_old_data_visible() {
        let mut loadable = Loadable::default();
        let first = loadable.begin();
        assert!(loadable.accept(first, 1));
        assert_eq!(loadable.data(), Some(&1));

        let refresh = loadable.begin();
        assert!(loadable.is_refreshing());
        assert_eq!(
            loadable.data(),
            Some(&1),
            "the old value stays visible while refreshing"
        );
        assert_eq!(loadable.request_id(), Some(refresh));

        assert!(loadable.accept(refresh, 2));
        assert!(loadable.is_ready());
        assert_eq!(loadable.data(), Some(&2));
    }

    #[test]
    fn an_error_keeps_the_previous_data_until_a_retry_succeeds() {
        let mut loadable = Loadable::default();
        let first = loadable.begin();
        assert!(loadable.accept(first, 10));

        let retry = loadable.begin();
        assert!(loadable.fail(retry, "the daemon went away"));
        assert!(loadable.is_error());
        assert_eq!(loadable.error(), Some("the daemon went away"));
        assert_eq!(
            loadable.data(),
            Some(&10),
            "an error does not blank the last good snapshot"
        );

        assert!(
            !loadable.accept(retry, 11),
            "an error is terminal for that request"
        );
        assert_eq!(loadable.data(), Some(&10));

        let next = loadable.begin();
        assert!(loadable.is_loading());
        assert_eq!(
            loadable.data(),
            Some(&10),
            "a retry also keeps the old data visible"
        );
        assert!(loadable.accept(next, 12));
        assert_eq!(loadable.data(), Some(&12));
    }

    #[test]
    fn clearing_invalidates_an_in_flight_request() {
        let mut loadable = Loadable::default();
        let first = loadable.begin();
        loadable.clear();
        assert!(loadable.is_idle());
        assert!(!loadable.accept(first, "late"));
        assert!(loadable.is_idle());
    }
}
