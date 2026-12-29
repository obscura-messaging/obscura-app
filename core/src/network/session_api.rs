use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::auth::{AuthManager, TokenStatus};
use crate::crypto::prekeys::{PreKeyBundleJson, PreKeyCounts, PreKeyUploadJson};
use crate::error::ObscuraError;
use crate::network::http::{HttpClient, OCTET_STREAM, PROTOBUF, Request, url_encode};
use crate::types::PushPlatform;
use crate::wire::uuid_codec::is_uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnDevice {
    pub device_id: String,
    pub name: Option<String>,
    pub is_primary: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOwnDevice {
    device_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    is_primary: bool,
}

#[derive(Deserialize)]
struct RawDevicesWrapper {
    devices: Vec<RawOwnDevice>,
}

#[derive(Deserialize)]
struct PreKeyBundlesWrapper {
    bundles: Vec<PreKeyBundleJson>,
}

#[derive(Deserialize)]
struct GatewayTicketResponse {
    ticket: String,
}

#[derive(Deserialize)]
struct AttachmentUploadResponse {
    id: String,
}

/// The calls that need a session; renews its token when the server turns it down.
#[derive(Clone)]
pub struct SessionApi {
    http: HttpClient,
    auth: Arc<AuthManager>,
}

impl SessionApi {
    pub fn new(http: HttpClient, auth: Arc<AuthManager>) -> Self {
        Self { http, auth }
    }

    pub async fn register_push_token(
        &self,
        push_token: &str,
        platform: PushPlatform,
    ) -> Result<(), ObscuraError> {
        let body = json!({
            "token": push_token,
            "platform": platform.as_str(),
        });
        self.send(Request::new("PUT", "/v1/push-token").json(&body)?)
            .await?;
        Ok(())
    }

    pub async fn upload_pre_keys(&self, keys: &PreKeyUploadJson) -> Result<(), ObscuraError> {
        self.send(Request::new("POST", "/v1/keys").json(keys)?)
            .await?;
        Ok(())
    }

    pub async fn fetch_pre_key_counts(&self) -> Result<PreKeyCounts, ObscuraError> {
        let bytes = self.send(Request::new("GET", "/v1/keys")).await?;
        serde_json::from_slice(&bytes)
            .map_err(|e| ObscuraError::protocol(format!("Invalid JSON response for /v1/keys: {e}")))
    }

    pub async fn fetch_pre_key_bundles(
        &self,
        user_id: &str,
    ) -> Result<Vec<PreKeyBundleJson>, ObscuraError> {
        let path = format!("/v1/keys/{}", url_encode(user_id));
        let bytes = self.send(Request::new("GET", &path)).await?;
        let wrapper: PreKeyBundlesWrapper = serde_json::from_slice(&bytes).map_err(|e| {
            ObscuraError::protocol(format!("Invalid JSON response for /v1/keys: {e}"))
        })?;
        Ok(wrapper.bundles)
    }

    pub async fn fetch_pre_key_bundle(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<PreKeyBundleJson, ObscuraError> {
        let path = format!(
            "/v1/keys/{}/devices/{}",
            url_encode(user_id),
            url_encode(device_id)
        );
        let bytes = self.send(Request::new("GET", &path)).await?;
        serde_json::from_slice(&bytes)
            .map_err(|e| ObscuraError::protocol(format!("Invalid JSON response for /v1/keys: {e}")))
    }

    pub async fn fetch_own_devices(&self) -> Result<Vec<OwnDevice>, ObscuraError> {
        let bytes = self.send(Request::new("GET", "/v1/devices")).await?;
        let wrapper: RawDevicesWrapper = serde_json::from_slice(&bytes).map_err(|e| {
            ObscuraError::protocol(format!("Invalid JSON response for /v1/devices: {e}"))
        })?;
        let list: Vec<OwnDevice> = wrapper
            .devices
            .into_iter()
            .map(|d| OwnDevice {
                device_id: d.device_id,
                name: d.name,
                is_primary: d.is_primary,
            })
            .collect();
        let mut seen = std::collections::HashSet::new();
        let mut primary_count = 0usize;
        for d in &list {
            if !is_uuid(&d.device_id) || !seen.insert(d.device_id.clone()) {
                return Err(ObscuraError::protocol("Invalid device list"));
            }
            if d.is_primary {
                primary_count += 1;
            }
        }
        if primary_count > 1 {
            return Err(ObscuraError::protocol("Invalid device list"));
        }
        Ok(list)
    }

    pub async fn delete_device(&self, device_id: &str) -> Result<(), ObscuraError> {
        let path = format!("/v1/devices/{}", url_encode(device_id));
        self.send(Request::new("DELETE", &path)).await?;
        Ok(())
    }

    pub async fn approve_link_session(&self, id: &str, body: Vec<u8>) -> Result<(), ObscuraError> {
        let path = format!("/v1/link-sessions/{}", url_encode(id));
        self.send(Request::new("PUT", &path).body(OCTET_STREAM, body))
            .await?;
        Ok(())
    }

    pub async fn send_message(&self, protobuf: Vec<u8>) -> Result<Vec<u8>, ObscuraError> {
        let idempotency_key = Uuid::new_v4().to_string();
        self.send(
            Request::new("POST", "/v1/messages")
                .body(PROTOBUF, protobuf)
                .header("Idempotency-Key", &idempotency_key),
        )
        .await
    }

    pub async fn upload_attachment(&self, blob: Vec<u8>) -> Result<String, ObscuraError> {
        let bytes = self
            .send(Request::new("POST", "/v1/attachments").body(OCTET_STREAM, blob))
            .await?;
        parse_attachment_id(&bytes)
    }

    pub async fn fetch_attachment(&self, id: &str) -> Result<Vec<u8>, ObscuraError> {
        let path = format!("/v1/attachments/{}", url_encode(id));
        self.send(Request::new("GET", &path)).await
    }

    /// Where to open the gateway socket; the ticket in it works once.
    pub async fn gateway_url(&self) -> Result<String, ObscuraError> {
        self.auth.require_fresh_token().await?;
        let bytes = self
            .send(Request::new("POST", "/v1/gateway/ticket").json(&json!({}))?)
            .await?;
        let resp: GatewayTicketResponse = serde_json::from_slice(&bytes).map_err(|e| {
            ObscuraError::protocol(format!("Invalid JSON response for /v1/gateway/ticket: {e}"))
        })?;
        if resp.ticket.trim().is_empty() {
            return Err(ObscuraError::protocol("Invalid gateway ticket response"));
        }
        Ok(self.http.gateway_url(&resp.ticket))
    }

    async fn send(&self, request: Request<'_>) -> Result<Vec<u8>, ObscuraError> {
        let token = self.auth.require_credentials()?.token;
        let result = self.http.exchange(&request, Some(&token)).await;
        if !matches!(result, Err(ObscuraError::Http { status: 401, .. })) {
            return Ok(result?.1);
        }
        match self.auth.refresh().await? {
            TokenStatus::Rejected => Err(ObscuraError::NotAuthenticated),
            TokenStatus::Unavailable => Ok(result?.1),
            TokenStatus::Fresh => {
                let token = self.auth.require_credentials()?.token;
                Ok(self.http.exchange(&request, Some(&token)).await?.1)
            }
        }
    }
}

fn parse_attachment_id(bytes: &[u8]) -> Result<String, ObscuraError> {
    let resp: AttachmentUploadResponse = serde_json::from_slice(bytes).map_err(|e| {
        ObscuraError::protocol(format!("Invalid JSON response for /v1/attachments: {e}"))
    })?;
    if resp.id.trim().is_empty() {
        return Err(ObscuraError::protocol("Invalid attachment response"));
    }
    Ok(resp.id)
}
