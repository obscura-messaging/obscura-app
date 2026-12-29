//! What a decrypted message asks for, decided without the database.

use crate::entry::{Entry, EntryBody, non_blank};
use crate::proto::client::{ClientMessage, client_message::Payload};
use crate::store::device_store::LocalDevice;
use crate::store::friend_store::FriendList;
use crate::types::{Friend, FriendStatus, ProfileItem, TypingState, clamp_future_timestamp};
use crate::wire::codec;

/// Who sent an envelope, and when and by which account it was received.
#[derive(Debug, Clone)]
pub(super) struct Origin {
    pub user_id: String,
    pub device_id: String,
    pub own_user_id: Option<String>,
    pub now_ms: i64,
}

impl Origin {
    pub fn is_own_account(&self) -> bool {
        self.is_own(&self.user_id)
    }

    fn is_own(&self, user_id: &str) -> bool {
        self.own_user_id.as_deref() == Some(user_id)
    }

    /// The other side of the conversation. Own devices have to name it; a peer can only mean
    /// the one with themselves.
    fn peer(&self, claimed: &str) -> Option<String> {
        let claimed = (!claimed.trim().is_empty() && !self.is_own(claimed)).then_some(claimed);
        if self.is_own_account() {
            claimed.map(str::to_owned)
        } else {
            claimed
                .is_none_or(|c| c == self.user_id)
                .then(|| self.user_id.clone())
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Incoming {
    Entry(Entry),
    Receipt(Receipt),
    Profile(ProfileItem),
    Friendship(FriendMessage),
    FriendList(ListSync),
    Typing(Typing),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Receipt {
    pub author_user_id: String,
    pub wire_id: String,
    pub peer_user_id: String,
    pub viewed_at: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FriendMessage {
    Request { username: String },
    Accept,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ListSync {
    version: u64,
    /// `None` if any record is invalid.
    friends: Option<Vec<Friend>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Typing {
    pub context_id: String,
    pub state: TypingState,
}

/// Why a message was ignored.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Rejected {
    Duplicate,
    Undecodable,
    MissingPayload,
    InvalidEntry(&'static str),
    InvalidReceiptPeer,
    SignedOut,
    BlankTypingContext,
    UnspecifiedTyping,
    FriendshipOnLinkedDevice(&'static str),
    RepeatedRequest,
    UnexpectedAccept,
    ListOnUnlinkedDevice,
    ListNotFromPrimary,
    StaleList(u64),
    InvalidFriendRecord,
}

impl Rejected {
    /// `None` if it is not worth a line in the debug log.
    pub fn log(&self) -> Option<String> {
        Some(match self {
            Self::SignedOut | Self::BlankTypingContext => return None,
            Self::Duplicate => "RECV duplicate envelope".to_owned(),
            Self::Undecodable => {
                "RECV invalid client message: failed to decode protobuf; dropped".to_owned()
            }
            Self::MissingPayload => "RECV unknown client message arm; ignored".to_owned(),
            Self::InvalidEntry(kind) => format!("RECV {kind} with invalid fields; ignored"),
            Self::InvalidReceiptPeer => {
                "RECV SEEN_RECEIPT with an invalid peer; ignored".to_owned()
            }
            Self::UnspecifiedTyping => "TYPING with unspecified state; ignored".to_owned(),
            Self::FriendshipOnLinkedDevice(kind) => {
                format!("{kind} on a linked device; unchanged")
            }
            Self::RepeatedRequest => {
                "FRIEND_REQUEST from a known peer (pending_received); unchanged".to_owned()
            }
            Self::UnexpectedAccept => "FRIEND_ACCEPT without a pending request; ignored".to_owned(),
            Self::ListOnUnlinkedDevice => {
                "FRIEND_LIST_SYNC ignored: this device is not a linked device".to_owned()
            }
            Self::ListNotFromPrimary => {
                "FRIEND_LIST_SYNC ignored: not from this account's primary".to_owned()
            }
            Self::StaleList(version) => {
                format!("FRIEND_LIST_SYNC ignored: version {version} is not newer")
            }
            Self::InvalidFriendRecord => {
                "FRIEND_LIST_SYNC ignored: it has an invalid friend record".to_owned()
            }
        })
    }
}

pub(super) fn interpret(message: ClientMessage, from: &Origin) -> Result<Incoming, Rejected> {
    let invalid_entry = Rejected::InvalidEntry(codec::kind(message.payload.as_ref()));
    let sent_at = clamp_future_timestamp(message.timestamp, from.now_ms);
    let entry = |wire_id, body: Option<EntryBody>| match (non_blank(wire_id), body) {
        (Some(wire_id), Some(body)) => Ok(Incoming::Entry(Entry {
            wire_id,
            author_user_id: from.user_id.clone(),
            sent_at,
            body,
        })),
        _ => Err(invalid_entry),
    };
    match message.payload {
        Some(Payload::DirectMessage(dm)) => entry(
            dm.id,
            from.peer(&dm.peer_user_id)
                .map(|peer_user_id| EntryBody::Message {
                    peer_user_id,
                    viewed_at: None,
                    text: dm.content,
                }),
        ),
        Some(Payload::Pix(mut pix)) => entry(
            std::mem::take(&mut pix.id),
            from.peer(&pix.peer_user_id)
                .and_then(|peer| EntryBody::from_pix(pix, peer)),
        ),
        Some(Payload::Story(mut story)) => entry(
            std::mem::take(&mut story.id),
            Some(EntryBody::from_story(story)),
        ),
        Some(Payload::SeenReceipt(receipt)) => {
            let peer_user_id = from
                .peer(&receipt.peer_user_id)
                .ok_or(Rejected::InvalidReceiptPeer)?;
            // Own devices report entries the peer wrote; the peer reports ours.
            let author_user_id = if from.is_own_account() {
                peer_user_id.clone()
            } else {
                from.own_user_id.clone().ok_or(Rejected::SignedOut)?
            };
            Ok(Incoming::Receipt(Receipt {
                author_user_id,
                wire_id: receipt.entry_id,
                peer_user_id,
                viewed_at: i64::try_from(receipt.viewed_at).map_or(sent_at, |at| at.min(sent_at)),
            }))
        }
        Some(Payload::Profile(profile)) => Ok(Incoming::Profile(ProfileItem {
            user_id: from.user_id.clone(),
            author_device_id: from.device_id.clone(),
            updated_at: sent_at,
            display_name: profile.display_name,
            bio: profile.bio,
        })),
        Some(Payload::FriendRequest(request)) => Ok(Incoming::Friendship(FriendMessage::Request {
            username: request.username,
        })),
        Some(Payload::FriendAccept(_)) => Ok(Incoming::Friendship(FriendMessage::Accept)),
        Some(Payload::FriendListSync(sync)) => Ok(Incoming::FriendList(ListSync {
            version: sync.version,
            friends: sync.friends.iter().map(Friend::from_proto).collect(),
        })),
        Some(Payload::TypingSignal(signal)) => Ok(Incoming::Typing(Typing {
            context_id: non_blank(signal.context_id).ok_or(Rejected::BlankTypingContext)?,
            state: TypingState::from_proto(signal.state).ok_or(Rejected::UnspecifiedTyping)?,
        })),
        None => Err(Rejected::MissingPayload),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FriendAction {
    AddRequest {
        username: String,
    },
    /// Accept, and tell the sender.
    Reciprocate,
    MarkAccepted,
}

impl FriendMessage {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Request { .. } => "FRIEND_REQUEST",
            Self::Accept => "FRIEND_ACCEPT",
        }
    }

    /// `status` is that of the friendship with the sender.
    pub fn decide(self, status: Option<FriendStatus>) -> Result<FriendAction, Rejected> {
        match (self, status) {
            (Self::Request { username }, None) => Ok(FriendAction::AddRequest { username }),
            (Self::Request { .. }, Some(FriendStatus::PendingSent | FriendStatus::Accepted)) => {
                Ok(FriendAction::Reciprocate)
            }
            (Self::Request { .. }, Some(FriendStatus::PendingReceived)) => {
                Err(Rejected::RepeatedRequest)
            }
            (Self::Accept, Some(FriendStatus::PendingSent)) => Ok(FriendAction::MarkAccepted),
            (Self::Accept, None | Some(FriendStatus::PendingReceived | FriendStatus::Accepted)) => {
                Err(Rejected::UnexpectedAccept)
            }
        }
    }
}

impl ListSync {
    /// The list to adopt in place of the one at `current_version`.
    pub fn decide(
        self,
        from: &Origin,
        local: Option<&LocalDevice>,
        current_version: u64,
    ) -> Result<FriendList, Rejected> {
        let linked = local
            .filter(|device| !device.is_primary())
            .ok_or(Rejected::ListOnUnlinkedDevice)?;
        if !from.is_own_account() || from.device_id != linked.primary_device_id {
            return Err(Rejected::ListNotFromPrimary);
        }
        if self.version <= current_version {
            return Err(Rejected::StaleList(self.version));
        }
        Ok(FriendList {
            version: self.version,
            friends: self.friends.ok_or(Rejected::InvalidFriendRecord)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::client::{
        AttachmentPointer, DirectMessage, FriendAccept, FriendListSync, FriendRecord,
        FriendRequest, PixMessage, ProfileUpdate, SeenReceipt, StoryPost, TypingSignal,
    };

    const OWN: &str = "own";
    const PEER: &str = "peer";
    const OTHER: &str = "other";
    const NOW: i64 = 1_000_000;

    fn from(user_id: &str) -> Origin {
        Origin {
            user_id: user_id.to_owned(),
            device_id: "device".to_owned(),
            own_user_id: Some(OWN.to_owned()),
            now_ms: NOW,
        }
    }

    fn message_at(timestamp: u64, payload: Payload) -> ClientMessage {
        ClientMessage {
            timestamp,
            payload: Some(payload),
        }
    }

    fn interpret_from(user_id: &str, payload: Payload) -> Result<Incoming, Rejected> {
        interpret(message_at(500, payload), &from(user_id))
    }

    fn direct_message(id: &str, peer: &str) -> Payload {
        Payload::DirectMessage(DirectMessage {
            id: id.to_owned(),
            peer_user_id: peer.to_owned(),
            content: "hi".to_owned(),
        })
    }

    fn receipt(peer: &str, viewed_at: u64) -> Payload {
        Payload::SeenReceipt(SeenReceipt {
            entry_id: "entry".to_owned(),
            peer_user_id: peer.to_owned(),
            viewed_at,
        })
    }

    fn typing(context_id: &str, state: i32) -> Payload {
        Payload::TypingSignal(TypingSignal {
            context_id: context_id.to_owned(),
            state,
        })
    }

    #[test]
    fn a_message_belongs_to_the_conversation_with_its_peer() {
        for (sender, claimed, peer) in [
            (PEER, "", Some(PEER)),
            (PEER, " ", Some(PEER)),
            (PEER, PEER, Some(PEER)),
            (PEER, OWN, Some(PEER)),
            (PEER, OTHER, None),
            (OWN, PEER, Some(PEER)),
            (OWN, OWN, None),
            (OWN, "", None),
            (OWN, " ", None),
        ] {
            let expected = match peer {
                Some(peer) => Ok(Incoming::Entry(Entry {
                    wire_id: "id".to_owned(),
                    author_user_id: sender.to_owned(),
                    sent_at: 500,
                    body: EntryBody::Message {
                        peer_user_id: peer.to_owned(),
                        viewed_at: None,
                        text: "hi".to_owned(),
                    },
                })),
                None => Err(Rejected::InvalidEntry("DIRECT_MESSAGE")),
            };
            assert_eq!(
                interpret_from(sender, direct_message("id", claimed)),
                expected,
                "{sender} claims {claimed:?}"
            );
        }
    }

    #[test]
    fn a_receipt_names_an_entry_of_whoever_did_not_send_it() {
        for (sender, claimed, expected) in [
            (PEER, OWN, Ok((OWN, PEER))),
            (OWN, PEER, Ok((PEER, PEER))),
            (PEER, OTHER, Err(Rejected::InvalidReceiptPeer)),
            (OWN, OWN, Err(Rejected::InvalidReceiptPeer)),
        ] {
            let expected = expected.map(|(author, peer): (&str, &str)| {
                Incoming::Receipt(Receipt {
                    author_user_id: author.to_owned(),
                    wire_id: "entry".to_owned(),
                    peer_user_id: peer.to_owned(),
                    viewed_at: 400,
                })
            });
            assert_eq!(interpret_from(sender, receipt(claimed, 400)), expected);
        }
        let signed_out = Origin {
            own_user_id: None,
            ..from(PEER)
        };
        assert_eq!(
            interpret(message_at(500, receipt("", 400)), &signed_out),
            Err(Rejected::SignedOut)
        );
    }

    #[test]
    fn timestamps_are_clamped() {
        for (sent_at, viewed_at, expected) in [
            (500, 400, 400),
            (500, 600, 500),
            (500, u64::MAX, 500),
            (u64::MAX, u64::MAX, NOW + 60_000),
        ] {
            let incoming = interpret(message_at(sent_at, receipt("", viewed_at)), &from(PEER));
            let Ok(Incoming::Receipt(receipt)) = incoming else {
                panic!("{incoming:?}");
            };
            assert_eq!(receipt.viewed_at, expected);
        }
    }

    #[test]
    fn an_entry_needs_a_wire_id() {
        let pix = Payload::Pix(PixMessage {
            attachment: Some(attachment()),
            ..Default::default()
        });
        let story = Payload::Story(StoryPost::default());
        for (payload, kind) in [
            (direct_message(" ", ""), "DIRECT_MESSAGE"),
            (pix, "PIX"),
            (story, "STORY"),
        ] {
            assert_eq!(
                interpret_from(PEER, payload),
                Err(Rejected::InvalidEntry(kind))
            );
        }
    }

    fn attachment() -> AttachmentPointer {
        AttachmentPointer {
            id: "file".to_owned(),
            content_key: vec![1],
            nonce: vec![2],
            media_type: "photo".to_owned(),
        }
    }

    #[test]
    fn a_pix_needs_an_attachment_but_a_story_does_not() {
        let pix = |attachment| {
            interpret_from(
                PEER,
                Payload::Pix(PixMessage {
                    id: "id".to_owned(),
                    attachment,
                    ..Default::default()
                }),
            )
        };
        let no_key = AttachmentPointer {
            content_key: Vec::new(),
            ..attachment()
        };
        for invalid in [None, Some(no_key)] {
            assert_eq!(pix(invalid), Err(Rejected::InvalidEntry("PIX")));
        }
        assert!(matches!(
            pix(Some(attachment())),
            Ok(Incoming::Entry(Entry { body: EntryBody::Pix { peer_user_id, .. }, .. }))
                if peer_user_id == PEER
        ));
        let story = Payload::Story(StoryPost {
            id: "id".to_owned(),
            ..Default::default()
        });
        assert!(matches!(
            interpret_from(PEER, story),
            Ok(Incoming::Entry(Entry {
                body: EntryBody::Story {
                    attachment: None,
                    ..
                },
                ..
            }))
        ));
    }

    #[test]
    fn typing_needs_a_context_and_a_state() {
        let started = TypingState::Started.to_proto();
        assert_eq!(
            interpret_from(PEER, typing("chat", started)),
            Ok(Incoming::Typing(Typing {
                context_id: "chat".to_owned(),
                state: TypingState::Started,
            }))
        );
        for state in [started, 0] {
            assert_eq!(
                interpret_from(PEER, typing(" ", state)),
                Err(Rejected::BlankTypingContext)
            );
        }
        assert_eq!(
            interpret_from(PEER, typing("chat", 0)),
            Err(Rejected::UnspecifiedTyping)
        );
    }

    #[test]
    fn a_message_needs_a_payload() {
        let empty = ClientMessage {
            timestamp: 500,
            payload: None,
        };
        assert_eq!(interpret(empty, &from(PEER)), Err(Rejected::MissingPayload));
    }

    #[test]
    fn a_profile_is_the_senders() {
        let profile = Payload::Profile(ProfileUpdate {
            display_name: "Peer".to_owned(),
            bio: "bio".to_owned(),
        });
        assert_eq!(
            interpret_from(PEER, profile),
            Ok(Incoming::Profile(ProfileItem {
                user_id: PEER.to_owned(),
                author_device_id: "device".to_owned(),
                updated_at: 500,
                display_name: "Peer".to_owned(),
                bio: "bio".to_owned(),
            }))
        );
    }

    #[test]
    fn a_friend_message_is_decided_by_the_friendship() {
        use FriendStatus::{Accepted, PendingReceived, PendingSent};
        let request = || {
            Payload::FriendRequest(FriendRequest {
                username: "peer".to_owned(),
            })
        };
        let accept = || Payload::FriendAccept(FriendAccept {});
        let add = FriendAction::AddRequest {
            username: "peer".to_owned(),
        };
        for (payload, status, expected) in [
            (request(), None, Ok(add)),
            (request(), Some(PendingSent), Ok(FriendAction::Reciprocate)),
            (request(), Some(Accepted), Ok(FriendAction::Reciprocate)),
            (
                request(),
                Some(PendingReceived),
                Err(Rejected::RepeatedRequest),
            ),
            (accept(), Some(PendingSent), Ok(FriendAction::MarkAccepted)),
            (accept(), None, Err(Rejected::UnexpectedAccept)),
            (accept(), Some(Accepted), Err(Rejected::UnexpectedAccept)),
            (
                accept(),
                Some(PendingReceived),
                Err(Rejected::UnexpectedAccept),
            ),
        ] {
            let Ok(Incoming::Friendship(message)) = interpret_from(PEER, payload) else {
                panic!("not a friend message");
            };
            assert_eq!(message.decide(status), expected);
        }
    }

    #[test]
    fn only_a_newer_valid_list_from_the_primary_is_adopted() {
        let local = |primary: &str| LocalDevice {
            device_id: "linked".to_owned(),
            primary_device_id: primary.to_owned(),
        };
        let linked = local("device");
        for (sender, local, current, status, expected) in [
            (OWN, Some(&linked), 6, 3, Ok(1)),
            (OWN, None, 6, 3, Err(Rejected::ListOnUnlinkedDevice)),
            (
                PEER,
                Some(&local("linked")),
                7,
                0,
                Err(Rejected::ListOnUnlinkedDevice),
            ),
            (PEER, Some(&linked), 7, 0, Err(Rejected::ListNotFromPrimary)),
            (
                OWN,
                Some(&local("another")),
                7,
                0,
                Err(Rejected::ListNotFromPrimary),
            ),
            (OWN, Some(&linked), 7, 0, Err(Rejected::StaleList(7))),
            (OWN, Some(&linked), 6, 0, Err(Rejected::InvalidFriendRecord)),
        ] {
            let sync = Payload::FriendListSync(FriendListSync {
                version: 7,
                friends: vec![FriendRecord {
                    user_id: PEER.to_owned(),
                    username: "peer".to_owned(),
                    status,
                }],
            });
            let Ok(Incoming::FriendList(sync)) = interpret_from(sender, sync) else {
                panic!("not a friend list");
            };
            let adopted = sync.decide(&from(sender), local, current);
            assert_eq!(adopted.map(|list| list.friends.len()), expected);
        }
    }
}
