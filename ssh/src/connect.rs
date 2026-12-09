use std::sync::Arc;
use std::time::Duration;

use russh::client::Config;
use russh::keys::PrivateKey;
use thiserror::Error;
use tokio::net::ToSocketAddrs;
use tokio::time::{Instant, sleep};

use crate::session::{AsyncSession, HostKeyHandler, HostKeyVerification};

#[derive(Debug, Clone)]
pub struct SshConnectOptions<Addrs>
where
    Addrs: ToSocketAddrs + Clone + Send,
{
    pub private_key: PrivateKey,
    pub addrs: Addrs,
    pub username: String,
    pub timeout: Duration,
    /// Which failed attempts are tried again until `timeout` passes.
    pub retry: SshConnectRetry,
    /// Strategy for verifying the server's host key. Pick
    /// [`HostKeyVerification::Tofu`] for real remote machines and
    /// [`HostKeyVerification::Disabled`] only for a local target whose
    /// address the caller answers for (e.g. a dev VM's forwarded port).
    pub host_key_verification: HostKeyVerification,
}

/// How long the client hears nothing from the server before it asks
/// whether the server is still there.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// How many of those asks go unanswered before the client gives the
/// session up.
pub const KEEPALIVE_MAX: usize = 3;

/// The client's settings for every session: russh's own, with a keepalive.
///
/// A connection cut with no word, as when a network drops, carries nothing
/// either way. With russh's own settings the client sends nothing of its
/// own, so it learns of the cut only once the server's TCP gives up and its
/// close gets through, which may be never. With the keepalive, a session
/// the server says nothing on is given up a minute after the server's last
/// word: an ask at each interval, and the session goes at the interval
/// after the last ask that went unanswered (russh 0.60, `client::Session`'s
/// run loop). Each of its channels then closes with no word of how its
/// command ended.
///
/// A minute is well past a round trip over any link a session runs on, and
/// past the pause of a server too busy to answer at once, so a session
/// that is there is kept. It is short beside the hours a server's own TCP
/// may take, so a screen shows a stale run for a minute at most.
fn client_config() -> Config {
    Config {
        keepalive_interval: Some(KEEPALIVE_INTERVAL),
        keepalive_max: KEEPALIVE_MAX,
        ..Config::default()
    }
}

/// Which failed connection attempts [`Ssh::connect`](crate::Ssh::connect)
/// tries again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshConnectRetry {
    /// A connection that is refused, reset, timed out or has no address
    /// yet. For a machine that is already up, where a server that drops the
    /// connection means it.
    Transient,

    /// Also a connection the server drops before the key exchange ends. For a VM
    /// that is still booting: QEMU's port forward accepts the connection
    /// and closes it until the guest's SSH server listens.
    Booting,
}

#[derive(Error, Debug)]
pub enum SshConnectError {
    #[error("timed out after {timeout:?} waiting for the SSH server, last error: {last}")]
    Timeout {
        timeout: Duration,
        last: russh::Error,
    },

    #[error("SSH protocol error: {0}")]
    Russh(#[from] russh::Error),
}

/// Connect with retry using the AsyncSession abstraction.
///
/// - Retries the errors [`SshConnectOptions::retry`] names until timeout is
///   exceeded.
/// - Authenticates via public key.
/// - Verifies the host key according to
///   [`SshConnectOptions::host_key_verification`].
#[tracing::instrument(skip(options))]
pub(super) async fn connect_with_retry<Addrs>(
    options: SshConnectOptions<Addrs>,
) -> Result<AsyncSession<HostKeyHandler>, SshConnectError>
where
    Addrs: ToSocketAddrs + Clone + Send,
{
    let SshConnectOptions {
        private_key,
        addrs,
        username,
        timeout,
        retry,
        host_key_verification,
    } = options;

    let config = Arc::new(client_config());
    let start = Instant::now();
    tracing::info!("Connecting to SSH");

    let mut session = loop {
        let handler = HostKeyHandler::new(host_key_verification.clone());
        match AsyncSession::connect(config.clone(), addrs.clone(), handler).await {
            Ok(session) => {
                tracing::trace!("SSH transport established");
                break session;
            }
            Err(error) if is_retryable(&error, retry) => {
                if start.elapsed() > timeout {
                    tracing::warn!(err = %error, "Connect retry timeout exceeded");
                    return Err(SshConnectError::Timeout {
                        timeout,
                        last: error,
                    });
                }
                tracing::debug!(
                    err = %error,
                    elapsed_ms = start.elapsed().as_millis(),
                    "SSH server not ready; will retry"
                );
            }
            Err(error) => {
                tracing::warn!(err = %error, "Non-retryable SSH error");
                return Err(SshConnectError::Russh(error));
            }
        }

        sleep(Duration::from_millis(100)).await;
    };

    tracing::debug!(username = %username, "Authenticating over SSH");

    session.auth_publickey(username, private_key).await?;

    Ok(session)
}

/// Whether a failed connection attempt is tried again.
fn is_retryable(error: &russh::Error, retry: SshConnectRetry) -> bool {
    match error {
        russh::Error::IO(error) => matches!(
            error.kind(),
            std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::NotFound
        ),
        russh::Error::Disconnect => retry == SshConnectRetry::Booting,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::SshKeypair;

    fn io_error(kind: io::ErrorKind) -> russh::Error {
        russh::Error::IO(io::Error::from(kind))
    }

    #[test]
    fn a_refused_reset_or_timed_out_connection_is_retried_either_way() {
        for retry in [SshConnectRetry::Transient, SshConnectRetry::Booting] {
            assert!(is_retryable(
                &io_error(io::ErrorKind::ConnectionRefused),
                retry
            ));
            assert!(is_retryable(
                &io_error(io::ErrorKind::ConnectionReset),
                retry
            ));
            assert!(is_retryable(&io_error(io::ErrorKind::TimedOut), retry));
        }
    }

    #[test]
    fn a_dropped_connection_is_retried_only_while_booting() {
        assert!(is_retryable(
            &russh::Error::Disconnect,
            SshConnectRetry::Booting
        ));
        assert!(!is_retryable(
            &russh::Error::Disconnect,
            SshConnectRetry::Transient
        ));
    }

    #[test]
    fn a_server_that_answers_wrongly_is_final_even_while_booting() {
        for retry in [SshConnectRetry::Transient, SshConnectRetry::Booting] {
            assert!(!is_retryable(&russh::Error::UnknownKey, retry));
            assert!(!is_retryable(&russh::Error::Version, retry));
            assert!(!is_retryable(
                &io_error(io::ErrorKind::PermissionDenied),
                retry
            ));
        }
    }

    /// A listener that accepts each connection and closes it before it says
    /// hello, as QEMU's port forward does before the guest's SSH server
    /// listens. It reads what the client sends, so the close is a clean end
    /// of stream and not a reset.
    async fn dropping_listener() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _ = stream.shutdown().await;
                    let _ = stream.read_to_end(&mut Vec::new()).await;
                });
            }
        });
        port
    }

    fn options(port: u16, retry: SshConnectRetry) -> SshConnectOptions<(&'static str, u16)> {
        SshConnectOptions {
            private_key: SshKeypair::create().unwrap().private_key,
            addrs: ("127.0.0.1", port),
            username: "test".to_owned(),
            timeout: Duration::from_millis(300),
            retry,
            host_key_verification: HostKeyVerification::Disabled,
        }
    }

    #[test]
    fn a_session_asks_a_quiet_server_every_15_s_and_three_unanswered_asks_give_it_up() {
        let config = client_config();
        assert_eq!(config.keepalive_interval, Some(Duration::from_secs(15)));
        assert_eq!(config.keepalive_max, 3);
        assert_eq!(config.inactivity_timeout, None);
    }

    #[tokio::test]
    async fn a_booting_connect_waits_through_drops_and_names_the_last_error() {
        let port = dropping_listener().await;
        let start = Instant::now();
        let err = connect_with_retry(options(port, SshConnectRetry::Booting))
            .await
            .err()
            .expect("a server that only drops must not connect");
        assert!(start.elapsed() >= Duration::from_millis(300));
        assert!(
            matches!(
                err,
                SshConnectError::Timeout {
                    last: russh::Error::Disconnect,
                    ..
                }
            ),
            "expected a timeout naming the drop, got: {err:?}"
        );
        assert_eq!(
            err.to_string(),
            "timed out after 300ms waiting for the SSH server, last error: Disconnected"
        );
    }

    #[tokio::test]
    async fn a_transient_connect_gives_up_on_the_first_drop() {
        let port = dropping_listener().await;
        let err = connect_with_retry(options(port, SshConnectRetry::Transient))
            .await
            .err()
            .expect("a server that only drops must not connect");
        assert!(
            matches!(err, SshConnectError::Russh(russh::Error::Disconnect)),
            "expected the drop itself, got: {err:?}"
        );
    }
}
