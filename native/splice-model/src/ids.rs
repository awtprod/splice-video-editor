//! Typed identifiers: a clip id, a media id, a link group and a marker id are different kinds of
//! string, so one cannot be passed where another is expected.
//!
//! Each is an `Arc<str>`: cloning a clip (every edit clones the clips it changes) shares the id
//! text instead of copying it. Each reads as a `&str` (`Deref`, `Borrow<str>`), so a map keyed by
//! one can be searched with a plain `&str`, and each compares equal to a `str` or `String`. On disk
//! each is a plain JSON string.

use std::borrow::Borrow;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(Arc<str>);

        impl $name {
            /// The id text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl Deref for $name {
            type Target = str;
            fn deref(&self) -> &str {
                &self.0
            }
        }
        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(&*self.0, f)
            }
        }
        impl From<&str> for $name {
            fn from(text: &str) -> $name {
                $name(Arc::from(text))
            }
        }
        impl From<String> for $name {
            fn from(text: String) -> $name {
                $name(Arc::from(text))
            }
        }
        impl From<&String> for $name {
            fn from(text: &String) -> $name {
                $name(Arc::from(text.as_str()))
            }
        }
        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0.to_string()
            }
        }
        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                &*self.0 == other
            }
        }
        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                &*self.0 == *other
            }
        }
        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                *self.0 == **other
            }
        }
        impl PartialEq<$name> for str {
            fn eq(&self, other: &$name) -> bool {
                self == &*other.0
            }
        }
        impl PartialEq<$name> for &str {
            fn eq(&self, other: &$name) -> bool {
                *self == &*other.0
            }
        }
        impl PartialEq<$name> for String {
            fn eq(&self, other: &$name) -> bool {
                **self == *other.0
            }
        }
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<$name, D::Error> {
                Ok($name(Arc::<str>::deserialize(deserializer)?))
            }
        }
    };
}

id_type!(
    /// A clip's id, unique in its sequence.
    ClipId
);
id_type!(
    /// A media pool item's id, unique in the project.
    MediaId
);
id_type!(
    /// A link group: clips that share one move and trim together (a picture and its sound).
    LinkGroupId
);
id_type!(
    /// A marker's id.
    MarkerId
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn ids_read_as_text_and_stay_apart() {
        let id = ClipId::from("v1");
        assert_eq!(id, "v1");
        assert_eq!("v1", id);
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"v1\"");
        assert_eq!(serde_json::from_str::<ClipId>("\"v1\"").unwrap(), id);
        let by_id: HashMap<ClipId, usize> = [(id.clone(), 0)].into();
        assert_eq!(by_id.get("v1"), Some(&0));
        // A clone shares the text.
        assert!(std::ptr::eq(id.as_str(), id.clone().as_str()));
    }
}
