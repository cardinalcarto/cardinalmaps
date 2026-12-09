//! What provider modules share: reading loosely typed JSON records, and unit conversions.

use serde_json::{Map, Value};

use crate::providers::ParseError;

/// One record of a provider's response.
pub(super) type Record = Map<String, Value>;

/// Meters in a statute mile.
pub(super) const METERS_PER_MILE: f64 = 1_609.344;
/// Kilometers per hour in a mile per hour.
pub(super) const KPH_PER_MPH: f64 = 1.609_344;

/// The response as JSON.
pub(super) fn json(body: &[u8], what: &str) -> Result<Value, ParseError> {
    serde_json::from_slice(body)
        .map_err(|error| ParseError::Malformed(format!("{what} isn't JSON: {error}")))
}

/// A field's text, trimmed. `None` if the field is missing, isn't a string, or is blank.
pub(super) fn text(record: &Record, field: &str) -> Option<String> {
    let text = record.get(field)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A field's finite number. `None` if the field is missing or isn't a number.
pub(super) fn number(record: &Record, field: &str) -> Option<f64> {
    record
        .get(field)?
        .as_f64()
        .filter(|number| number.is_finite())
}

/// A field's whole number. `None` if the field is missing or isn't a whole number.
pub(super) fn integer(record: &Record, field: &str) -> Option<i64> {
    record.get(field)?.as_i64()
}

/// A field's object. `None` if the field is missing or isn't an object.
pub(super) fn object<'a>(record: &'a Record, field: &str) -> Option<&'a Record> {
    record.get(field)?.as_object()
}

/// A position, if both coordinates are given and lie on the globe.
///
/// Out-of-range numbers are a provider's mistake or placeholder,
/// and a position that can't exist must not reach the conflator as if it could.
pub(super) fn position(lat: Option<f64>, lon: Option<f64>) -> (Option<f64>, Option<f64>) {
    match (lat, lon) {
        (Some(lat), Some(lon))
            if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) =>
        {
            (Some(lat), Some(lon))
        }
        _ => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn record(value: Value) -> Record {
        match value {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    #[test]
    fn fields_read_only_their_own_type() {
        let record = record(json!({
            "name": "  Elm St ", "blank": "   ", "count": 3, "ratio": 1.5, "none": null,
            "inner": {"a": 1},
        }));
        assert_eq!(text(&record, "name").as_deref(), Some("Elm St"));
        assert_eq!(text(&record, "blank"), None);
        assert_eq!(text(&record, "count"), None);
        assert_eq!(text(&record, "missing"), None);
        assert_eq!(number(&record, "ratio"), Some(1.5));
        assert_eq!(number(&record, "count"), Some(3.0));
        assert_eq!(number(&record, "name"), None);
        assert_eq!(number(&record, "none"), None);
        assert_eq!(integer(&record, "count"), Some(3));
        assert_eq!(integer(&record, "ratio"), None);
        assert!(object(&record, "inner").is_some());
        assert!(object(&record, "name").is_none());
    }

    #[test]
    fn positions_must_be_on_the_globe() {
        assert_eq!(
            position(Some(47.5), Some(-122.25)),
            (Some(47.5), Some(-122.25))
        );
        assert_eq!(position(Some(47.5), None), (None, None));
        assert_eq!(position(Some(91.0), Some(0.0)), (None, None));
        assert_eq!(position(Some(0.0), Some(-181.0)), (None, None));
    }

    #[test]
    fn bodies_that_are_not_json_fail() {
        assert!(matches!(
            json(b"<html>", "the response"),
            Err(ParseError::Malformed(_))
        ));
    }
}
