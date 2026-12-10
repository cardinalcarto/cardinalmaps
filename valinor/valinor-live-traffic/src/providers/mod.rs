//! Providers of live traffic, one module each.
//!
//! A provider module knows one API: which feeds it has, how often each may be fetched,
//! what requests to make, and how to turn the responses into a [`Document`].
//! It makes no requests itself (the fetcher does), so it can be tested on saved bytes alone.
//!
//! # Feeds and inputs
//!
//! A feed is one published document. It is built from one or more *inputs*:
//! an input is one upstream response.
//! Most feeds have a single input, fetched every time the feed is refreshed.
//! Some need a second, slowly changing one: ODOT's detector readings name a station by number,
//! and the stations' locations are in a separate inventory that changes daily at most.
//! Such an input declares a long [`FeedInput::refresh`], and the fetcher keeps a copy of it
//! between refreshes (see [`Provider::check`]), so the provider's rate limits are spent on
//! the data that moves.
//! Parsing stays pure either way: the bytes of every input in, a document out.

use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::document::Document;

pub mod odot;
mod util;
pub mod wsdot;

/// What a feed's documents hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedKind {
    /// [`Document::readings`].
    Readings,
    /// [`Document::corridors`].
    Corridors,
    /// [`Document::events`].
    Events,
}

/// One upstream response that a feed is built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedInput {
    /// The input's name within the feed (`data`, `inventory`): lowercase ASCII letters,
    /// digits, and hyphens. It appears in logs, never in object keys.
    pub name: &'static str,
    /// How long a response to this input may be reused before the fetcher asks again.
    /// Zero for an input fetched every time the feed is refreshed.
    pub refresh: Duration,
}

impl FeedInput {
    /// An input fetched every time its feed is refreshed.
    pub const fn every_time(name: &'static str) -> Self {
        Self {
            name,
            refresh: Duration::ZERO,
        }
    }
}

/// One of a provider's feeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feed {
    /// The feed's name in object keys and documents (`flow`): lowercase ASCII letters,
    /// digits, and hyphens.
    pub name: &'static str,
    pub kind: FeedKind,
    /// How long to leave between refreshes of the feed, at the least.
    pub interval: Duration,
    /// The upstream responses the feed is built from: one at least.
    /// The document's `fetched_at` is the first input's, so the first is the one that moves.
    pub inputs: &'static [FeedInput],
}

/// A request for one input: a GET of a URL, with headers.
///
/// Both the URL and the header values may hold credentials, so the fetcher must never log
/// either, and this type's `Debug` shows neither.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub url: String,
    /// Header names and values, to send as they are.
    pub headers: Vec<(&'static str, String)>,
}

impl Request {
    /// A request with no headers of its own.
    pub fn get(url: String) -> Self {
        Self {
            url,
            headers: Vec::new(),
        }
    }

    /// Adds a header.
    #[must_use]
    pub fn header(mut self, name: &'static str, value: String) -> Self {
        self.headers.push((name, value));
        self
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the URL or the header values: either may carry the provider's credential.
        f.debug_struct("Request")
            .field("url", &"<redacted>")
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| *name)
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// The response to one input, as the fetcher got it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputBody<'a> {
    /// The [`FeedInput::name`] this answers.
    pub name: &'a str,
    pub body: &'a [u8],
    /// When the fetcher got the response (Unix seconds).
    pub fetched_at: i64,
}

/// How many of a response's records a parser left out, by reason.
///
/// Reasons are short fixed names (`duplicate_id`), fit for a log line.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Tally(BTreeMap<&'static str, u32>);

impl Tally {
    /// Counts one more record left out for `reason`.
    pub fn add(&mut self, reason: &'static str) {
        let count = self.0.entry(reason).or_default();
        *count = count.saturating_add(1);
    }

    /// How many records were left out, for any reason.
    pub fn total(&self) -> u32 {
        self.0
            .values()
            .fold(0, |total, count| total.saturating_add(*count))
    }

    /// Whether no record was left out.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The counts, by reason, in the reasons' order.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, u32)> + '_ {
        self.0.iter().map(|(reason, count)| (*reason, *count))
    }
}

impl fmt::Display for Tally {
    /// `duplicate_id:2,no_id:1`, or `-` when nothing was left out.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("-");
        }
        for (index, (reason, count)) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(",")?;
            }
            write!(f, "{reason}:{count}")?;
        }
        Ok(())
    }
}

/// A document, and what was left out of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub document: Document,
    /// Records the parser could not use: a missing or mistyped field it needs, a duplicate id.
    /// The rest of the response is still published. In a healthy feed this is empty,
    /// so the fetcher logs it and an operator should look when it isn't.
    pub dropped: Tally,
    /// Well-formed records that don't belong in the document, left out on purpose
    /// (an incident the provider marks inactive, say). Expected, and logged for the record.
    pub skipped: Tally,
}

/// Why a provider's responses gave no document.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    /// The provider has no feed of this name.
    #[error("parse a response for the unknown feed {0:?}")]
    UnknownFeed(String),
    /// The feed has no input of this name, or the fetcher passed no response for one.
    #[error("parse the feed without its input {0:?}")]
    UnknownInput(String),
    /// The response isn't what the provider's API documents.
    #[error("parse the provider's response: {0}")]
    Malformed(String),
}

/// A provider of live traffic.
pub trait Provider: Send + Sync {
    /// The provider's name in object keys and documents (`wsdot`): lowercase ASCII letters,
    /// digits, and hyphens.
    fn name(&self) -> &'static str;

    /// The provider's feeds.
    fn feeds(&self) -> &'static [Feed];

    /// The request for one of a feed's inputs, credentials included.
    /// The fetcher must never log it.
    ///
    /// # Errors
    ///
    /// Fails if the provider has no feed of this name, or the feed no input of this name.
    fn request(&self, feed: &str, input: &str) -> Result<Request, ParseError>;

    /// Turns the responses to a feed's inputs into a document.
    ///
    /// `inputs` holds one response for each of the feed's [`Feed::inputs`], in any order.
    /// A record that can't be used is dropped and counted, and the rest still make a document;
    /// a response that isn't the feed's at all fails, so the fetcher leaves the last document
    /// in place. Each provider module documents where it draws that line.
    ///
    /// # Errors
    ///
    /// Fails if the provider has no feed of this name, an input is missing,
    /// or a body isn't the input's.
    fn parse(&self, feed: &str, inputs: &[InputBody<'_>]) -> Result<Parsed, ParseError>;

    /// Checks the response to one of a feed's inputs on its own,
    /// as far as it can be judged without the feed's other inputs.
    ///
    /// In a feed with an input that has a [`FeedInput::refresh`], the fetcher checks every
    /// response as it arrives, to put a failure down to the input at fault: a slow input's
    /// response that fails is never kept, and one isn't downloaded again on every retry while
    /// another input is what fails.
    ///
    /// # Errors
    ///
    /// Fails if the provider has no feed of this name, the feed no input of this name,
    /// or the body isn't the input's.
    fn check(&self, feed: &str, input: InputBody<'_>) -> Result<(), ParseError>;
}

/// The response to the input called `name`.
fn input<'a>(inputs: &[InputBody<'a>], name: &str) -> Result<InputBody<'a>, ParseError> {
    inputs
        .iter()
        .find(|input| input.name == name)
        .copied()
        .ok_or_else(|| ParseError::UnknownInput(name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_never_shows_its_url_or_header_values() {
        let request = Request::get("https://example.test/feed?AccessCode=hunter2".to_owned())
            .header("x-key", "s3cret".to_owned());
        let shown = format!("{request:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(!shown.contains("example.test"), "{shown}");
        assert!(shown.contains("x-key"), "{shown}");
    }

    #[test]
    fn a_tally_counts_by_reason() {
        let mut tally = Tally::default();
        assert!(tally.is_empty());
        assert_eq!(tally.to_string(), "-");
        tally.add("no_id");
        tally.add("duplicate_id");
        tally.add("no_id");
        assert_eq!(tally.total(), 3);
        assert_eq!(tally.to_string(), "duplicate_id:1,no_id:2");
        assert_eq!(
            tally.iter().collect::<Vec<_>>(),
            vec![("duplicate_id", 1), ("no_id", 2)]
        );
    }

    #[test]
    fn inputs_are_found_by_name() {
        let inputs = [InputBody {
            name: "data",
            body: b"[]",
            fetched_at: 7,
        }];
        assert_eq!(input(&inputs, "data").map(|input| input.fetched_at), Ok(7));
        assert_eq!(
            input(&inputs, "inventory"),
            Err(ParseError::UnknownInput("inventory".to_owned()))
        );
    }

    /// Feed and input names go into object keys and logs: every provider's must be plain.
    #[test]
    fn every_provider_declares_well_formed_feeds() {
        fn plain(name: &str) -> bool {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        }
        let providers: [&dyn Provider; 2] = [
            &wsdot::Wsdot::new("code".to_owned()),
            &odot::Odot::new("key".to_owned()),
        ];
        for provider in providers {
            assert!(plain(provider.name()));
            let mut names = Vec::new();
            for feed in provider.feeds() {
                assert!(plain(feed.name), "{}", feed.name);
                assert!(!names.contains(&feed.name), "{} twice", feed.name);
                names.push(feed.name);
                assert!(feed.interval >= Duration::from_secs(30));
                assert!(!feed.inputs.is_empty());
                assert_eq!(feed.inputs[0].refresh, Duration::ZERO);
                for input in feed.inputs {
                    assert!(plain(input.name), "{}", input.name);
                    assert!(provider.request(feed.name, input.name).is_ok());
                }
                assert_eq!(
                    provider.request(feed.name, "nonesuch"),
                    Err(ParseError::UnknownInput("nonesuch".to_owned()))
                );
            }
            assert_eq!(
                provider.request("nonesuch", "data"),
                Err(ParseError::UnknownFeed("nonesuch".to_owned()))
            );
            assert_eq!(
                provider.parse("nonesuch", &[]).map(|_| ()),
                Err(ParseError::UnknownFeed("nonesuch".to_owned()))
            );
        }
    }
}
