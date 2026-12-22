//! Obscura Rust Core (`obscura-core`): full client implementation exported via UniFFI.

// Without SQLCipher, `PRAGMA key` is silently ignored and the database is plaintext.
#[cfg(not(any(feature = "sqlcipher-openssl", feature = "sqlcipher-commoncrypto")))]
compile_error!("enable one SQLCipher crypto feature: sqlcipher-openssl or sqlcipher-commoncrypto");
#[cfg(all(feature = "sqlcipher-openssl", feature = "sqlcipher-commoncrypto"))]
compile_error!("sqlcipher-openssl and sqlcipher-commoncrypto are mutually exclusive");

pub mod proto {
    pub mod server {
        include!(concat!(env!("OUT_DIR"), "/obscura.v1.rs"));
    }
    pub mod client {
        include!(concat!(env!("OUT_DIR"), "/obscura.client.v1.rs"));
    }
}

pub mod auth;
pub mod client;
pub mod crypto;
pub mod error;
pub mod lifecycle;
pub mod media;
pub mod messaging;
pub mod network;
pub mod redact;
pub mod runtime;
pub mod session_manager;
pub mod store;
pub mod types;
pub mod wire;

pub use auth::validate_username;
pub use client::ObscuraClient;
pub use crypto::link::link_code_device_name;
pub use error::{ObscuraError, error_code, error_message};
pub use lifecycle::{GenericNotice, PushDrainOutcome};
pub use network::transport::{
    ClientEventListener, HttpRequest, HttpResponse, ObscuraLogger, PersistedSession,
    SessionStorage, Transport, WebSocketHandle, WebSocketSink,
};
pub use session_manager::{
    AccountStorageHost, SessionManager, SessionManagerConfig, SessionManagerListener,
};
pub use types::{
    AttachmentRef, AuthState, CaptureResult, ConnectionState, ConversationContent,
    ConversationItem, DeviceInfo, EntryModel, Friend, FriendIdentity, FriendStatus,
    IdentityVerification, LinkRequest, LoginScenario, MediaType, ObscuraClientConfig, ProfileItem,
    PushPlatform, StoryItem, SubmissionResult, SubmissionStatus, TypingState,
};

/// Best-effort removal of orphaned regular files in `processed_dir` older than `max_age_secs`.
#[uniffi::export]
pub fn sweep_processed_cache(processed_dir: String, max_age_secs: u64) {
    crypto::attachment::sweep_processed_cache(std::path::Path::new(&processed_dir), max_age_secs);
}

uniffi::setup_scaffolding!("obscura_core");
