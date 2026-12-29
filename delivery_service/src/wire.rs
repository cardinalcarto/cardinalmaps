//! The only JSON fields that may accompany an opaque MLS payload.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{Error, Result};

pub(crate) fn parse<T: DeserializeOwned>(json: &[u8]) -> Result<T> {
    serde_json::from_slice(json).map_err(|_| Error::Invalid)
}

pub(crate) fn id(text: &str) -> Result<&str> {
    hex_id(text, 32)
}

pub(crate) fn installation(text: &str) -> Result<&str> {
    hex_id(text, 64)
}

fn hex_id(text: &str, len: usize) -> Result<&str> {
    if text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(text)
    } else {
        Err(Error::Invalid)
    }
}

pub(crate) fn binary(text: &str, max: usize) -> Result<Vec<u8>> {
    if text.is_empty() || text.len() > max.div_ceil(3) * 4 {
        return Err(Error::Invalid);
    }
    let body = URL_SAFE_NO_PAD.decode(text).map_err(|_| Error::Invalid)?;
    if body.len() > max {
        return Err(Error::Invalid);
    }
    Ok(body)
}

pub(crate) fn encoded(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn role(text: &str) -> Result<&str> {
    match text {
        "viewer" | "admin" => Ok(text),
        _ => Err(Error::Invalid),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationId {
    pub map: String,
    pub op: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Close {
    pub map: String,
    pub op: String,
    pub expected: i64,
}

#[derive(Deserialize)]
pub(crate) struct Append {
    pub map: String,
    pub expected: i64,
    pub op: String,
    pub body: String,
    #[serde(flatten)]
    pub event: Event,
}

// Only event metadata is serialized to jsonb. The three MLS messages in
// an admission use the same payload storage as every other message.
#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Event {
    Edit {},
    Profile {},
    Link {
        invite: String,
        previous: Option<String>,
        verifier: String,
    },
    Admit {
        request: String,
        target: String,
        role: String,
        #[serde(skip_serializing)]
        welcome: String,
        #[serde(skip_serializing)]
        snapshot: String,
    },
    Remove {
        target: String,
    },
    Role {
        target: String,
        role: String,
    },
    Leave {},
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fetch {
    pub map: String,
    pub after: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Join {
    pub map: String,
    pub invite: String,
    pub request: String,
    pub package: String,
    pub proof: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Waiting {
    pub map: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequestId {
    pub map: String,
    pub request: String,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Report {
    // Keep existing operation reports metadata-only. A whole-map case
    // cannot nominate a person, event or list as the offender.
    Operation {
        map: String,
        op: String,
        reason: String,
    },
    Map {
        map: String,
        submission: String,
        reason: String,
        #[serde(default)]
        details: String,
    },
}

// Match the mobile client's multiline text policy. In particular, avoid
// embedded NULs in JSONB and terminal controls in an operator's inbox.
pub(crate) fn valid_details(text: &str) -> bool {
    text.len() <= 4096 && !text.chars().any(|ch| {
        (ch.is_control() && ch != '\n') ||
            matches!(ch,'\u{061c}' | '\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_shapes_and_encoding() {
        assert!(
            parse::<Append>(
                br#"{"map":"m","op":"a","expected":0,"body":"b","kind":"profile","role":"admin"}"#
            )
            .is_err()
        );
        assert!(
            parse::<Report>(br#"{"map":"m","op":"a","reason":"other","details":"private"}"#)
                .is_err()
        );
        assert!(
            parse::<Append>(br#"{"map":"m","op":"a","expected":0,"body":"b","kind":"leave"}"#)
                .is_ok()
        );
        assert!(id("0123456789abcdef0123456789abcdef").is_ok());
        assert!(id("0123456789ABCDEF0123456789ABCDEF").is_err());
        assert!(id("a").is_err());
        assert_eq!(binary("_w", 1).unwrap(), vec![255]);
        for invalid in ["", "_w==", "/w", "_y", "_wA"] {
            assert!(binary(invalid, 1).is_err());
        }
    }
}
