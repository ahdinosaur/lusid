pub mod apt;
pub mod apt_repo;
pub mod aur;
pub mod brew;
pub mod command;
pub mod defaults;
pub mod directory;
pub mod file;
pub mod flatpak;
pub mod git;
pub mod group;
pub mod launchd;
pub mod pacman;
pub mod podman;
pub mod registry;
pub mod scheduled_task;
pub mod systemd;
pub mod user;
pub mod windows_service;
pub mod winget;

/// `text` as a call of Windows takes one: UTF-16 with a zero at its end.
/// `None` for a text that holds a zero, which a call would read as a
/// shorter text.
#[cfg(windows)]
pub(crate) fn wide(text: &str) -> Option<Vec<u16>> {
    (!text.contains('\0')).then(|| text.encode_utf16().chain([0]).collect())
}
