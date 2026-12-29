use crate::proto::client::client_message::Payload;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadDisposition {
    Content,
    KitInternal,
    Droppable,
}

pub fn payload_disposition(payload: Option<&Payload>) -> PayloadDisposition {
    match payload {
        Some(
            Payload::DirectMessage(_)
            | Payload::Pix(_)
            | Payload::SeenReceipt(_)
            | Payload::Story(_)
            | Payload::Profile(_),
        ) => PayloadDisposition::Content,
        Some(Payload::FriendRequest(_) | Payload::FriendAccept(_) | Payload::FriendListSync(_)) => {
            PayloadDisposition::KitInternal
        }
        Some(Payload::TypingSignal(_)) | None => PayloadDisposition::Droppable,
    }
}

/// Whether a message raises a push on the recipient's devices. The rest arrive over the socket or
/// wait for the next connection.
pub fn alerts(payload: Option<&Payload>) -> bool {
    match payload {
        Some(Payload::DirectMessage(_) | Payload::Pix(_) | Payload::FriendRequest(_)) => true,
        Some(
            Payload::FriendAccept(_)
            | Payload::FriendListSync(_)
            | Payload::Profile(_)
            | Payload::SeenReceipt(_)
            | Payload::Story(_)
            | Payload::TypingSignal(_),
        )
        | None => false,
    }
}

pub fn kind(payload: Option<&Payload>) -> &'static str {
    match payload {
        Some(Payload::FriendRequest(_)) => "FRIEND_REQUEST",
        Some(Payload::FriendAccept(_)) => "FRIEND_ACCEPT",
        Some(Payload::TypingSignal(_)) => "TYPING_SIGNAL",
        Some(Payload::FriendListSync(_)) => "FRIEND_LIST_SYNC",
        Some(Payload::DirectMessage(_)) => "DIRECT_MESSAGE",
        Some(Payload::Pix(_)) => "PIX",
        Some(Payload::SeenReceipt(_)) => "SEEN_RECEIPT",
        Some(Payload::Story(_)) => "STORY",
        Some(Payload::Profile(_)) => "PROFILE",
        None => "UNKNOWN",
    }
}
