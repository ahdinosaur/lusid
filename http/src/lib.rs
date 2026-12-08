//! Thin HTTP client for fetching remote artifacts during plan apply.
//!
//! Wraps `reqwest` with sensible defaults (gzip/brotli, read timeout) and exposes
//! a streaming `download_file` that writes through a `.tmp` sidecar and renames on
//! success - so a download that is cut never appears as a completed file. A
//! machine that goes down can still leave one: nothing is synced.
//!
//! The client is built at its first use, since building it reads the machine's
//! CA certificates and fails where there are none: a run that fetches nothing
//! then needs none.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use lusid_fs::{self as fs, FsError};
use reqwest::Client;
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio_stream::StreamExt;

const REQUEST_TIMEOUT_SEC: u64 = 10;

#[derive(Error, Debug)]
pub enum HttpError {
    #[error("Failed to build HTTP client: {0}")]
    BuildClient(#[source] reqwest::Error),

    /// The TLS stack found no certificate to trust a server by, so the
    /// client could not be built. Installing the machine's CA certificates
    /// mends it.
    #[error(
        "Failed to build HTTP client: this machine has no CA certificates. Install them, as the package `ca-certificates` on Debian"
    )]
    NoCaCertificates(#[source] reqwest::Error),

    #[error("HTTP request error: {0}")]
    Request(#[source] reqwest::Error),

    #[error("HTTP stream error: {0}")]
    Stream(#[source] reqwest::Error),

    #[error("File write error for '{path}': {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error(transparent)]
    Fs(#[from] FsError),
}

/// A client that is built at its first use. Its clones share the one client.
#[derive(Debug, Clone, Default)]
pub struct HttpClient {
    client: Arc<OnceLock<Client>>,
}

impl HttpClient {
    pub fn new() -> Self {
        Self::default()
    }

    /// The client, built now if it was not yet.
    fn client(&self) -> Result<&Client, HttpError> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let client = build_client()?;
        // Two first uses at once each build one, and the first kept wins.
        Ok(self.client.get_or_init(|| client))
    }

    #[allow(dead_code)]
    pub async fn get_file_size(&self, url: &str) -> Result<Option<u64>, HttpError> {
        let resp = self
            .client()?
            .head(url)
            .send()
            .await
            .map_err(HttpError::Request)?;
        let size = resp
            .headers()
            .get("Content-Length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        Ok(size)
    }

    /// Stream a URL to a file on disk.
    ///
    /// If `file_path` already exists, this is a no-op - the URL is trusted to be
    /// content-stable. The download is staged to a `.tmp` sidecar and atomically
    /// renamed on success, so a run that is cut doesn't leave a half-written
    /// file masquerading as complete. Nothing is synced, so a machine that
    /// goes down can leave the name with part of the bytes: a caller that
    /// must know checks the bytes. A response with a client or server error status
    /// (a 404, a 500) is an error, and its body is never written.
    ///
    /// Note(cc): no retry, resume, or content verification (checksum, etag) yet.
    /// If the URL changes under us, we'll silently use the stale local copy.
    pub async fn download_file<P: AsRef<Path>>(
        &self,
        url: &str,
        file_path: P,
    ) -> Result<(), HttpError> {
        let file_path = file_path.as_ref();
        if fs::path_exists(file_path).await? {
            return Ok(());
        }

        let temp_file = with_added_extension(file_path, "tmp");
        if fs::path_exists(&temp_file).await? {
            fs::remove_file(&temp_file).await?;
        }

        let resp = self
            .client()?
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(HttpError::Request)?;

        let mut file = fs::create_file(&temp_file).await?;
        let mut stream = resp.bytes_stream();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(HttpError::Stream)?;
            file.write_all(&bytes)
                .await
                .map_err(|source| HttpError::Write {
                    path: temp_file.clone(),
                    source,
                })?;
        }

        file.flush().await.map_err(|source| HttpError::Write {
            path: temp_file.clone(),
            source,
        })?;

        fs::rename_file(&temp_file, file_path).await?;
        Ok(())
    }

    #[allow(dead_code)]
    pub async fn download_content(&self, url: &str) -> Result<String, HttpError> {
        self.client()?
            .get(url)
            .send()
            .await
            .map_err(HttpError::Request)?
            .text()
            .await
            .map_err(HttpError::Request)
    }
}

fn build_client() -> Result<Client, HttpError> {
    Client::builder()
        .read_timeout(std::time::Duration::from_secs(REQUEST_TIMEOUT_SEC))
        .gzip(true)
        .brotli(true)
        .build()
        .map_err(|error| match found_no_ca_certificates() {
            true => HttpError::NoCaCertificates(error),
            false => HttpError::BuildClient(error),
        })
}

/// Whether the machine holds no CA certificate the TLS stack can use, as
/// rustls-platform-verifier decides it on Linux: the certificates the reader
/// finds, counted where they parse. reqwest's own message is "builder error",
/// and the cause beneath it is a message to match on, so the machine is asked
/// again instead.
fn found_no_ca_certificates() -> bool {
    let found = rustls_native_certs::load_native_certs();
    let (added, _ignored) = rustls::RootCertStore::empty().add_parsable_certificates(found.certs);
    added == 0
}

// Produce "<orig_ext>.<added>" if an extension exists, otherwise "added".
fn with_added_extension(path: &Path, added: &str) -> PathBuf {
    let mut new_ext = OsString::new();
    if let Some(ext) = path.extension() {
        new_ext.push(ext);
        new_ext.push(".");
    }
    new_ext.push(added);
    path.with_extension(new_ext)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// Answer one HTTP request on a local port with `status` and `body`,
    /// and give the URL to ask.
    fn serve_once(status: &'static str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request).unwrap();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        url
    }

    #[tokio::test]
    async fn a_success_is_written_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");

        let client = HttpClient::new();
        client
            .download_file(&serve_once("200 OK", "the file"), &path)
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "the file");
    }

    /// An error page is not the file that was asked for.
    #[tokio::test]
    async fn an_error_status_is_an_error_and_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");

        let client = HttpClient::new();
        let result = client
            .download_file(
                &serve_once("404 Not Found", "<html>no such file</html>"),
                &path,
            )
            .await;

        assert!(matches!(result, Err(HttpError::Request(_))), "{result:?}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
