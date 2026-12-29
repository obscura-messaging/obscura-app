//! App-lifecycle and push-wake connection policy.
//!
//! Native hosts forward OS events (`app_foregrounded`, `app_backgrounded`,
//! push wakes) and post whatever [`GenericNotice`] a drain returns; every
//! decision about holding the gateway open lives here, once.

use std::num::NonZeroUsize;
use std::sync::Mutex;

use crate::types::ContentKind;

/// The only notification copy the OS may receive: generic, content-free.
/// One notification slot exists, so a drain reports at most one, the
/// highest-ranked of what it received.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenericNotice {
    NewPix,
    NewMessage,
    NewFriendRequest,
}

impl GenericNotice {
    /// Received entries that warrant a notice. Stories, profiles and seen
    /// receipts are ambient and never notify.
    pub fn for_content(kind: ContentKind) -> Option<Self> {
        match kind {
            ContentKind::Pix => Some(Self::NewPix),
            ContentKind::DirectMessage => Some(Self::NewMessage),
            ContentKind::Story | ContentKind::Profile | ContentKind::Seen => None,
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::NewPix => 2,
            Self::NewMessage => 1,
            Self::NewFriendRequest => 0,
        }
    }

    /// The notice that keeps the single slot when both arrived in one drain.
    pub fn strongest(current: Option<Self>, incoming: Self) -> Self {
        match current {
            Some(c) if c.rank() >= incoming.rank() => c,
            _ => incoming,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct PushDrainOutcome {
    /// Envelopes processed during this drain.
    pub processed: i32,
    /// What to post, if anything. `None` whenever the app was foregrounded
    /// by the time the drain ended: the user is already looking at it.
    pub notice: Option<GenericNotice>,
}

/// What the gateway should do after a lifecycle transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Link {
    Connect,
    Disconnect,
    /// Leave the gateway as it is: a push drain owns it until it ends.
    Hold,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Background {
    /// Nothing needs the socket.
    Idle,
    /// Push drains in flight; notices are collected only here, because only
    /// a drain can deliver while backgrounded.
    Draining {
        drains: NonZeroUsize,
        notice: Option<GenericNotice>,
    },
}

/// Presence × drains in flight. A new client starts `Foreground`; hosts that
/// open one in the background say so before restoring it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Lifecycle {
    Foreground { drains: usize },
    Background(Background),
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self::Foreground { drains: 0 }
    }
}

impl Lifecycle {
    fn drains(&self) -> usize {
        match self {
            Self::Foreground { drains } => *drains,
            Self::Background(Background::Idle) => 0,
            Self::Background(Background::Draining { drains, .. }) => drains.get(),
        }
    }

    /// What the gateway should be doing now, for a session that just became
    /// usable (restore).
    pub(crate) fn link(&self) -> Link {
        match self {
            Self::Foreground { .. } => Link::Connect,
            Self::Background(Background::Idle) => Link::Disconnect,
            Self::Background(Background::Draining { .. }) => Link::Hold,
        }
    }

    pub(crate) fn foregrounded(&mut self) -> Link {
        *self = Self::Foreground {
            drains: self.drains(),
        };
        Link::Connect
    }

    pub(crate) fn backgrounded(&mut self) -> Link {
        if let Self::Foreground { drains } = *self {
            *self = Self::Background(match NonZeroUsize::new(drains) {
                None => Background::Idle,
                Some(drains) => Background::Draining {
                    drains,
                    notice: None,
                },
            });
        }
        self.link()
    }

    pub(crate) fn drain_started(&mut self) {
        match self {
            Self::Foreground { drains } => *drains += 1,
            Self::Background(Background::Idle) => {
                *self = Self::Background(Background::Draining {
                    drains: NonZeroUsize::MIN,
                    notice: None,
                });
            }
            Self::Background(Background::Draining { drains, .. }) => {
                *drains = drains.saturating_add(1);
            }
        }
    }

    /// Ends one drain and hands it whatever notice was collected, so
    /// concurrent drains never post the same notice twice.
    pub(crate) fn drain_finished(&mut self) -> (Link, Option<GenericNotice>) {
        match self {
            Self::Foreground { drains } => {
                *drains = drains.saturating_sub(1);
                (Link::Hold, None)
            }
            Self::Background(Background::Idle) => (Link::Disconnect, None),
            Self::Background(Background::Draining { drains, notice }) => {
                let notice = notice.take();
                match NonZeroUsize::new(drains.get() - 1) {
                    Some(rest) => {
                        *drains = rest;
                        (Link::Hold, notice)
                    }
                    None => {
                        *self = Self::Background(Background::Idle);
                        (Link::Disconnect, notice)
                    }
                }
            }
        }
    }

    pub(crate) fn observe(&mut self, incoming: GenericNotice) {
        if let Self::Background(Background::Draining { notice, .. }) = self {
            *notice = Some(GenericNotice::strongest(*notice, incoming));
        }
    }
}

/// Shared between the client and its post-commit effect dispatcher.
#[derive(Default)]
pub(crate) struct AppLifecycle(Mutex<Lifecycle>);

impl AppLifecycle {
    /// Runs `f` under the lifecycle lock. Gateway state changes made inside
    /// `f` are therefore ordered with the transition that caused them.
    pub(crate) fn update<R>(&self, f: impl FnOnce(&mut Lifecycle) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_rank_is_pix_then_message_then_friend_request() {
        use GenericNotice::*;
        assert_eq!(GenericNotice::strongest(Some(NewMessage), NewPix), NewPix);
        assert_eq!(GenericNotice::strongest(Some(NewPix), NewMessage), NewPix);
        assert_eq!(
            GenericNotice::strongest(Some(NewFriendRequest), NewMessage),
            NewMessage
        );
        assert_eq!(
            GenericNotice::strongest(Some(NewMessage), NewFriendRequest),
            NewMessage
        );
        assert_eq!(
            GenericNotice::strongest(None, NewFriendRequest),
            NewFriendRequest
        );
        assert_eq!(GenericNotice::for_content(ContentKind::Pix), Some(NewPix));
        assert_eq!(
            GenericNotice::for_content(ContentKind::DirectMessage),
            Some(NewMessage)
        );
        assert_eq!(GenericNotice::for_content(ContentKind::Story), None);
        assert_eq!(GenericNotice::for_content(ContentKind::Seen), None);
        assert_eq!(GenericNotice::for_content(ContentKind::Profile), None);
    }

    #[test]
    fn rebackgrounding_mid_drain_keeps_holding_the_socket() {
        let mut lc = Lifecycle::default();
        lc.backgrounded();
        lc.drain_started();
        assert_eq!(lc.foregrounded(), Link::Connect);
        assert_eq!(lc.backgrounded(), Link::Hold);
        assert_eq!(
            lc,
            Lifecycle::Background(Background::Draining {
                drains: NonZeroUsize::MIN,
                notice: None,
            })
        );
        assert_eq!(lc.drain_finished(), (Link::Disconnect, None));
    }

    #[test]
    fn background_disconnects_only_when_no_drain_is_in_flight() {
        let mut lc = Lifecycle::default();
        assert_eq!(lc.backgrounded(), Link::Disconnect);
        assert_eq!(lc.foregrounded(), Link::Connect);

        lc.drain_started();
        assert_eq!(lc.backgrounded(), Link::Hold);
        lc.drain_started();
        assert_eq!(lc.drain_finished(), (Link::Hold, None));
        assert_eq!(lc.drain_finished(), (Link::Disconnect, None));
        assert_eq!(lc, Lifecycle::Background(Background::Idle));
    }

    #[test]
    fn foregrounding_mid_drain_keeps_the_socket_and_drops_notices() {
        let mut lc = Lifecycle::default();
        lc.backgrounded();
        lc.drain_started();
        lc.observe(GenericNotice::NewPix);
        assert_eq!(lc.foregrounded(), Link::Connect);
        assert_eq!(lc.drain_finished(), (Link::Hold, None));
        assert_eq!(lc, Lifecycle::Foreground { drains: 0 });
    }

    #[test]
    fn notices_are_collected_only_while_a_background_drain_runs() {
        let mut lc = Lifecycle::default();
        lc.observe(GenericNotice::NewPix);
        lc.backgrounded();
        lc.observe(GenericNotice::NewPix);
        lc.drain_started();
        lc.observe(GenericNotice::NewFriendRequest);
        lc.observe(GenericNotice::NewMessage);
        lc.drain_started();
        assert_eq!(
            lc.drain_finished(),
            (Link::Hold, Some(GenericNotice::NewMessage))
        );
        assert_eq!(lc.drain_finished(), (Link::Disconnect, None));
    }
}
