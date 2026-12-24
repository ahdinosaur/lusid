//! Resource modules are the built-in declarative state types exposed to plans
//! under the `@resource/<id>` namespace (e.g. `@resource/apt`, `@resource/file`).
//! This module routes a plan item's module string to the matching [`ResourceType`] impl.

use lusid_params::{DeclaredParams, ParamsContext, ParseParams};
use lusid_resource::{
    ResourceParams, ResourceType, apt::Apt, apt_refresh::AptRefresh, apt_repo::AptRepo,
    apt_upgrade::AptUpgrade, aur::Aur, brew::Brew, brew_refresh::BrewRefresh,
    brew_upgrade::BrewUpgrade, command::Command, defaults::Defaults, directory::Directory,
    file::File, flatpak::Flatpak, flatpak_remote::FlatpakRemote, git::Git, group::Group,
    launchd::Launchd, pacman::Pacman, pacman_upgrade::PacmanUpgrade, podman::Podman,
    registry::Registry, scheduled_task::ScheduledTask, secret::Secret, systemd::Systemd,
    user::User, windows_service::WindowsService, winget::Winget, winget_upgrade::WingetUpgrade,
};
use lusid_system::Os;
use rimu::{Span, Spanned, Value};

use crate::{PlanItemToResourceError, Systems};

/// Returns the resource id (e.g. `"apt"`) if `module` uses the `@resource/<id>`
/// prefix, otherwise `None` - meaning the module should be resolved as a nested
/// plan (or, if it uses `@operation/`, rejected as a top-level item elsewhere).
pub fn is_resource_module(module: &Spanned<String>) -> Option<&str> {
    module.inner().strip_prefix("@resource/")
}

/// Parse `params` into the typed [`ResourceParams`] of the given resource
/// id. `span` is the module string's, which an unknown id, a type that
/// is not for `os` and an item with no params are placed by.
/// `ctx` holds the project's directory, which a `host-path` is named
/// within. `os` is the declared system's, never one read off a machine.
pub fn resource_module(
    resource_module_id: &str,
    params: Option<Spanned<Value>>,
    span: Span,
    ctx: &ParamsContext,
    os: &Os,
) -> Result<ResourceParams, PlanItemToResourceError> {
    match resource_module_id {
        Apt::ID => {
            resource_module_for_resource::<Apt>(params, &span, ctx, os).map(ResourceParams::Apt)
        }
        AptRefresh::ID => resource_module_for_resource::<AptRefresh>(params, &span, ctx, os)
            .map(ResourceParams::AptRefresh),
        AptRepo::ID => resource_module_for_resource::<AptRepo>(params, &span, ctx, os)
            .map(ResourceParams::AptRepo),
        AptUpgrade::ID => resource_module_for_resource::<AptUpgrade>(params, &span, ctx, os)
            .map(ResourceParams::AptUpgrade),
        Aur::ID => {
            resource_module_for_resource::<Aur>(params, &span, ctx, os).map(ResourceParams::Aur)
        }
        Brew::ID => {
            resource_module_for_resource::<Brew>(params, &span, ctx, os).map(ResourceParams::Brew)
        }
        BrewRefresh::ID => resource_module_for_resource::<BrewRefresh>(params, &span, ctx, os)
            .map(ResourceParams::BrewRefresh),
        BrewUpgrade::ID => resource_module_for_resource::<BrewUpgrade>(params, &span, ctx, os)
            .map(ResourceParams::BrewUpgrade),
        Defaults::ID => resource_module_for_resource::<Defaults>(params, &span, ctx, os)
            .map(ResourceParams::Defaults),
        Launchd::ID => resource_module_for_resource::<Launchd>(params, &span, ctx, os)
            .map(ResourceParams::Launchd),
        File::ID => {
            resource_module_for_resource::<File>(params, &span, ctx, os).map(ResourceParams::File)
        }
        Directory::ID => resource_module_for_resource::<Directory>(params, &span, ctx, os)
            .map(ResourceParams::Directory),
        Flatpak::ID => resource_module_for_resource::<Flatpak>(params, &span, ctx, os)
            .map(ResourceParams::Flatpak),
        FlatpakRemote::ID => resource_module_for_resource::<FlatpakRemote>(params, &span, ctx, os)
            .map(ResourceParams::FlatpakRemote),
        Pacman::ID => resource_module_for_resource::<Pacman>(params, &span, ctx, os)
            .map(ResourceParams::Pacman),
        PacmanUpgrade::ID => resource_module_for_resource::<PacmanUpgrade>(params, &span, ctx, os)
            .map(ResourceParams::PacmanUpgrade),
        Podman::ID => resource_module_for_resource::<Podman>(params, &span, ctx, os)
            .map(ResourceParams::Podman),
        Registry::ID => resource_module_for_resource::<Registry>(params, &span, ctx, os)
            .map(ResourceParams::Registry),
        ScheduledTask::ID => resource_module_for_resource::<ScheduledTask>(params, &span, ctx, os)
            .map(ResourceParams::ScheduledTask),
        WindowsService::ID => {
            resource_module_for_resource::<WindowsService>(params, &span, ctx, os)
                .map(ResourceParams::WindowsService)
        }
        Winget::ID => resource_module_for_resource::<Winget>(params, &span, ctx, os)
            .map(ResourceParams::Winget),
        WingetUpgrade::ID => resource_module_for_resource::<WingetUpgrade>(params, &span, ctx, os)
            .map(ResourceParams::WingetUpgrade),
        Command::ID => resource_module_for_resource::<Command>(params, &span, ctx, os)
            .map(ResourceParams::Command),
        Git::ID => {
            resource_module_for_resource::<Git>(params, &span, ctx, os).map(ResourceParams::Git)
        }
        Secret::ID => resource_module_for_resource::<Secret>(params, &span, ctx, os)
            .map(ResourceParams::Secret),
        Systemd::ID => resource_module_for_resource::<Systemd>(params, &span, ctx, os)
            .map(ResourceParams::Systemd),
        User::ID => {
            resource_module_for_resource::<User>(params, &span, ctx, os).map(ResourceParams::User)
        }
        Group::ID => {
            resource_module_for_resource::<Group>(params, &span, ctx, os).map(ResourceParams::Group)
        }
        other => Err(PlanItemToResourceError::UnsupportedResourceModuleId {
            id: other.to_string(),
            span,
        }),
    }
}

/// Where an item's params write `param`: the value's span, or `None` where
/// the item leaves it out or its params are no object.
fn place_of_param(params: &Spanned<Value>, param: &str) -> Option<Span> {
    match params.inner() {
        Value::Object(map) => map.get(param).map(|value| value.span().clone()),
        _ => None,
    }
}

/// Whether an item of `R` may hold no param: one of the type's shapes
/// requires none, and no param's value picks it.
fn takes_no_required_param<R: ResourceType>() -> bool {
    let mut shapes = <R::Params as DeclaredParams>::SHAPES.iter();
    shapes.any(|shape| shape.when.is_none() && shape.required.is_empty())
}

/// `span` is the module string's, which an item with no params is placed
/// by. A type that is not for `os` is refused before its params are read:
/// what they should hold is nothing the plan's author can mend there. A
/// type that is for `os` and takes one of the item's params on another
/// system alone is refused once they are read
/// ([`ResourceType::refused_on`]), where the item writes that param.
fn resource_module_for_resource<R: ResourceType>(
    params_value: Option<Spanned<Value>>,
    span: &Span,
    ctx: &ParamsContext,
    os: &Os,
) -> Result<R::Params, PlanItemToResourceError> {
    if !R::SYSTEMS.contains(&os.kind()) {
        return Err(PlanItemToResourceError::NotForSystem {
            id: R::ID,
            os: os.kind(),
            systems: Systems(R::SYSTEMS),
            span: span.clone(),
        });
    }
    let params_value = match params_value {
        Some(params_value) => params_value,
        // An item of a type that takes no required param may leave its
        // `params` out: it then reads as one with none, at its module.
        None if takes_no_required_param::<R>() => {
            Spanned::new(Value::Object(Default::default()), span.clone())
        }
        None => return Err(PlanItemToResourceError::MissingParams { span: span.clone() }),
    };
    // The parse takes the value apart, and a refusal is placed where the
    // item wrote its param.
    let written = params_value.clone();
    let params =
        R::Params::parse_params(params_value, ctx).map_err(PlanItemToResourceError::Parse)?;
    if let Some(refused) = R::refused_on(&params, os.kind()) {
        let place = place_of_param(&written, refused.param);
        return Err(PlanItemToResourceError::ParamNotOnSystem {
            id: R::ID,
            refused,
            // A param the item leaves out is placed at its module.
            span: place.unwrap_or_else(|| span.clone()),
        });
    }
    Ok(params)
}
