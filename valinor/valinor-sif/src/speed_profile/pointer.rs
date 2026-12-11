//! Pointers to speed profiles (see [`SpeedProfilePointer`]), and reading a file that may be
//! a profile or a pointer ([`SpeedProfileDocument`]).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{SpeedProfile, SpeedProfileError};

/// The `format` every pointer names.
pub const POINTER_FORMAT: &str = "valinor_speed_profile_pointer";
/// The pointer format's version, the only one this build reads.
pub const POINTER_VERSION: u32 = 1;
/// The longest `file` a pointer may name, in bytes.
pub const MAX_POINTER_FILE_BYTES: usize = 255;

/// A pointer to a speed profile file: a small file naming the profile file to load, so that a
/// job can publish dated profiles and move one name from one to the next.
///
/// The nightly job of `docs/traffic-priors-from-traces.md` writes each run's profile under a
/// name of its own (`2026-11-29.json`, say), then a pointer to it beside them; a server given
/// the pointer loads the file it names, and reloading finds a new run by reading the pointer
/// alone.
///
/// ```json
/// {"format": "valinor_speed_profile_pointer", "version": 1, "file": "2026-11-29.json"}
/// ```
///
/// - `file` is relative to the pointer's own location (a path's directory, or a URL's last
///   `/`). It is one or more segments separated by `/`, each of ASCII letters, digits, `.`,
///   `-`, and `_`, and none `.` or `..`, at most [`MAX_POINTER_FILE_BYTES`] in all: so it can't
///   leave the pointer's directory, and joins a path or a URL the same way, with nothing to
///   escape.
/// - Unknown keys are errors, as in a profile, so a pointer written for a later extension
///   can't be half read.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SpeedProfilePointer {
    file: String,
}

/// A failure to read or make a pointer.
#[derive(Debug, Error)]
pub enum PointerError {
    /// The JSON doesn't parse, or doesn't have the format's shape.
    #[error("parse the speed profile pointer: {0}")]
    Json(#[from] serde_json::Error),
    /// The file names another format.
    #[error("read the speed profile pointer: its format is {0:?}, not {POINTER_FORMAT:?}")]
    Format(String),
    /// The pointer is of a version this build doesn't read.
    #[error("read the speed profile pointer: version {0} isn't supported (only 1)")]
    Version(u32),
    /// The file it names isn't a relative name of the allowed form.
    #[error("read the speed profile pointer: its file {file:?} {problem}")]
    File { file: String, problem: &'static str },
}

/// A pointer as read (owned: a writer may escape characters, `/` as `\/` for one).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPointer {
    #[expect(dead_code, reason = "checked from the header")]
    format: String,
    #[expect(dead_code, reason = "checked from the header")]
    version: u32,
    file: String,
}

/// A pointer for writing.
#[derive(Serialize)]
struct WritePointer<'a> {
    format: &'static str,
    version: u32,
    file: &'a str,
}

/// What every file starts with.
#[derive(Deserialize)]
struct RawHeader {
    format: String,
    version: u32,
}

/// Why a pointer's `file` isn't allowed, if it isn't. An image's manifest names its files the
/// same way.
pub(super) fn file_problem(file: &str) -> Option<&'static str> {
    if file.is_empty() {
        return Some("is empty");
    }
    if file.len() > MAX_POINTER_FILE_BYTES {
        return Some("is longer than 255 bytes");
    }
    for segment in file.split('/') {
        if segment.is_empty() {
            return Some("has an empty segment (a leading, trailing, or double /)");
        }
        if segment == "." || segment == ".." {
            return Some("has a . or .. segment");
        }
        if !segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return Some("has a character other than ASCII letters, digits, ., -, _, and /");
        }
    }
    None
}

impl SpeedProfilePointer {
    /// A pointer to a file, relative to where the pointer will be.
    ///
    /// # Errors
    ///
    /// Fails if the name isn't of the allowed form (see [`SpeedProfilePointer`]).
    pub fn new(file: impl Into<String>) -> Result<Self, PointerError> {
        let file = file.into();
        match file_problem(&file) {
            Some(problem) => Err(PointerError::File { file, problem }),
            None => Ok(Self { file }),
        }
    }

    /// The file it names, relative to the pointer's location.
    #[inline]
    #[must_use]
    pub fn file(&self) -> &str {
        &self.file
    }

    /// Reads a pointer from its JSON.
    ///
    /// # Errors
    ///
    /// Fails if the JSON doesn't parse, names another format or version, has unknown keys, or
    /// names a file of a form that isn't allowed.
    pub fn from_json(json: &str) -> Result<Self, PointerError> {
        let header: RawHeader = serde_json::from_str(json)?;
        if header.format != POINTER_FORMAT {
            return Err(PointerError::Format(header.format));
        }
        if header.version != POINTER_VERSION {
            return Err(PointerError::Version(header.version));
        }
        let raw: RawPointer = serde_json::from_str(json)?;
        Self::new(raw.file)
    }

    /// The pointer as JSON, on one line, which reads back as the same pointer.
    ///
    /// # Errors
    ///
    /// Only if `serde_json` fails to write, which it doesn't for a pointer.
    pub fn to_json(&self) -> Result<String, PointerError> {
        Ok(serde_json::to_string(&WritePointer {
            format: POINTER_FORMAT,
            version: POINTER_VERSION,
            file: &self.file,
        })?)
    }
}

/// A file a server may be given as its speed profile: a profile, or a pointer to one.
#[derive(Clone, Debug, PartialEq)]
pub enum SpeedProfileDocument {
    Profile(Box<SpeedProfile>),
    Pointer(SpeedProfilePointer),
}

/// A failure to read a profile or a pointer.
#[derive(Debug, Error)]
pub enum DocumentError {
    /// It names the profile format, and isn't a valid profile.
    #[error(transparent)]
    Profile(#[from] SpeedProfileError),
    /// It names the pointer format, and isn't a valid pointer.
    #[error(transparent)]
    Pointer(#[from] PointerError),
}

impl SpeedProfileDocument {
    /// Reads a profile or a pointer, by the `format` the JSON names.
    ///
    /// # Errors
    ///
    /// As [`SpeedProfile::from_json`] for anything but a pointer (another format included),
    /// and as [`SpeedProfilePointer::from_json`] for a pointer.
    pub fn from_json(json: &str) -> Result<Self, DocumentError> {
        // Only the header, which a profile reads again (a profile is checked strictly as a
        // whole, so this costs no more than a small parse).
        let format = serde_json::from_str::<RawHeader>(json)
            .ok()
            .map(|h| h.format);
        if format.as_deref() == Some(POINTER_FORMAT) {
            return Ok(Self::Pointer(SpeedProfilePointer::from_json(json)?));
        }
        Ok(Self::Profile(Box::new(SpeedProfile::from_json(json)?)))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::speed_profile::FORMAT;

    #[test]
    fn pointers_round_trip_exactly() {
        let p = SpeedProfilePointer::new("2026-11-29.json").expect("valid");
        let json = p.to_json().expect("writes");
        assert_eq!(
            json,
            r#"{"format":"valinor_speed_profile_pointer","version":1,"file":"2026-11-29.json"}"#
        );
        assert_eq!(SpeedProfilePointer::from_json(&json).expect("reads"), p);
        // Escapes a writer may use read as what they stand for.
        let escaped =
            r#"{"format":"valinor_speed_profile_pointer","version":1,"file":"a\/b.json"}"#;
        assert_eq!(
            SpeedProfilePointer::from_json(escaped)
                .expect("reads")
                .file(),
            "a/b.json"
        );
        let nested = SpeedProfilePointer::new("runs/2026-W48/priors_v3.json").expect("valid");
        assert_eq!(
            SpeedProfilePointer::from_json(&nested.to_json().expect("writes")).expect("reads"),
            nested
        );
    }

    #[test]
    fn a_pointer_may_name_an_image_in_a_dated_directory() {
        // As `cardinal-publish schedule-priors-latest` writes it (publish/README.md): the
        // release's directory, then the image, relative to the pointer.
        let json = r#"{
 "file": "2026-12-05.1/priors.sqfs",
 "format": "valinor_speed_profile_pointer",
 "version": 1
}
"#;
        let pointer = SpeedProfilePointer::from_json(json).expect("a pointer");
        assert_eq!(pointer.file(), "2026-12-05.1/priors.sqfs");
    }

    #[test]
    fn pointers_are_read_strictly() {
        let good = json!({"format": POINTER_FORMAT, "version": 1, "file": "a.json"});
        let read = |v: &serde_json::Value| SpeedProfilePointer::from_json(&v.to_string());
        assert!(read(&good).is_ok());
        let mut v = good.clone();
        v["format"] = json!("valinor_speed_profile");
        assert!(matches!(read(&v), Err(PointerError::Format(_))));
        let mut v = good.clone();
        v["version"] = json!(2);
        assert!(matches!(read(&v), Err(PointerError::Version(2))));
        let mut v = good.clone();
        v["published"] = json!("2026-11-29");
        assert!(
            matches!(read(&v), Err(PointerError::Json(_))),
            "unknown keys"
        );
        let mut v = good.clone();
        v.as_object_mut().expect("object").remove("file");
        assert!(matches!(read(&v), Err(PointerError::Json(_))));
        let mut v = good;
        v["file"] = json!(7);
        assert!(matches!(read(&v), Err(PointerError::Json(_))));
        assert!(matches!(
            SpeedProfilePointer::from_json("not json"),
            Err(PointerError::Json(_))
        ));
    }

    #[test]
    fn files_must_stay_beside_the_pointer() {
        for bad in [
            "",
            "/etc/passwd",
            "../up.json",
            "a/../../b.json",
            "./a.json",
            "a//b.json",
            "a/",
            "https://elsewhere.example/a.json",
            "a b.json",
            "a\\b.json",
            "a?x=1",
            "a#frag",
            "%2e%2e/a.json",
            "é.json",
        ] {
            assert!(
                matches!(
                    SpeedProfilePointer::new(bad),
                    Err(PointerError::File { .. })
                ),
                "{bad:?}"
            );
            let v = json!({"format": POINTER_FORMAT, "version": 1, "file": bad});
            assert!(
                matches!(
                    SpeedProfilePointer::from_json(&v.to_string()),
                    Err(PointerError::File { .. })
                ),
                "{bad:?}"
            );
        }
        assert!(SpeedProfilePointer::new("x".repeat(255)).is_ok());
        assert!(SpeedProfilePointer::new("x".repeat(256)).is_err());
        assert!(
            SpeedProfilePointer::new("..json").is_ok(),
            "dots inside a name are fine"
        );
    }

    #[test]
    fn documents_are_profiles_or_pointers_by_format() {
        let pointer = SpeedProfilePointer::new("a.json").expect("valid");
        assert_eq!(
            SpeedProfileDocument::from_json(&pointer.to_json().expect("writes")).expect("reads"),
            SpeedProfileDocument::Pointer(pointer)
        );
        let profile = json!({
            "format": FORMAT,
            "version": 1,
            "regions": [{
                "name": "r",
                "area": {"type": "Polygon", "coordinates": [[
                    [0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0], [0.0, 0.0]
                ]]},
                "taper_m": 0,
                "classes": {},
                "keep_default": ["motorway", "trunk", "primary", "secondary", "tertiary",
                                 "unclassified", "residential", "service_other"],
            }],
        });
        assert!(matches!(
            SpeedProfileDocument::from_json(&profile.to_string()),
            Ok(SpeedProfileDocument::Profile(_))
        ));
        // Errors are each format's own; anything else is read as a profile, and fails as one.
        let bad_pointer = json!({"format": POINTER_FORMAT, "version": 1, "file": "../a"});
        assert!(matches!(
            SpeedProfileDocument::from_json(&bad_pointer.to_string()),
            Err(DocumentError::Pointer(PointerError::File { .. }))
        ));
        assert!(matches!(
            SpeedProfileDocument::from_json(r#"{"format": "other", "version": 1}"#),
            Err(DocumentError::Profile(SpeedProfileError::Format(_)))
        ));
        assert!(matches!(
            SpeedProfileDocument::from_json("[]"),
            Err(DocumentError::Profile(SpeedProfileError::Json(_)))
        ));
    }
}
