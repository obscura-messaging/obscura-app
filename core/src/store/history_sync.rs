use rusqlite::Connection;

use crate::entry::{Entry, EntryRecord, non_blank};
use crate::error::ObscuraError;
use crate::proto::client::EntrySnapshot;
use crate::store::content_store;
use crate::types::{ProfileItem, clamp_future_timestamp};

pub fn export_snapshot(
    conn: &Connection,
    now_ms: i64,
) -> Result<Option<EntrySnapshot>, ObscuraError> {
    let mut snapshot = EntrySnapshot {
        profiles: content_store::get_profiles(conn)?
            .iter()
            .map(ProfileItem::to_snapshot_record)
            .collect(),
        ..Default::default()
    };
    for stored in content_store::get_entries(conn, now_ms)? {
        match stored.entry.into_record() {
            Some(EntryRecord::Message(record)) => snapshot.messages.push(record),
            Some(EntryRecord::Story(record)) => snapshot.stories.push(record),
            // Still owed to every own device, this new one included.
            None => {}
        }
    }
    Ok((snapshot != EntrySnapshot::default()).then_some(snapshot))
}

pub fn import_snapshot(
    conn: &Connection,
    snapshot: EntrySnapshot,
    now_ms: i64,
) -> Result<(), ObscuraError> {
    let messages = snapshot
        .messages
        .into_iter()
        .filter_map(|r| Entry::from_message_record(r, now_ms));
    let stories = snapshot
        .stories
        .into_iter()
        .filter_map(|r| Entry::from_story_record(r, now_ms));
    for entry in messages.chain(stories) {
        content_store::insert_entry(conn, &entry)?;
    }
    for record in snapshot.profiles {
        let Some(user_id) = non_blank(record.user_id) else {
            continue;
        };
        let profile = ProfileItem {
            user_id,
            author_device_id: record.author_device_id,
            updated_at: clamp_future_timestamp(record.updated_at, now_ms),
            display_name: record.display_name,
            bio: record.bio,
        };
        content_store::upsert_profile_if_newer(conn, &profile)?;
    }
    Ok(())
}
