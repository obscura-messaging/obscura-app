//! A message, pix or story, as this account stores and sends it.

use crate::proto::client::{
    ClientMessage, DirectMessage, PixMessage, StoredMessageRecord, StoredStoryRecord, StoryPost,
    client_message::Payload,
};
use crate::types::{
    ContentKind, ConversationContent, ConversationItem, DeliveryStatus, StoredAttachment,
    StoryItem, clamp_future_timestamp, display_duration_from_wire,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Message,
    Pix,
    Story,
}

impl EntryKind {
    pub const ALL: [Self; 3] = [Self::Message, Self::Pix, Self::Story];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Pix => "pix",
            Self::Story => "story",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == value)
    }

    pub fn content_kind(self) -> ContentKind {
        match self {
            Self::Message => ContentKind::DirectMessage,
            Self::Pix => ContentKind::Pix,
            Self::Story => ContentKind::Story,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Chosen by the author, so it identifies an entry only together with `author_user_id`.
    pub wire_id: String,
    pub author_user_id: String,
    pub sent_at: i64,
    pub body: EntryBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryBody {
    Message {
        peer_user_id: String,
        viewed_at: Option<i64>,
        text: String,
    },
    Pix {
        peer_user_id: String,
        viewed_at: Option<i64>,
        attachment: StoredAttachment,
        caption: Option<String>,
        caption_meta: Option<String>,
        display_duration: i32,
    },
    Story {
        content: String,
        attachment: Option<StoredAttachment>,
        caption_meta: Option<String>,
    },
}

impl EntryBody {
    /// `None` if the message lacks a valid attachment.
    pub fn from_pix(pix: PixMessage, peer_user_id: String) -> Option<Self> {
        Some(Self::Pix {
            peer_user_id,
            viewed_at: None,
            attachment: StoredAttachment::from_proto(&pix.attachment?)?,
            caption: non_empty(pix.caption),
            caption_meta: non_empty(pix.caption_meta),
            display_duration: display_duration_from_wire(pix.display_duration_secs),
        })
    }

    pub fn from_story(story: StoryPost) -> Self {
        Self::Story {
            content: story.content,
            attachment: story
                .attachment
                .as_ref()
                .and_then(StoredAttachment::from_proto),
            caption_meta: non_empty(story.caption_meta),
        }
    }

    pub fn kind(&self) -> EntryKind {
        match self {
            Self::Message { .. } => EntryKind::Message,
            Self::Pix { .. } => EntryKind::Pix,
            Self::Story { .. } => EntryKind::Story,
        }
    }
}

impl Entry {
    /// `None` until its attachment is uploaded.
    pub fn to_client_message(&self) -> Option<ClientMessage> {
        let id = self.wire_id.clone();
        let payload = match self.body.clone() {
            EntryBody::Message {
                peer_user_id, text, ..
            } => Payload::DirectMessage(DirectMessage {
                id,
                peer_user_id,
                content: text,
            }),
            EntryBody::Pix {
                peer_user_id,
                attachment,
                caption,
                caption_meta,
                display_duration,
                ..
            } => Payload::Pix(PixMessage {
                id,
                peer_user_id,
                attachment: Some(attachment.to_proto()?),
                caption: caption.unwrap_or_default(),
                caption_meta: caption_meta.unwrap_or_default(),
                display_duration_secs: display_duration.max(0) as u32,
            }),
            EntryBody::Story {
                content,
                attachment,
                caption_meta,
            } => Payload::Story(StoryPost {
                id,
                content,
                attachment: match attachment {
                    Some(attachment) => Some(attachment.to_proto()?),
                    None => None,
                },
                caption_meta: caption_meta.unwrap_or_default(),
            }),
        };
        Some(ClientMessage {
            timestamp: self.sent_at.max(0) as u64,
            payload: Some(payload),
        })
    }

    pub fn from_message_record(record: StoredMessageRecord, now_ms: i64) -> Option<Self> {
        let peer_user_id = non_blank(record.peer_user_id)?;
        let viewed_at =
            (record.viewed_at > 0).then(|| clamp_future_timestamp(record.viewed_at, now_ms));
        let body = match EntryKind::parse(&record.kind)? {
            EntryKind::Message => EntryBody::Message {
                peer_user_id,
                viewed_at,
                text: record.content,
            },
            EntryKind::Pix => EntryBody::Pix {
                peer_user_id,
                viewed_at,
                attachment: StoredAttachment::from_proto(&record.attachment?)?,
                caption: non_empty(record.caption),
                caption_meta: non_empty(record.caption_meta),
                display_duration: display_duration_from_wire(record.display_duration_secs),
            },
            EntryKind::Story => return None,
        };
        Some(Self {
            wire_id: non_blank(record.id)?,
            author_user_id: non_blank(record.author_user_id)?,
            sent_at: clamp_future_timestamp(record.sent_at, now_ms),
            body,
        })
    }

    pub fn from_story_record(record: StoredStoryRecord, now_ms: i64) -> Option<Self> {
        Some(Self {
            wire_id: non_blank(record.id)?,
            author_user_id: non_blank(record.author_user_id)?,
            sent_at: clamp_future_timestamp(record.sent_at, now_ms),
            body: EntryBody::Story {
                content: record.content,
                attachment: record
                    .attachment
                    .as_ref()
                    .and_then(StoredAttachment::from_proto),
                caption_meta: non_empty(record.caption_meta),
            },
        })
    }

    /// `None` until its attachment is uploaded.
    pub fn into_record(self) -> Option<EntryRecord> {
        let (id, author_user_id) = (self.wire_id, self.author_user_id);
        let sent_at = self.sent_at.max(0) as u64;
        let kind = self.body.kind().as_str().to_owned();
        Some(match self.body {
            EntryBody::Message {
                peer_user_id,
                viewed_at,
                text,
            } => EntryRecord::Message(StoredMessageRecord {
                id,
                peer_user_id,
                kind,
                author_user_id,
                sent_at,
                viewed_at: viewed_at.unwrap_or(0).max(0) as u64,
                content: text,
                ..Default::default()
            }),
            EntryBody::Pix {
                peer_user_id,
                viewed_at,
                attachment,
                caption,
                caption_meta,
                display_duration,
            } => EntryRecord::Message(StoredMessageRecord {
                id,
                peer_user_id,
                kind,
                author_user_id,
                sent_at,
                viewed_at: viewed_at.unwrap_or(0).max(0) as u64,
                content: String::new(),
                attachment: Some(attachment.to_proto()?),
                caption: caption.unwrap_or_default(),
                caption_meta: caption_meta.unwrap_or_default(),
                display_duration_secs: display_duration.max(0) as u32,
            }),
            EntryBody::Story {
                content,
                attachment,
                caption_meta,
            } => EntryRecord::Story(StoredStoryRecord {
                id,
                author_user_id,
                sent_at,
                content,
                attachment: match attachment {
                    Some(attachment) => Some(attachment.to_proto()?),
                    None => None,
                },
                caption_meta: caption_meta.unwrap_or_default(),
            }),
        })
    }
}

/// An entry in a history snapshot, which lists stories apart from messages.
pub enum EntryRecord {
    Message(StoredMessageRecord),
    Story(StoredStoryRecord),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEntry {
    /// Assigned by this device's database.
    pub id: i64,
    pub entry: Entry,
    /// `None` unless this device sent the entry to somebody else.
    pub delivery: Option<DeliveryStatus>,
}

impl StoredEntry {
    /// `None` for a story, which belongs to no conversation.
    pub fn into_conversation(self) -> Option<ConversationItem> {
        let (peer_user_id, viewed_at, content) = match self.entry.body {
            EntryBody::Message {
                peer_user_id,
                viewed_at,
                text,
            } => (
                peer_user_id,
                viewed_at,
                ConversationContent::Message { text },
            ),
            EntryBody::Pix {
                peer_user_id,
                viewed_at,
                attachment,
                caption,
                caption_meta,
                display_duration,
            } => (
                peer_user_id,
                viewed_at,
                ConversationContent::Pix {
                    media_type: attachment.media_type,
                    caption,
                    caption_meta,
                    display_duration,
                },
            ),
            EntryBody::Story { .. } => return None,
        };
        Some(ConversationItem {
            id: self.id,
            peer_user_id,
            author_user_id: self.entry.author_user_id,
            sent_at: self.entry.sent_at,
            viewed_at,
            content,
            delivery: self.delivery,
        })
    }

    pub fn into_story(self) -> Option<StoryItem> {
        let EntryBody::Story {
            content,
            attachment,
            caption_meta,
        } = self.entry.body
        else {
            return None;
        };
        Some(StoryItem {
            id: self.id,
            author_user_id: self.entry.author_user_id,
            sent_at: self.entry.sent_at,
            content,
            media_type: attachment.map(|a| a.media_type),
            caption_meta,
            delivery: self.delivery,
        })
    }
}

pub fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

pub fn non_blank(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}
