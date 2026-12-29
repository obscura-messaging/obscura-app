//! What JS calls the values that cross the bridge, so that both platforms say the same. The bridge
//! contract test compares these with the TypeScript unions.

use crate::types::{
    AuthState, ConnectionState, ContentKind, DeliveryStatus, FriendStatus, IdentityVerification,
    LoginScenario, MediaType,
};

macro_rules! js_names {
    ($($type:ident { $($variant:ident => $name:literal),+ $(,)? })+) => {$(
        #[uniffi::export]
        impl $type {
            pub fn js_name(&self) -> String {
                match self {
                    $(Self::$variant => $name,)+
                }
                .to_owned()
            }
        }
    )+};
}

js_names! {
    AuthState {
        LoggedOut => "loggedOut",
        Authenticated => "authenticated",
    }
    ConnectionState {
        Disconnected => "disconnected",
        Connecting => "connecting",
        Connected => "connected",
        Reconnecting => "reconnecting",
    }
    ContentKind {
        DirectMessage => "directMessage",
        Pix => "pix",
        Seen => "seen",
        Story => "story",
        Profile => "profile",
    }
    DeliveryStatus {
        Sending => "sending",
        Sent => "sent",
        Failed => "failed",
    }
    FriendStatus {
        PendingSent => "pending_sent",
        PendingReceived => "pending_received",
        Accepted => "accepted",
    }
    IdentityVerification {
        Unverified => "unverified",
        Verified => "verified",
        ChangedSinceVerified => "changedSinceVerified",
    }
    LoginScenario {
        ExistingDevice => "existingDevice",
        LinkRequired => "linkRequired",
        DeviceMismatch => "deviceMismatch",
        InvalidCredentials => "invalidCredentials",
    }
    MediaType {
        Photo => "photo",
        Video => "video",
    }
}
