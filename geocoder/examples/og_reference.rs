//! Run the pinned, unmodified OG HTTP service for local comparisons.
use open_geocode::runtime::{ServeOptions, serve_on};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let pack = std::env::args_os().nth(1).expect("pass the OG pack path");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let jobs = tempfile::tempdir()?;
    let options = ServeOptions {
        pack: pack.into(),
        demo: None,
        basemap: None,
        job_dir: Some(jobs.path().into()),
        limits: Default::default(),
        hook_hosts: vec![],
        public_url: None,
        bind: listener.local_addr()?,
        shutdown_timeout: std::time::Duration::from_secs(1),
    };
    serve_on(listener, options).await?;
    Ok(())
}
