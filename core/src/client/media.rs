use crate::crypto::attachment;
use crate::error::ObscuraError;
use crate::media;
use crate::store::content_store;
use crate::types::{MediaType, StoredAttachment};

use super::ObscuraClient;

#[derive(Debug, Clone)]
pub struct AttachmentUpload {
    pub id: String,
    pub content_key: Vec<u8>,
    pub nonce: Vec<u8>,
}

impl AttachmentUpload {
    pub fn into_stored(self, media_type: MediaType) -> StoredAttachment {
        StoredAttachment {
            id: self.id,
            content_key: self.content_key,
            nonce: self.nonce,
            media_type,
        }
    }
}

impl ObscuraClient {
    pub(super) async fn download_attachment_to_cache_impl(
        &self,
        entry_id: String,
    ) -> Result<String, ObscuraError> {
        let dir = self
            .attachment_cache_dir
            .as_ref()
            .ok_or_else(|| ObscuraError::invalid_arg("attachmentCacheDir is not configured"))?
            .clone();
        let now = (self.clock)();
        let eid = entry_id.clone();
        let att = self
            .db
            .read(move |conn| content_store::get_attachment(conn, &eid, now))
            .await?
            .ok_or_else(|| ObscuraError::invalid_arg("No attachment for this entry"))?;

        if let Some(cached) = attachment::read_cached(&dir, &att.id) {
            return Ok(cached.to_string_lossy().into_owned());
        }

        let data = self
            .download_decrypted_attachment(&att.id, &att.content_key, &att.nonce)
            .await?;
        let written = attachment::write_cached(&dir, &att.id, &data)?;

        // The entry may have expired, and the sweep may already have purged
        // this id, while the download was in flight. Nothing would remove a
        // file written after that purge, so check again and remove it here.
        let now = (self.clock)();
        let eid = entry_id.clone();
        let still_live = self
            .db
            .read(move |conn| content_store::get_attachment(conn, &eid, now))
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

    pub async fn upload_attachment_bytes(
        &self,
        plaintext: &[u8],
    ) -> Result<AttachmentUpload, ObscuraError> {
        self.require_fresh_token().await?;
        let encrypted = attachment::encrypt(plaintext)?;
        let id = self.api.upload_attachment(encrypted.ciphertext).await?;
        Ok(AttachmentUpload {
            id,
            content_key: encrypted.content_key.to_vec(),
            nonce: encrypted.nonce.to_vec(),
        })
    }

    pub async fn upload_attachment_path(
        &self,
        file_path: &str,
        media_type: MediaType,
    ) -> Result<AttachmentUpload, ObscuraError> {
        let file = std::fs::read(file_path)
            .map_err(|e| ObscuraError::storage(format!("Failed to read capture file: {e}")))?;
        let plaintext = match media_type {
            MediaType::Photo => media::strip_jpeg_metadata(&file)?,
            // mp4/mov metadata atoms (creation time, location) are not stripped yet.
            MediaType::Video => file,
        };
        self.upload_attachment_bytes(&plaintext).await
    }

    pub async fn download_decrypted_attachment(
        &self,
        id: &str,
        content_key: &[u8],
        nonce: &[u8],
    ) -> Result<Vec<u8>, ObscuraError> {
        self.require_fresh_token().await?;
        let ciphertext = self.api.fetch_attachment(id).await?;
        attachment::decrypt(&ciphertext, content_key, nonce)
    }
}
