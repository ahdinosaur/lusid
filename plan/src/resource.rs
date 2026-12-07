//! Resource modules are the built-in declarative state types exposed to plans
//! under the `@resource/<id>` namespace (e.g. `@resource/apt`, `@resource/file`).
//! This module routes a plan item's module string to the matching [`ResourceType`] impl.

use lusid_params::{ParamsContext, ParseParams};
use lusid_resource::{
    ResourceParams, ResourceType, apt::Apt, apt_repo::AptRepo, aur::Aur, command::Command,
    directory::Directory, file::File, flatpak::Flatpak, flatpak_remote::FlatpakRemote, git::Git,
    group::Group, pacman::Pacman, podman::Podman, podman_compose::PodmanCompose, secret::Secret,
    systemd::Systemd, user::User,
};
use rimu::{Span, Spanned, Value};

use crate::PlanItemToResourceError;

/// Returns the resource id (e.g. `"apt"`) if `module` uses the `@resource/<id>`
/// prefix, otherwise `None` - meaning the module should be resolved as a nested
/// plan (or, if it uses `@operation/`, rejected as a top-level item elsewhere).
pub fn is_resource_module(module: &Spanned<String>) -> Option<&str> {
    module.inner().strip_prefix("@resource/")
}

/// Parse `params` into the typed [`ResourceParams`] of the given resource
/// id. `span` is the module string's, which an unknown id and an item
/// with no params are placed by.
/// `ctx` holds the project's directory, which a `host-path` is named
/// within.
pub fn resource_module(
    resource_module_id: &str,
    params: Option<Spanned<Value>>,
    span: Span,
    ctx: &ParamsContext,
) -> Result<ResourceParams, PlanItemToResourceError> {
    match resource_module_id {
        Apt::ID => resource_module_for_resource::<Apt>(params, &span, ctx).map(ResourceParams::Apt),
        AptRepo::ID => {
            resource_module_for_resource::<AptRepo>(params, &span, ctx).map(ResourceParams::AptRepo)
        }
        Aur::ID => resource_module_for_resource::<Aur>(params, &span, ctx).map(ResourceParams::Aur),
        File::ID => {
            resource_module_for_resource::<File>(params, &span, ctx).map(ResourceParams::File)
        }
        Directory::ID => resource_module_for_resource::<Directory>(params, &span, ctx)
            .map(ResourceParams::Directory),
        Flatpak::ID => {
            resource_module_for_resource::<Flatpak>(params, &span, ctx).map(ResourceParams::Flatpak)
        }
        FlatpakRemote::ID => resource_module_for_resource::<FlatpakRemote>(params, &span, ctx)
            .map(ResourceParams::FlatpakRemote),
        Pacman::ID => {
            resource_module_for_resource::<Pacman>(params, &span, ctx).map(ResourceParams::Pacman)
        }
        Podman::ID => {
            resource_module_for_resource::<Podman>(params, &span, ctx).map(ResourceParams::Podman)
        }
        PodmanCompose::ID => resource_module_for_resource::<PodmanCompose>(params, &span, ctx)
            .map(ResourceParams::PodmanCompose),
        Command::ID => {
            resource_module_for_resource::<Command>(params, &span, ctx).map(ResourceParams::Command)
        }
        Git::ID => resource_module_for_resource::<Git>(params, &span, ctx).map(ResourceParams::Git),
        Secret::ID => {
            resource_module_for_resource::<Secret>(params, &span, ctx).map(ResourceParams::Secret)
        }
        Systemd::ID => {
            resource_module_for_resource::<Systemd>(params, &span, ctx).map(ResourceParams::Systemd)
        }
        User::ID => {
            resource_module_for_resource::<User>(params, &span, ctx).map(ResourceParams::User)
        }
        Group::ID => {
            resource_module_for_resource::<Group>(params, &span, ctx).map(ResourceParams::Group)
        }
        other => Err(PlanItemToResourceError::UnsupportedResourceModuleId {
            id: other.to_string(),
            span,
        }),
    }
}

/// `span` is the module string's, which an item with no params is placed
/// by.
fn resource_module_for_resource<R: ResourceType>(
    params_value: Option<Spanned<Value>>,
    span: &Span,
    ctx: &ParamsContext,
) -> Result<R::Params, PlanItemToResourceError> {
    let params_value = params_value
        .ok_or_else(|| PlanItemToResourceError::MissingParams { span: span.clone() })?;
    R::Params::parse_params(params_value, ctx).map_err(PlanItemToResourceError::Parse)
}
