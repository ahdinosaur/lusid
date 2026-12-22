use lusid_cmd::{Command, CommandError};
use lusid_fs::{self as fs, FsError};
use lusid_system::{Hostname, User};
use russh::keys::PublicKey;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;

use crate::{instance::VmPaths, paths::ExecutablePaths};

#[derive(Error, Debug)]
pub enum CloudInitError {
    #[error(transparent)]
    Fs(#[from] FsError),

    #[error(transparent)]
    Yaml(#[from] serde_saphyr::ser_error::Error),

    #[error(transparent)]
    SshKey(#[from] russh::keys::ssh_key::Error),

    #[error(transparent)]
    Command(#[from] CommandError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CloudInitMetaData {
    instance_id: String,
    local_hostname: String,
}

/// The seed's `user-data`. It names no package for cloud-init to install:
/// `README.md`, step 2, says why.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CloudInitUserData {
    hostname: String,
    ssh_authorized_keys: Vec<String>,
    /// The login the caller gave, in the place of the image's own, or what
    /// the image's own login is given. Left out where the login is the
    /// image's and has no password.
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<CloudInitUser>,
    /// The groups made before any user is: the primary group of the login
    /// the caller gave.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    groups: Vec<String>,
}

/// cloud-init's `user` key: its values override the image's default user,
/// key by key, so the login keeps what the image gives its own and this
/// does not name, the shell among it, and the locked password where this
/// gives none. A `user` with a name is the login in the place of the
/// image's own, which is then not made. One with none is the image's own
/// login, with the keys this does name. `ssh_authorized_keys` at the top
/// level goes to whoever the default user is, so to this one.
///
/// Read in cloud-init's module reference, "Users and Groups"
/// (`reference/modules.html` of docs.cloud-init.io, the page of 26.2): "The
/// user dictionary values override the default_user configuration", a
/// `plain_text_passwd` "will be applied even if the user is preexisting",
/// and `lock_passwd` is "Default: `true`". Each was run on cloud-init 25.1.4
/// in Debian 13's image and on 26.2 in Arch's, the image's own login with a
/// password on Debian alone.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CloudInitUser {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    homedir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary_group: Option<String>,
    sudo: String,
    /// The login's password, as text. cloud-init applies it to a user who
    /// is there already too.
    #[serde(skip_serializing_if = "Option::is_none")]
    plain_text_passwd: Option<String>,
    /// `false` beside a password: cloud-init locks a user's password where
    /// this is left out, and `sudo` takes no locked password.
    #[serde(skip_serializing_if = "Option::is_none")]
    lock_passwd: Option<bool>,
}

/// The `sudo` rule of a login with no password: every command, as any user,
/// with nothing asked. Each `sudo` of a run needs it. cloud-init writes it
/// to `/etc/sudoers.d/90-cloud-init-users`, and the last rule that matches
/// decides (sudoers(5)): a rule that asks, which a plan lands in a file read
/// before it, as `10-wheel`, leaves every command granted and `sudo -v`
/// asking (`verifypw`), and no `sudo` of a run is `-v`.
const SUDO_ASKS_NOTHING: &str = "ALL=(ALL) NOPASSWD:ALL";

/// The `sudo` rule of a login with a password: every command, as any user,
/// once the login's password is given.
const SUDO_ASKS_THE_PASSWORD: &str = "ALL=(ALL) ALL";

/// The text of the seed's `user-data`, a pure function of the hostname, the
/// VM's own public key, the login the VM is made with, `None` for the
/// image's own, and the login's password, `None` for a login whose `sudo`
/// asks nothing.
///
/// A login the caller gave is cloud-init's default user in the place of the
/// image's ([`CloudInitUser`]), with its home and its primary group as
/// given. A login that names no primary group, as no entry of a Linux
/// machine declares, is made with the one cloud-init gives it. The group
/// is listed under `groups` too, which cloud-init makes
/// before any user: it makes a user's primary group itself only where the
/// user has other groups to be made.
///
/// With a password the login is given it, unlocked, and a `sudo` rule that
/// asks for it, whichever login it is. The seed of the image's own login
/// with no password says nothing of a user.
fn user_data(
    hostname: &str,
    ssh_public_key: &str,
    login: Option<&User>,
    password: Option<&str>,
) -> Result<String, CloudInitError> {
    let user = (login.is_some() || password.is_some()).then(|| CloudInitUser {
        name: login.map(|login| login.name.clone()),
        homedir: login.map(|login| login.home.clone()),
        primary_group: login.and_then(|login| login.primary_group.clone()),
        sudo: match password {
            Some(_) => SUDO_ASKS_THE_PASSWORD,
            None => SUDO_ASKS_NOTHING,
        }
        .to_owned(),
        plain_text_passwd: password.map(str::to_owned),
        lock_passwd: password.map(|_| false),
    });
    let user_data = CloudInitUserData {
        hostname: hostname.to_owned(),
        ssh_authorized_keys: vec![ssh_public_key.to_owned()],
        user,
        groups: login
            .and_then(|login| login.primary_group.clone())
            .into_iter()
            .collect(),
    };
    Ok(format!(
        "#cloud-config\n{}",
        serde_saphyr::to_string(&user_data)?
    ))
}

pub(super) async fn setup_cloud_init(
    executables: &ExecutablePaths,
    paths: &VmPaths<'_>,
    instance_id: &str,
    hostname: &Hostname,
    ssh_public_key: &PublicKey,
    login: Option<&User>,
    password: Option<&str>,
) -> Result<(), CloudInitError> {
    let meta_data_path = paths.cloud_init_meta_data_path();
    let user_data_path = paths.cloud_init_user_data_path();
    let image_path = paths.cloud_init_image_path();

    if !fs::path_exists(&meta_data_path).await? {
        let meta_data = CloudInitMetaData {
            instance_id: instance_id.to_owned(),
            local_hostname: hostname.to_string(),
        };
        fs::write_file(
            &meta_data_path,
            serde_saphyr::to_string(&meta_data)?.as_bytes(),
        )
        .await?;
    }

    if !fs::path_exists(&user_data_path).await? {
        let user_data = user_data(
            hostname.as_ref(),
            &ssh_public_key.to_openssh()?,
            login,
            password,
        )?;
        fs::write_file(&user_data_path, user_data.as_bytes()).await?;
    }

    if !fs::path_exists(&image_path).await? {
        Command::new(executables.mkisofs())
            .arg("-RJ")
            .arg("-V")
            .arg("cidata")
            .arg("-o")
            .arg(&image_path)
            .arg("-graft-points")
            .arg(format!("/meta-data={}", meta_data_path.to_string_lossy()))
            .arg(format!("/user-data={}", user_data_path.to_string_lossy()))
            .run()
            .await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIVmsOwnKey";

    #[test]
    fn the_seed_of_a_vm_made_with_the_image_s_login_holds_a_hostname_and_one_key_asks_for_no_package_and_names_no_user()
     {
        let seed = user_data("web-a", KEY, None, None).expect("the seed");

        assert_eq!(
            seed,
            "#cloud-config\n\
             hostname: web-a\n\
             ssh_authorized_keys:\n\
             - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIVmsOwnKey\n"
        );
    }

    fn mikey() -> User {
        User {
            name: "mikey".to_owned(),
            home: PathBuf::from("/srv/people/mikey"),
            primary_group: Some("staff".to_owned()),
        }
    }

    #[test]
    fn the_seed_of_a_login_with_a_password_holds_the_password_unlocks_it_and_gives_a_sudo_rule_that_asks()
     {
        let seed = user_data("desk", KEY, Some(&mikey()), Some("rehearsal")).expect("the seed");

        assert_eq!(
            seed,
            "#cloud-config\n\
             hostname: desk\n\
             ssh_authorized_keys:\n\
             - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIVmsOwnKey\n\
             user:\n  name: mikey\n  homedir: /srv/people/mikey\n  primary_group: staff\n  \
             sudo: ALL=(ALL) ALL\n  plain_text_passwd: rehearsal\n  lock_passwd: false\n\
             groups:\n\
             - staff\n"
        );
        assert!(!seed.contains("NOPASSWD"), "{seed}");
    }

    /// The image's own login is given the password too: the seed names no
    /// user, so the keys go to the image's default one, which is made.
    #[test]
    fn the_seed_of_the_image_s_login_with_a_password_gives_that_login_the_password_and_a_sudo_rule_that_asks_and_names_no_user()
     {
        let seed = user_data("web-a", KEY, None, Some("rehearsal")).expect("the seed");

        assert_eq!(
            seed,
            "#cloud-config\n\
             hostname: web-a\n\
             ssh_authorized_keys:\n\
             - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIVmsOwnKey\n\
             user:\n  sudo: ALL=(ALL) ALL\n  plain_text_passwd: rehearsal\n  lock_passwd: false\n"
        );
    }

    /// A password that YAML reads as a number, a truth value or nothing,
    /// or that holds its marks, is text to cloud-init all the same.
    #[test]
    fn a_password_that_yaml_would_read_as_another_type_is_read_back_from_the_seed_as_the_text_it_is()
     {
        for password in [
            "12345", "true", "no", "null", "~", "a: b", " led", "#hash", "'q\"", "{}", "- x",
        ] {
            let seed = user_data("desk", KEY, Some(&mikey()), Some(password)).expect("the seed");
            let read: CloudInitUserData = serde_saphyr::from_str(&seed).expect("the seed reads");

            assert_eq!(
                read.user.and_then(|user| user.plain_text_passwd).as_deref(),
                Some(password),
                "{seed}"
            );
        }
    }

    #[test]
    fn the_seed_of_a_vm_made_with_a_login_names_that_user_its_home_its_primary_group_the_vm_s_key_and_a_sudo_that_asks_nothing_and_does_not_make_the_image_s_login()
     {
        let login = User {
            name: "mikey".to_owned(),
            home: PathBuf::from("/srv/people/mikey"),
            primary_group: Some("staff".to_owned()),
        };

        let seed = user_data("desk", KEY, Some(&login), None).expect("the seed");

        assert_eq!(
            seed,
            "#cloud-config\n\
             hostname: desk\n\
             ssh_authorized_keys:\n\
             - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIVmsOwnKey\n\
             user:\n  name: mikey\n  homedir: /srv/people/mikey\n  primary_group: staff\n  \
             sudo: ALL=(ALL) NOPASSWD:ALL\n\
             groups:\n\
             - staff\n"
        );
    }
}
