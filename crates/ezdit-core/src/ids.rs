//! Identifiers used across the workspace.
//!
//! The TypeScript schema stores ids as plain strings. Rust uses transparent newtypes so a
//! [`ClipId`] can never be passed where a [`TrackId`] is expected while JSON stays identical.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::Deref;

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Borrows the id as a string slice.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Returns the owned inner string.
            #[must_use]
            pub fn into_string(self) -> String {
                self.0
            }

            /// Returns `true` when the id is empty.
            #[must_use]
            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl Deref for $name {
            type Target = str;

            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

string_id! {
    /// Identifies a project document.
    ProjectId
}

string_id! {
    /// Identifies a track inside a project.
    TrackId
}

string_id! {
    /// Identifies a clip inside a track.
    ClipId
}

string_id! {
    /// Identifies a media source, also the key used by the frame source seam.
    AssetId
}

string_id! {
    /// Identifies a media asset entry in the project bundle.
    MediaAssetId
}

string_id! {
    /// Identifies a caption block.
    CaptionId
}

string_id! {
    /// Identifies a zoom block on the Effects lane.
    ZoomId
}

string_id! {
    /// Identifies a blur / redaction block.
    BlurBlockId
}

string_id! {
    /// Identifies a camera fullscreen / spotlight segment on the Effects lane.
    CameraFocusId
}

string_id! {
    /// Identifies a keystroke chip on the Keys lane.
    KeystrokeId
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_is_transparent() {
        let id = ClipId::from("clip-screen");
        let json = serde_json::to_string(&id).expect("serialises");
        assert_eq!(json, "\"clip-screen\"");
        let parsed: ClipId = serde_json::from_str(&json).expect("deserialises");
        assert_eq!(parsed, id);
    }

    #[test]
    fn ids_do_not_mix() {
        // Compiles only because the test never assigns one id type to the other.
        let clip = ClipId::from("a");
        let track = TrackId::from("a");
        assert_eq!(clip.as_str(), track.as_str());
    }
}
