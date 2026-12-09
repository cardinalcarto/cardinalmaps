//! # Live traffic fetcher
//!
//! Queries each enabled provider's API on a schedule, turns each response into a
//! provider-neutral document (`valinor-live-traffic`), and publishes it to an
//! S3-compatible bucket, or to a directory.
//! It is the only thing that queries the providers, because they limit request rates;
//! every router's conflator reads what it publishes.
//! It is meant to stay cheap: it parses JSON, and knows nothing of the road graph.
//!
//! A provider is enabled by its credential being in the environment (see `registry`).
//! Provider URLs and headers carry those credentials, so nothing here logs either.

mod refresh;
mod registry;
mod run;
mod schedule;
mod sink;
mod upstream;

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use rusty_s3::Credentials;
use signal_hook::consts::signal::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use tracing::info;
use tracing_subscriber::EnvFilter;
use url::Url;

use crate::refresh::{Context, SystemClock};
use crate::run::Shutdown;
use crate::sink::{BucketUrlStyle, Directory, S3, Sink};
use crate::upstream::Http;

/// Fetches live traffic from each provider and publishes it as provider-neutral documents.
#[derive(Debug, Parser)]
#[command(
    version,
    after_help = "Providers are enabled by their credentials in the environment: \
                  WSDOT_ACCESS_CODE, ODOT_SUBSCRIPTION_KEY.\n\
                  Object storage credentials are read from AWS_ACCESS_KEY_ID and \
                  AWS_SECRET_ACCESS_KEY."
)]
struct Args {
    /// Write documents as files under this directory instead of to a bucket.
    #[arg(long, env = "LIVE_TRAFFIC_OUTPUT_DIR")]
    output_dir: Option<PathBuf>,

    /// The key prefix documents are published under.
    #[arg(long, env = "LIVE_TRAFFIC_PREFIX", default_value = "live-traffic", value_parser = prefix)]
    prefix: String,

    /// The bucket documents are written to.
    #[arg(long, env = "BUCKET_NAME", required_unless_present = "output_dir")]
    bucket: Option<String>,

    /// The S3-compatible endpoint, such as `https://s3.example.com`.
    #[arg(
        long,
        env = "AWS_ENDPOINT_URL_S3",
        required_unless_present = "output_dir"
    )]
    s3_endpoint: Option<Url>,

    /// The bucket's region ("auto" for Tigris).
    #[arg(long, env = "AWS_REGION", default_value = "auto")]
    s3_region: String,

    /// How the bucket is named in URLs.
    #[arg(long, env = "LIVE_TRAFFIC_S3_URL_STYLE", value_enum, default_value_t = BucketUrlStyle::Path)]
    s3_url_style: BucketUrlStyle,
}

/// A key prefix: plain path segments, without a leading or trailing slash. May be empty.
fn prefix(text: &str) -> Result<String, String> {
    let text = text.trim_matches('/');
    let plain = |segment: &str| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if text.is_empty() || text.split('/').all(plain) {
        Ok(text.to_owned())
    } else {
        Err("must be path segments of ASCII letters, digits, '-', '_', and '.'".to_owned())
    }
}

/// A required, non-blank environment variable.
fn secret(name: &str) -> Result<String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value.trim().to_owned()),
        _ => bail!("{name} is not set"),
    }
}

fn sink(args: &Args) -> Result<(Box<dyn Sink>, String)> {
    if let Some(directory) = &args.output_dir {
        return Ok((
            Box::new(Directory::new(directory.clone())),
            format!("directory {}", directory.display()),
        ));
    }
    let (Some(bucket), Some(endpoint)) = (&args.bucket, &args.s3_endpoint) else {
        // clap requires both without --output-dir.
        bail!("a bucket and an S3 endpoint, or --output-dir, are required");
    };
    let credentials = Credentials::new(
        secret("AWS_ACCESS_KEY_ID")?,
        secret("AWS_SECRET_ACCESS_KEY")?,
    );
    let description = format!("bucket {bucket}");
    let s3 = S3::new(
        endpoint.clone(),
        args.s3_url_style,
        bucket.clone(),
        args.s3_region.clone(),
        credentials,
    )
    .context("set up the bucket")?;
    Ok((Box::new(s3), description))
}

fn init_logging() -> Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"))
        // The HTTP client's own logs would show request URLs, which carry credentials,
        // whatever level RUST_LOG asks for.
        .add_directive("ureq=off".parse()?)
        .add_directive("ureq_proto=off".parse()?)
        .add_directive("rustls=off".parse()?);
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    init_logging()?;

    let providers = registry::enabled(|name| std::env::var(name).ok());
    if providers.is_empty() {
        bail!(
            "no provider is enabled: set a provider's credential in the environment ({})",
            registry::credentials()
        );
    }
    let (sink, destination) = sink(&args)?;

    let shutdown = Arc::new(Shutdown::default());
    let mut signals = Signals::new([SIGTERM, SIGINT]).context("listen for signals")?;
    {
        let shutdown = Arc::clone(&shutdown);
        // Not joined: it waits on signals for as long as the process lives.
        thread::spawn(move || {
            if signals.forever().next().is_some() {
                info!("stopping");
                shutdown.request();
            }
        });
    }

    for provider in &providers {
        let feeds: Vec<String> = provider
            .feeds()
            .iter()
            .map(|feed| format!("{}:{}s", feed.name, feed.interval.as_secs()))
            .collect();
        info!(
            provider = provider.name(),
            feeds = feeds.join(","),
            "provider enabled"
        );
    }
    info!(destination, prefix = args.prefix, "publishing");

    let context = Context {
        upstream: &Http::new(),
        sink: sink.as_ref(),
        clock: &SystemClock,
        prefix: &args.prefix,
    };
    run::run(&providers, &context, &shutdown);
    info!("stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn the_command_line_is_well_formed() {
        Args::command().debug_assert();
    }

    #[test]
    fn prefixes_are_plain_paths() {
        assert_eq!(prefix("live-traffic"), Ok("live-traffic".to_owned()));
        assert_eq!(prefix("/a/b_c/v1.2/"), Ok("a/b_c/v1.2".to_owned()));
        assert_eq!(prefix(""), Ok(String::new()));
        assert_eq!(prefix("/"), Ok(String::new()));
        for bad in ["..", "a/../b", "a//b", "a/./b", "a b", "a?b", "é"] {
            assert!(prefix(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_destination_is_required() {
        // Whatever the environment of the test run holds, an explicit directory is enough.
        assert!(Args::try_parse_from(["fetch", "--output-dir", "/tmp/x"]).is_ok());
        let parsed = Args::try_parse_from([
            "fetch",
            "--bucket",
            "example-bucket",
            "--s3-endpoint",
            "https://s3.example.com",
            "--prefix",
            "/elsewhere/",
        ])
        .expect("arguments");
        assert_eq!(parsed.prefix, "elsewhere");
        assert_eq!(parsed.s3_url_style, BucketUrlStyle::Path);
        assert!(
            Args::try_parse_from(["fetch", "--s3-endpoint", "not a url", "--bucket", "b"]).is_err()
        );
    }
}
