use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;

use crate::error::ObscuraError;
use crate::network::transport::{HttpRequest, Transport};

const MAX_RETRIES: u32 = 2;
const MAX_RETRY_AFTER_S: i64 = 10;

pub const OCTET_STREAM: &str = "application/octet-stream";
pub const PROTOBUF: &str = "application/x-protobuf";

pub struct Request<'a> {
    method: &'a str,
    path: &'a str,
    headers: Vec<(&'a str, &'a str)>,
    body: Option<Vec<u8>>,
}

impl<'a> Request<'a> {
    pub fn new(method: &'a str, path: &'a str) -> Self {
        Self {
            method,
            path,
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn header(mut self, name: &'a str, value: &'a str) -> Self {
        self.headers.push((name, value));
        self
    }

    pub fn body(mut self, content_type: &'a str, body: Vec<u8>) -> Self {
        self.body = Some(body);
        self.header("Content-Type", content_type)
    }

    pub fn json(self, body: &impl Serialize) -> Result<Self, ObscuraError> {
        let bytes = serde_json::to_vec(body)
            .map_err(|e| ObscuraError::protocol(format!("Failed to serialize JSON: {e}")))?;
        Ok(self.body("application/json", bytes))
    }
}

/// Talks to the server without knowing about sessions; waits out short rate limits.
#[derive(Clone)]
pub struct HttpClient {
    base_url: String,
    transport: Arc<dyn Transport>,
}

impl HttpClient {
    pub fn new(base_url: &str, transport: Arc<dyn Transport>) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            transport,
        }
    }

    /// The status and body of a successful response.
    pub async fn exchange(
        &self,
        request: &Request<'_>,
        bearer: Option<&str>,
    ) -> Result<(u16, Vec<u8>), ObscuraError> {
        let mut headers: HashMap<String, String> = request
            .headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        if let Some(token) = bearer {
            headers.insert("Authorization".to_owned(), format!("Bearer {token}"));
        }

        let mut retries = 0;
        loop {
            let response = self
                .transport
                .execute(HttpRequest {
                    method: request.method.to_owned(),
                    url: format!("{}{}", self.base_url, request.path),
                    headers: headers.clone(),
                    body: request.body.clone(),
                })
                .await?;
            if (200..=299).contains(&response.status) {
                return Ok((response.status, response.body));
            }
            match retry_delay(response.retry_after.as_deref()) {
                Some(delay) if matches!(response.status, 429 | 503) && retries < MAX_RETRIES => {
                    retries += 1;
                    tokio::time::sleep(delay).await;
                }
                _ => {
                    return Err(ObscuraError::Http {
                        status: response.status,
                        body: String::from_utf8_lossy(&response.body).into_owned(),
                    });
                }
            }
        }
    }

    pub fn gateway_url(&self, ticket: &str) -> String {
        let ws_base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            self.base_url.clone()
        };
        format!("{ws_base}/v1/gateway?ticket={}", url_encode(ticket))
    }
}

/// None if the server asks for a longer wait than a caller should sit through.
fn retry_delay(header: Option<&str>) -> Option<Duration> {
    let seconds = header
        .map(str::trim)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    (seconds <= MAX_RETRY_AFTER_S).then(|| Duration::from_secs(seconds as u64))
}

pub fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push_str(&format!("{b:02X}"));
            }
        }
    }
    out
}
