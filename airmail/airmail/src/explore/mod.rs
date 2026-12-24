//! Explore's controlled language. Parse each chip separately. An additional
//! selection always intersects the previous result, even if either chip uses OR.
//!
//! ```
//! use airmail::explore::parse;
//!
//! let chip = parse("lit & sports_field & (tennis | pickleball)")?;
//! let query = chip.to_osm();
//! assert!(query.matches(&[("leisure", "pitch"), ("sport", "tennis;volleyball"), ("lit", "yes")]));
//! # Ok::<(), airmail::explore::ParseError>(())
//! ```
//!
//! These are predicates on OSM tags. They do not assume the text geocoder
//! indexes every tag, or that its flat list of required tags can express OR.

use serde::Serialize;
use std::fmt;

mod parser;
pub mod rank;
#[cfg(feature = "explore-search")]
pub mod search;
mod vocabulary;

pub use parser::{ParseError, parse};
pub use vocabulary::{Filter, filters, resolve, vocabulary_text};

/// An exact tag in a query over raw POIs.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Tag {
    pub key: &'static str,
    pub value: &'static str,
}

impl Tag {
    /// List-valued tags follow the category index. Diet and wheelchair
    /// ratings are single-valued. A conflicting "yes;no" is not evidence.
    #[must_use]
    pub fn matches_value(self, raw: &str) -> bool {
        let matches = |v: &str| v.trim().eq_ignore_ascii_case(self.value);
        if self.key.starts_with("diet:")
            || self.key == "wheelchair"
            || self.key.ends_with(":wheelchair")
        {
            matches(raw)
        } else {
            raw.split(';').any(matches)
        }
    }
}

/// An expression tree, kept factored so that ANDs of ORs never require
/// enumerating their Cartesian product.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Expr<T> {
    Term(T),
    All(Vec<Self>),
    Any(Vec<Self>),
}

/// A parsed chip. Leaves refer to canonical entries even when the input
/// used an alias. Use Display to get the canonical expression.
pub type Query = Expr<&'static Filter>;

/// Evaluate these against an opening_hours schedule in the place's time zone.
/// The query stays valid when the clock changes.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum HoursFilter {
    #[serde(rename = "open_now")]
    OpenNow,
    #[serde(rename = "open_24_hours")]
    Open24Hours,
}

/// Exact tag pairs keep their original wire format. Computed predicates
/// stay inside the boolean tree, including inside an individual alternative.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(untagged)]
pub enum Predicate {
    Exact(Tag),
    /// Absent on the POI. A source that drops this column cannot evaluate it.
    Missing {
        missing: &'static str,
    },
    Hours {
        opening_hours: HoursFilter,
    },
}

pub type OsmQuery = Expr<Predicate>;

impl Query {
    /// Expand every leaf, including cuisine descendants. No approximations
    /// for unsupported predicates. Check data-source coverage separately.
    #[must_use]
    pub fn to_osm(&self) -> OsmQuery {
        match self {
            Self::Term(filter) => filter.osm.clone(),
            Self::All(children) => Expr::All(children.iter().map(Self::to_osm).collect()),
            Self::Any(children) => Expr::Any(children.iter().map(Self::to_osm).collect()),
        }
    }
}

impl<T: Copy> Expr<T> {
    /// Check every leaf, including every alternative of an OR. For a [Query],
    /// use the same filter check as [vocabulary_text]. For an [OsmQuery],
    /// check whether the source can evaluate each predicate.
    pub fn supported_by(&self, supports: &impl Fn(T) -> bool) -> bool {
        match self {
            Self::Term(term) => supports(*term),
            Self::All(children) | Self::Any(children) => {
                children.iter().all(|child| child.supported_by(supports))
            }
        }
    }
}

impl<T: Copy> Expr<T> {
    /// Interpret the expression using a caller-supplied predicate lookup.
    pub fn evaluate(&self, has: &impl Fn(T) -> bool) -> bool {
        match self {
            Self::Term(tag) => has(*tag),
            Self::All(children) => children.iter().all(|c| c.evaluate(has)),
            Self::Any(children) => children.iter().any(|c| c.evaluate(has)),
        }
    }
}

impl OsmQuery {
    /// Without a clock or schedule parser only explicit 24/7 hours are
    /// conclusive. Use [Self::matches_with_hours] for weekly schedules.
    pub fn matches<K: AsRef<str>, V: AsRef<str>>(&self, tags: &[(K, V)]) -> bool {
        self.matches_with_hours(tags, &|_, raw| raw == "24/7")
    }

    /// Evaluate on one POI. Pass the complete schedule to the hours parser
    /// since semicolons separate rules, not independent alternative values.
    pub fn matches_with_hours<K: AsRef<str>, V: AsRef<str>>(
        &self,
        tags: &[(K, V)],
        hours: &impl Fn(HoursFilter, &str) -> bool,
    ) -> bool {
        self.evaluate(&|predicate| match predicate {
            Predicate::Exact(tag) => tags
                .iter()
                .any(|(key, value)| key.as_ref() == tag.key && tag.matches_value(value.as_ref())),
            Predicate::Missing { missing } => !tags.iter().any(|(key, _)| key.as_ref() == missing),
            Predicate::Hours { opening_hours } => tags.iter().any(|(key, value)| {
                key.as_ref() == "opening_hours" && hours(opening_hours, value.as_ref().trim())
            }),
        })
    }
}

impl fmt::Display for Query {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (children, op) = match self {
            Self::Term(filter) => return f.write_str(filter.name),
            Self::All(children) => (children, " & "),
            Self::Any(children) => (children, " | "),
        };
        for (i, child) in children.iter().enumerate() {
            if i != 0 {
                f.write_str(op)?;
            }
            // AND binds tighter than OR. Keep explicit same-operator groups
            // so reparsing preserves the original tree.
            if matches!(child, Self::Term(_))
                || matches!((self, child), (Self::Any(_), Self::All(_)))
            {
                write!(f, "{child}")?;
            } else {
                write!(f, "({child})")?;
            }
        }
        Ok(())
    }
}
