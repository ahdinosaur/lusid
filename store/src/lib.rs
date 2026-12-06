//! Abstract content-addressed store for file-like bytes referenced by a plan.
//!
//! [`Store`] multiplexes over one or more [`SubStore`] backends. Today there's only
//! `LocalFile` (read straight off disk), but the shape is deliberately extensible:
//! future backends could cover HTTP URLs, git blobs, or content-hashed blobs living
//! in the XDG cache directory.
//
// TODO(cc): the only backend today is a thin wrapper around `tokio::fs::read`. When
// adding remote backends, wire up the `cache_dir` argument that `SubStore::new`
// already receives (currently ignored by `LocalFileStore`).

use async_trait::async_trait;
use displaydoc::Display;
use std::{
    fmt::Debug,
    io,
    path::{Path, PathBuf},
};
use thiserror::Error;

/// A single storage backend (e.g. local file, remote URL, git blob).
#[async_trait]
pub trait SubStore {
    type ItemId;
    type Error: Debug;

    fn new(cache_dir: PathBuf) -> Self;

    async fn read(&mut self, id: &Self::ItemId) -> Result<Vec<u8>, Self::Error>;
}

/// Multiplexed store: dispatches a [`StoreItemId`] to the right backend.
/// It keeps which local files it read, so that whoever read a plan through
/// it can say which files the plan is made of.
#[derive(Debug, Clone)]
pub struct Store {
    local_file_store: LocalFileStore,
    local_files_read: Vec<PathBuf>,
}

/// Tagged identifier for a store item - picks which backend handles the read.
#[derive(Debug, Clone)]
pub enum StoreItemId {
    LocalFile(PathBuf),
}

#[derive(Debug, Error, Display)]
pub enum StoreError {
    /// Local file store failed: {0}
    LocalFile(#[from] io::Error),
}

impl Store {
    pub fn new(cache_dir: &Path) -> Self {
        Self {
            local_file_store: LocalFileStore::new(cache_dir.join("files")),
            local_files_read: Vec::new(),
        }
    }

    pub async fn read(&mut self, id: &StoreItemId) -> Result<Vec<u8>, StoreError> {
        match id {
            StoreItemId::LocalFile(id) => {
                let bytes = self.local_file_store.read(id).await?;
                self.local_files_read.push(id.clone());
                Ok(bytes)
            }
        }
    }

    /// Each local file this store read, in the order of the reads, as the
    /// read named it. A file read twice is there twice, and a read that
    /// failed is not there.
    pub fn local_files_read(&self) -> &[PathBuf] {
        &self.local_files_read
    }
}

#[derive(Debug, Clone, Default)]
pub struct LocalFileStore;

#[async_trait]
impl SubStore for LocalFileStore {
    type ItemId = PathBuf;
    type Error = io::Error;

    fn new(_cache_dir: PathBuf) -> Self {
        Self
    }

    async fn read(&mut self, id: &Self::ItemId) -> Result<Vec<u8>, Self::Error> {
        tokio::fs::read(id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_store_keeps_each_local_file_it_read_and_none_whose_read_failed() {
        let dir = tempfile::TempDir::new().expect("create the scratch directory");
        let there = dir.path().join("there.lusid");
        let missing = dir.path().join("missing.lusid");
        std::fs::write(&there, "plan").expect("write the file");
        let mut store = Store::new(&dir.path().join("cache"));

        let read = store.read(&StoreItemId::LocalFile(there.clone())).await;
        let failed = store.read(&StoreItemId::LocalFile(missing)).await;

        assert_eq!(read.expect("the file is there"), b"plan");
        assert!(failed.is_err());
        assert_eq!(store.local_files_read(), [there]);
    }
}
