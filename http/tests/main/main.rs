//! The tests of the HTTP client as a program of its own. Each file here is
//! a module of it.

// Rests on a TLS stack that reads its CA certificates from files, as
// reqwest's does on Linux alone: a Mac's reads the keychain.
#[cfg(target_os = "linux")]
mod certificates;
