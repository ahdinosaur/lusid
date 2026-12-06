//! A fetch on a machine with no CA certificates says what the machine lacks.
//!
//! Where `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, the TLS stack reads its
//! certificates from what they name and nowhere else. They are a process's
//! environment, so the test runs its body in a child of its own, with an
//! empty certificates file named there.

use std::process::Command;

use lusid_http::{HttpClient, HttpError};

/// Set in the child that runs the body, and nowhere else.
const IN_CHILD: &str = "LUSID_HTTP_TEST_NO_CA_CERTIFICATES";

#[test]
fn a_fetch_on_a_machine_with_no_ca_certificates_names_what_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    if std::env::var_os(IN_CHILD).is_some() {
        return fetch_and_check(dir.path());
    }

    let certificates = dir.path().join("no-ca-certificates.pem");
    std::fs::write(&certificates, "").unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "certificates::a_fetch_on_a_machine_with_no_ca_certificates_names_what_is_missing",
            "--nocapture",
        ])
        .env(IN_CHILD, "1")
        .env("SSL_CERT_FILE", &certificates)
        .env_remove("SSL_CERT_DIR")
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    // A filter that names no test passes too, so the child must say it ran one.
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
}

fn fetch_and_check(dir: &std::path::Path) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = HttpClient::new();
    let result = runtime
        .block_on(client.download_file("https://example.invalid/key.asc", dir.join("key.asc")));

    let Err(error @ HttpError::NoCaCertificates(_)) = result else {
        panic!("expected no CA certificates, got {result:?}");
    };
    let message = error.to_string();
    assert!(message.contains("no CA certificates"), "{message}");
    assert!(message.contains("`ca-certificates`"), "{message}");
}
