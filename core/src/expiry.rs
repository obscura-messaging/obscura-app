use std::path::Path;

use crate::crypto::attachment;
use crate::error::ObscuraError;
use crate::store::{DbHandle, content_store};

/// Erases what has expired and what nothing refers to any more.
pub(crate) async fn sweep(
    db: &DbHandle,
    cache_dir: Option<&Path>,
    now: i64,
    log: impl Fn(String),
) -> Result<(), ObscuraError> {
    let unused = db
        .write_tx(move |ctx| content_store::sweep_expired_in_tx(ctx, now))
        .await?;
    // Without the cache, as in the iOS notification extension, the files cannot be deleted, so
    // their attachments have to stay known.
    if let Some(dir) = cache_dir {
        for id in unused {
            if let Err(e) = attachment::purge_cached(dir, &id) {
                log(format!("SWEEP failed to purge cached attachment {id}: {e}"));
                continue;
            }
            db.write_tx(move |ctx| content_store::remove_unused_attachment(ctx.conn, &id))
                .await?;
        }
    }
    // Last, so that what was deleted, attachment keys included, does not linger in the WAL.
    db.compact().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{Entry, EntryBody};
    use crate::types::{MediaType, StoredAttachment};

    #[tokio::test]
    async fn an_attachment_stays_known_until_its_cached_file_can_be_deleted() {
        let db = DbHandle::open(None, &[], None).unwrap();
        db.write_tx(|ctx| {
            let entry = Entry {
                wire_id: "story".to_owned(),
                author_user_id: "bob".to_owned(),
                sent_at: 1,
                body: EntryBody::Story {
                    content: String::new(),
                    attachment: Some(StoredAttachment {
                        id: "a".to_owned(),
                        server_id: Some("a".to_owned()),
                        content_key: vec![1; 32],
                        nonce: vec![2; 12],
                        media_type: MediaType::Photo,
                    }),
                    caption_meta: None,
                },
            };
            content_store::insert_entry(ctx.conn, &entry)
        })
        .await
        .unwrap();
        let cache = tempfile::tempdir().unwrap();
        for (cache_dir, left) in [(None, 1), (Some(cache.path()), 0)] {
            sweep(&db, cache_dir, i64::MAX, |_| ()).await.unwrap();
            let known: i64 = db
                .read(|conn| {
                    Ok(conn.query_row("SELECT count(*) FROM attachments", [], |r| r.get(0))?)
                })
                .await
                .unwrap();
            assert_eq!(known, left);
        }
        db.shutdown().await;
    }
}
