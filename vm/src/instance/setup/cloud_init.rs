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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CloudInitUserData {
    hostname: String,
    ssh_authorized_keys: Vec<String>,
    packages: Vec<String>,
    /// The login the caller gave, in the place of the image's own. Left out
    /// where the login is the image's.
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<CloudInitUser>,
    /// The groups made before any user is: the primary group of the login
    /// the caller gave.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    groups: Vec<String>,
}

/// cloud-init's `user` key: its values override the image's default user,
/// key by key, so the login keeps what the image gives its own and this
/// does not name, the shell and the locked password among it. The image's
/// own login is then not made. `ssh_authorized_keys` at the top level goes
/// to whoever the default user is, so to this one.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CloudInitUser {
    name: String,
    homedir: PathBuf,
    primary_group: String,
    sudo: String,
}

/// The `sudo` rule of a login the caller gave: every command, as any user,
/// with nothing asked. Each `sudo -n` of a run needs it.
const SUDO_ASKS_NOTHING: &str = "ALL=(ALL) NOPASSWD:ALL";

/// The text of the seed's `user-data`, a pure function of the hostname, the
/// VM's own public key and the login the VM is made with: `None` for the
/// image's own login, of which the seed then says nothing.
///
/// A login the caller gave is cloud-init's default user in the place of the
/// image's ([`CloudInitUser`]), with its home and its primary group as
/// given. The group is listed under `groups` too, which cloud-init makes
/// before any user: it makes a user's primary group itself only where the
/// user has other groups to be made.
fn user_data(
    hostname: &str,
    ssh_public_key: &str,
    login: Option<&User>,
) -> Result<String, CloudInitError> {
    let user_data = CloudInitUserData {
        hostname: hostname.to_owned(),
        ssh_authorized_keys: vec![ssh_public_key.to_owned()],
        packages: vec!["openssh".to_owned()],
        user: login.map(|login| CloudInitUser {
            name: login.name.clone(),
            homedir: login.home.clone(),
            primary_group: login.primary_group.clone(),
            sudo: SUDO_ASKS_NOTHING.to_owned(),
        }),
        groups: login
            .map(|login| vec![login.primary_group.clone()])
            .unwrap_or_default(),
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
        let user_data = user_data(hostname.as_ref(), &ssh_public_key.to_openssh()?, login)?;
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
    fn the_seed_of_a_vm_made_with_the_image_s_login_holds_a_hostname_one_key_and_one_package_and_names_no_user()
     {
        let seed = user_data("web-a", KEY, None).expect("the seed");

        assert_eq!(
            seed,
            "#cloud-config\n\
             hostname: web-a\n\
             ssh_authorized_keys:\n\
             - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIVmsOwnKey\n\
             packages:\n\
             - openssh\n"
        );
    }

    #[test]
    fn the_seed_of_a_vm_made_with_a_login_names_that_user_its_home_its_primary_group_the_vm_s_key_and_a_sudo_that_asks_nothing_and_does_not_make_the_image_s_login()
     {
        let login = User {
            name: "mikey".to_owned(),
            home: PathBuf::from("/srv/people/mikey"),
            primary_group: "staff".to_owned(),
        };

        let seed = user_data("desk", KEY, Some(&login)).expect("the seed");

        assert_eq!(
            seed,
            "#cloud-config\n\
             hostname: desk\n\
             ssh_authorized_keys:\n\
             - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIVmsOwnKey\n\
             packages:\n\
             - openssh\n\
             user:\n  name: mikey\n  homedir: /srv/people/mikey\n  primary_group: staff\n  \
             sudo: ALL=(ALL) NOPASSWD:ALL\n\
             groups:\n\
             - staff\n"
        );
    }
}
