use crate::crypto::attachment;
use crate::error::ObscuraError;
use crate::store::content_store;

use super::ObscuraClient;

#[uniffi::export(async_runtime = "tokio")]
impl ObscuraClient {
    pub async fn download_attachment_to_cache(
        &self,
        entry_id: i64,
    ) -> Result<String, ObscuraError> {
        let dir = self
            .attachment_cache_dir
            .as_ref()
            .ok_or_else(|| ObscuraError::invalid_arg("attachmentCacheDir is not configured"))?
            .clone();
        let now = (self.clock)();
        let (att, waiting) = self
            .db
            .read(move |conn| {
                let Some(att) = content_store::get_attachment(conn, entry_id, now)? else {
                    return Ok(None);
                };
                let waiting = content_store::get_ciphertext(conn, &att.id)?;
                Ok(Some((att, waiting)))
            })
            .await?
            .ok_or_else(|| ObscuraError::invalid_arg("No attachment for this entry"))?;

        if let Some(cached) = attachment::read_cached(&dir, &att.id) {
            return Ok(cached.to_string_lossy().into_owned());
        }

        let ciphertext = match (waiting, &att.server_id) {
            (Some(ciphertext), _) => ciphertext,
            (None, Some(server_id)) => self.fetch_ciphertext(server_id).await?,
            (None, None) => return Err(ObscuraError::storage("Attachment has no content")),
        };
        let data = attachment::decrypt(&ciphertext, &att.content_key, &att.nonce)?;
        let written = attachment::write_cached(&dir, &att.id, &data)?;

        // The entry may have expired, and the sweep may already have purged
        // this id, while the download was in flight. Nothing would remove a
        // file written after that purge, so check again and remove it here.
        let now = (self.clock)();
        let still_live = self
            .db
            .read(move |conn| content_store::get_attachment(conn, entry_id, now))
            .await?
            .is_some();
        if !still_live {
            if let Err(e) = attachment::purge_cached(&dir, &att.id) {
                self.log(format!(
                    "ATTACH failed to purge expired download {}: {e}",
                    att.id
                ));
            }
            return Err(ObscuraError::invalid_arg(format!(
                "Entry {entry_id} expired during download"
            )));
        }
        Ok(written.to_string_lossy().into_owned())
    }
}

impl ObscuraClient {
    pub(super) async fn fetch_ciphertext(&self, server_id: &str) -> Result<Vec<u8>, ObscuraError> {
        self.auth.require_fresh_token().await?;
        self.api.fetch_attachment(server_id).await
    }
}
