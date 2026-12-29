use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::crypto::prekeys::DeviceKeysJson;
use crate::error::ObscuraError;
use crate::network::http::{HttpClient, Request, url_encode};
use crate::wire::uuid_codec::is_uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthResponse {
    pub token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub user_id: String,
    pub device_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAuthResponse {
    #[serde(default)]
    token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    expires_at: i64,
    #[serde(default)]
    user_id: String,
    #[serde(default)]
    device_id: String,
}

impl AuthResponse {
    pub fn from_json(bytes: &[u8]) -> Result<Self, ObscuraError> {
        let raw: RawAuthResponse = serde_json::from_slice(bytes)
            .map_err(|e| ObscuraError::protocol(format!("Invalid auth response: {e}")))?;
        if raw.token.trim().is_empty()
            || raw.refresh_token.trim().is_empty()
            || raw.expires_at <= 0
            || !is_uuid(&raw.user_id)
            || !is_uuid(&raw.device_id)
        {
            return Err(ObscuraError::protocol("Invalid auth response"));
        }
        Ok(Self {
            token: raw.token,
            refresh_token: raw.refresh_token,
            expires_at: raw.expires_at,
            user_id: raw.user_id,
            device_id: raw.device_id,
        })
    }
}

#[derive(Serialize)]
struct RegisterOrResetRequest<'a> {
    username: &'a str,
    password: &'a str,
    name: &'a str,
    #[serde(flatten)]
    keys: &'a DeviceKeysJson,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProvisionDeviceRequest<'a> {
    name: &'a str,
    link_session_id: &'a str,
    #[serde(flatten)]
    keys: &'a DeviceKeysJson,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkSession {
    pub id: String,
    #[serde(rename = "userId")]
    pub user_id: String,
    #[serde(rename = "expiresAt")]
    pub expires_at: i64,
}

/// The calls that start, renew or end a session, and so cannot rely on one.
#[derive(Clone)]
pub struct AuthApi {
    http: HttpClient,
}

impl AuthApi {
    pub fn new(http: HttpClient) -> Self {
        Self { http }
    }

    pub async fn register_user(
        &self,
        username: &str,
        password: &str,
        name: &str,
        keys: &DeviceKeysJson,
    ) -> Result<AuthResponse, ObscuraError> {
        let body = RegisterOrResetRequest {
            username,
            password,
            name,
            keys,
        };
        let bytes = self
            .send(Request::new("POST", "/v1/users").json(&body)?)
            .await?;
        AuthResponse::from_json(&bytes)
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
        device_id: &str,
    ) -> Result<AuthResponse, ObscuraError> {
        let body = json!({
            "username": username,
            "password": password,
            "deviceId": device_id,
        });
        let bytes = self
            .send(Request::new("POST", "/v1/session").json(&body)?)
            .await?;
        AuthResponse::from_json(&bytes)
    }

    pub async fn reset_account(
        &self,
        username: &str,
        password: &str,
        name: &str,
        keys: &DeviceKeysJson,
    ) -> Result<AuthResponse, ObscuraError> {
        let body = RegisterOrResetRequest {
            username,
            password,
            name,
            keys,
        };
        let bytes = self
            .send(Request::new("POST", "/v1/users/reset").json(&body)?)
            .await?;
        AuthResponse::from_json(&bytes)
    }

    pub async fn provision_device(
        &self,
        name: &str,
        keys: &DeviceKeysJson,
        link_session_id: &str,
    ) -> Result<AuthResponse, ObscuraError> {
        let body = ProvisionDeviceRequest {
            name,
            link_session_id,
            keys,
        };
        let bytes = self
            .send(Request::new("POST", "/v1/devices").json(&body)?)
            .await?;
        AuthResponse::from_json(&bytes)
    }

    pub async fn refresh_session(&self, refresh_token: &str) -> Result<AuthResponse, ObscuraError> {
        let body = json!({ "refreshToken": refresh_token });
        let bytes = self
            .send(Request::new("POST", "/v1/session/refresh").json(&body)?)
            .await?;
        AuthResponse::from_json(&bytes)
    }

    pub async fn create_link_session(
        &self,
        username: &str,
        password: &str,
    ) -> Result<LinkSession, ObscuraError> {
        let body = json!({ "username": username, "password": password });
        let bytes = self
            .send(Request::new("POST", "/v1/link-sessions").json(&body)?)
            .await?;
        let session: LinkSession = serde_json::from_slice(&bytes)
            .map_err(|_| ObscuraError::protocol("Invalid link session"))?;
        if session.id.trim().is_empty() || !is_uuid(&session.user_id) || session.expires_at <= 0 {
            return Err(ObscuraError::protocol("Invalid link session"));
        }
        Ok(session)
    }

    /// None until a primary has approved the link.
    pub async fn await_link_session(&self, id: &str) -> Result<Option<Vec<u8>>, ObscuraError> {
        let path = format!("/v1/link-sessions/{}", url_encode(id));
        let (status, body) = self
            .http
            .exchange(&Request::new("GET", &path), None)
            .await?;
        Ok((status != 204).then_some(body))
    }

    pub async fn logout(&self, bearer: &str) -> Result<(), ObscuraError> {
        self.http
            .exchange(&Request::new("DELETE", "/v1/session"), Some(bearer))
            .await?;
        Ok(())
    }

    async fn send(&self, request: Request<'_>) -> Result<Vec<u8>, ObscuraError> {
        Ok(self.http.exchange(&request, None).await?.1)
    }
}
