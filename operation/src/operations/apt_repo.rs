use std::{fmt::Display, path::PathBuf, pin::Pin};

use async_trait::async_trait;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_fs::{self as fs, FsError};
use lusid_http::HttpError;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::process::{ChildStderr, ChildStdout};
use tracing::info;

use crate::openpgp::{Fingerprint, KeyNotHeld, check_holds_exactly};
use crate::operations::file::FilePath;
use crate::spawn::spawn_checked;
use crate::{Offline, OperationType};

const STAGE_SUBDIR: &str = "apt-repo";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptRepoOperation {
    /// Create `/etc/apt/keyrings` (mode 0755) on the target. Idempotent -
    /// `install -d` is a no-op when the directory already exists.
    EnsureKeyringsDir { path: FilePath },

    /// Stream `url` into a user-writable cache, then `sudo install` it to `path`
    /// with mode 0644 so apt can read it under any sudo umask. With
    /// `fingerprints`, a download that does not hold exactly those primary
    /// keys is refused before anything is installed.
    DownloadKey {
        name: String,
        url: String,
        path: FilePath,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fingerprints: Option<Vec<Fingerprint>>,
    },

    /// Stage `content` to a user-writable cache, then `sudo install` it to
    /// `path` with mode 0644.
    WriteSources {
        name: String,
        path: FilePath,
        content: String,
    },

    /// Delete each of `paths`, the repository's sources file, its key
    /// file or both, under `sudo`. A link at a path is deleted, and
    /// never what it leads to.
    Remove { name: String, paths: Vec<FilePath> },
}

impl Display for AptRepoOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptRepoOperation::EnsureKeyringsDir { path } => {
                write!(f, "AptRepo::EnsureKeyringsDir(path = {path})")
            }
            AptRepoOperation::DownloadKey {
                name,
                url,
                path,
                fingerprints,
            } => {
                write!(
                    f,
                    "AptRepo::DownloadKey(name = {name}, url = {url}, path = {path}"
                )?;
                if let Some(fingerprints) = fingerprints {
                    write!(f, ", fingerprints = [{}]", Fingerprint::join(fingerprints))?;
                }
                write!(f, ")")
            }
            AptRepoOperation::WriteSources {
                name,
                path,
                content,
            } => write!(
                f,
                "AptRepo::WriteSources(name = {name}, path = {path}, {} bytes)",
                content.len()
            ),
            AptRepoOperation::Remove { name, paths } => {
                let paths: Vec<String> = paths.iter().map(ToString::to_string).collect();
                write!(
                    f,
                    "AptRepo::Remove(name = {name}, paths = [{}])",
                    paths.join(", ")
                )
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum AptRepoApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error(transparent)]
    Fs(#[from] FsError),

    #[error(transparent)]
    Http(#[from] HttpError),

    /// The download is not the key the plan holds. Nothing was installed.
    #[error("the key downloaded from {url} is refused: {source}")]
    KeyNotHeld {
        url: String,
        #[source]
        source: KeyNotHeld,
    },
}

#[derive(Debug, Clone)]
pub struct AptRepo;

// TODO(cc): dedup `EnsureKeyringsDir { path }` ops by path. Two apt-repo
// resources in one epoch will both emit `EnsureKeyringsDir { path:
// /etc/apt/keyrings }`; `install -d` is already idempotent so the dup is
// just a wasted sudo round-trip. Unmotivated until it shows up in
// profiles.
#[async_trait]
impl OperationType for AptRepo {
    type Operation = AptRepoOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::AsLive
    }

    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = AptRepoApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        match operation {
            AptRepoOperation::EnsureKeyringsDir { path } => {
                info!(path = %path, "[apt-repo] ensure keyrings dir");
                let mut cmd = Command::new("install");
                cmd.arg("-d").arg("-m").arg("0755").arg(path.as_path());
                spawn_checked(cmd.sudo()).await
            }
            AptRepoOperation::DownloadKey {
                name,
                url,
                path,
                fingerprints,
            } => {
                info!(name = %name, url = %url, path = %path, "[apt-repo] download key");

                let stage_path = stage_path_for(ctx, name, "asc").await?;
                // HttpClient::download_file no-ops if the destination already
                // exists; a stale stage from a prior failed run would silently
                // be reused, so clear it first.
                if fs::path_exists(&stage_path).await? {
                    fs::remove_file(&stage_path).await?;
                }
                ctx.http_client().download_file(url, &stage_path).await?;

                if let Some(held) = fingerprints {
                    // Note(cc): the whole download is read into memory, and
                    // `download_file` bounds neither its size nor its time.
                    let key = fs::read_file_to_bytes(&stage_path).await?;
                    if let Err(source) = check_holds_exactly(&key, held) {
                        // Best-effort, so a failed removal never hides the
                        // refusal. The next run clears a stale stage.
                        let _ = tokio::fs::remove_file(&stage_path).await;
                        return Err(AptRepoApplyError::KeyNotHeld {
                            url: url.clone(),
                            source,
                        });
                    }
                }

                let mut cmd = Command::new("install");
                cmd.arg("-m")
                    .arg("0644")
                    .arg(&stage_path)
                    .arg(path.as_path());
                let (status, stdout, stderr) =
                    spawn_checked::<AptRepoApplyError>(cmd.sudo()).await?;
                let cleanup_path = stage_path.clone();
                Ok((
                    Box::pin(async move {
                        let result = status.await;
                        // Best-effort cleanup of the cache stage even if the
                        // sudo install failed - the stage is in a user-owned
                        // XDG dir and never references state another op needs.
                        let _ = tokio::fs::remove_file(&cleanup_path).await;
                        result
                    }),
                    stdout,
                    stderr,
                ))
            }
            AptRepoOperation::WriteSources {
                name,
                path,
                content,
            } => {
                info!(name = %name, path = %path, "[apt-repo] write sources");

                let stage_path = stage_path_for(ctx, name, "sources").await?;
                fs::write_file_atomic(&stage_path, content.as_bytes()).await?;

                let mut cmd = Command::new("install");
                cmd.arg("-m")
                    .arg("0644")
                    .arg(&stage_path)
                    .arg(path.as_path());
                let (status, stdout, stderr) =
                    spawn_checked::<AptRepoApplyError>(cmd.sudo()).await?;
                let cleanup_path = stage_path.clone();
                Ok((
                    Box::pin(async move {
                        let result = status.await;
                        let _ = tokio::fs::remove_file(&cleanup_path).await;
                        result
                    }),
                    stdout,
                    stderr,
                ))
            }
            AptRepoOperation::Remove { name, paths } => {
                info!(name = %name, "[apt-repo] remove");
                let mut cmd = Command::new("rm");
                cmd.args(remove_args(paths));
                spawn_checked(cmd.sudo()).await
            }
        }
    }
}

/// The arguments `rm` is handed to delete `paths`: `-f`, so a file gone
/// since the probe is no failure, then `--` before the paths. No `-r`:
/// a directory at a path fails the removal, and nothing in it is taken.
fn remove_args(paths: &[FilePath]) -> Vec<&std::ffi::OsStr> {
    let mut args: Vec<&std::ffi::OsStr> = vec!["-f".as_ref(), "--".as_ref()];
    args.extend(paths.iter().map(|path| path.as_path().as_os_str()));
    args
}

async fn stage_path_for(
    ctx: &Context,
    name: &str,
    extension: &str,
) -> Result<PathBuf, AptRepoApplyError> {
    let stage_dir = ctx.paths().cache_dir().join(STAGE_SUBDIR);
    fs::create_dir(&stage_dir).await?;
    Ok(stage_dir.join(format!("{name}.{extension}")))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;

    use tempfile::tempdir;

    use lusid_ctx::Paths;

    use super::*;
    use crate::openpgp::test_keys::{KEY_TWO, ONE, TWO};

    /// Answer one HTTP request on a local port with `body`, and give the
    /// URL to ask.
    fn serve_once(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/key.asc", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request).unwrap();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        url
    }

    /// A context whose cache, where a download is staged, is under `dir`.
    fn context(dir: &Path) -> Context {
        let paths = Paths::new(
            dir.join("data"),
            dir.join("cache"),
            dir.join("runtime"),
            dir.join("state"),
        );
        Context::with_paths(dir, paths)
    }

    /// A removal deletes the files it names, a link as a link, and
    /// nothing in a directory.
    #[test]
    fn a_removal_hands_rm_its_paths_after_a_double_dash_with_no_recursion() {
        let paths = [
            FilePath::new("/etc/apt/sources.list.d/docker.sources"),
            FilePath::new("/etc/apt/keyrings/docker.asc"),
        ];
        assert_eq!(
            remove_args(&paths),
            [
                "-f",
                "--",
                "/etc/apt/sources.list.d/docker.sources",
                "/etc/apt/keyrings/docker.asc"
            ]
        );
    }

    #[tokio::test]
    async fn a_download_that_is_not_the_key_held_is_refused_and_writes_no_file() {
        let dir = tempdir().unwrap();
        let key_path = dir.path().join("keyrings").join("repo.asc");
        let operation = AptRepoOperation::DownloadKey {
            name: "repo".into(),
            url: serve_once(KEY_TWO),
            path: FilePath::new(key_path.to_string_lossy().into_owned()),
            fingerprints: Some(vec![Fingerprint::parse(ONE).unwrap()]),
        };
        let mut ctx = context(dir.path());

        let result = AptRepo::apply(&mut ctx, &operation).await;

        match result {
            Err(AptRepoApplyError::KeyNotHeld {
                source: KeyNotHeld::OtherKeys { found, .. },
                ..
            }) => assert_eq!(found, [Fingerprint::parse(TWO).unwrap()]),
            Err(other) => panic!("expected KeyNotHeld, got {other:?}"),
            Ok(_) => panic!("expected KeyNotHeld, got a running install"),
        }
        assert!(!key_path.exists());
        // Nothing stays staged for a later run to install.
        let staged = std::fs::read_dir(dir.path().join("cache").join(STAGE_SUBDIR)).unwrap();
        assert_eq!(staged.count(), 0);
    }
}
