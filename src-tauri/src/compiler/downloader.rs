//! Package downloads from Typst Universe with timeouts (typst-kit's own
//! downloader has none, so a stalled connection would hang the compile).

use std::any::Any;
use std::io::{self, Read};
use std::time::Duration;

use typst_kit::downloader::Downloader;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// Whole download of one package archive.
const BODY_TIMEOUT: Duration = Duration::from_mins(5);

#[derive(Debug)]
pub struct HttpDownloader {
    agent: ureq::Agent,
}

impl HttpDownloader {
    pub fn new() -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RESPONSE_TIMEOUT))
            .timeout_recv_body(Some(BODY_TIMEOUT))
            .user_agent(concat!("pdfnotator/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self { agent }
    }
}

impl Downloader for HttpDownloader {
    fn stream(&self, _key: &dyn Any, url: &str) -> io::Result<(Option<usize>, Box<dyn Read>)> {
        let response = self.agent.get(url).call().map_err(|e| match e {
            ureq::Error::StatusCode(404) => io::Error::new(io::ErrorKind::NotFound, "not found"),
            ureq::Error::Io(e) => e,
            e => io::Error::other(format!("{e} (no connection?)")),
        })?;
        let size = response
            .body()
            .content_length()
            .and_then(|l| usize::try_from(l).ok());
        let reader = response.into_body().into_with_config().limit(u64::MAX).reader();
        Ok((size, Box::new(reader)))
    }
}
