//! Planning: turn a `.lusid` plan (written in Rimu) into a tree of typed resource params.
//!
//! The entry point is [`plan`]. Given a root [`PlanId`] (a plan file's name in the project,
//! eventually also git), optional Rimu params, and a reference to the current [`System`], it:
//!
//! 1. Reads the plan source from the [`Store`].
//! 2. Parses + evaluates Rimu into a [`Plan`] (via [`load::load`]).
//! 3. Validates user params against the plan's `params` schema.
//! 4. Invokes the plan's `setup(params, system)` function to get a list of `PlanItem`s.
//! 5. For each item, either:
//!    - If `module` starts with `@resource/<id>` → convert to [`ResourceParams`] (a leaf).
//!    - Otherwise → resolve the module against the calling file's name, by its text,
//!      recurse, and attach as a subtree (a branch).
//!
//! The result is a [`PlanTree<ResourceParams>`] whose branch/leaf metadata carries the
//! [`PlanNodeId`] identifiers used by causality scheduling downstream, and beside it the
//! keys the plan files name to forget ([`ForgetKey`]).

use displaydoc::Display;
use lusid_params::{
    ParamsContext, ParamsValidationError, ParseError, in_a_file, innermost_span, validate,
};
use lusid_resource::{ResourceParams, user::UserRefusal};
use lusid_store::{Store, StoreError, StoreItemId};
use lusid_system::{OsKind, System};
use rimu::{Span, Spanned, Value};
use std::string::FromUtf8Error;
use thiserror::Error;

mod atom;
mod conflict;
mod entry;
mod eval;
mod forget;
mod id;
mod load;
mod merge;
mod model;
mod operation;
mod path;
mod resource;
mod select;
mod tree;

pub use crate::atom::Atom;
pub use crate::conflict::{ItemPlace, KeyConflict, atoms_by_key, check_keys};
pub use crate::entry::{EntryField, EntryNamesNothing, check_entries};
pub use crate::forget::{ForgetKey, ForgetNamesAnAtom, check_forget};
pub use crate::id::{PlanId, PlanNameError, PlanNodeId, SubItemScope};
pub use crate::merge::{MergeCycle, MergeError, merge_atoms};
pub use crate::model::Requirement;
pub use crate::path::{ItemId, ItemIdError, PlanPath, PlanPathError};
pub use crate::select::{NothingNamed, Selected, SelectionName, SelectionNameError, select};
pub use crate::tree::*;
use crate::{
    eval::{EvalError, evaluate},
    load::{LoadError, load},
    model::Plan,
    operation::is_operation_module,
    resource::{is_resource_module, resource_module},
};

#[derive(Debug, Error, Display)]
pub enum PlanError {
    /// Failed to read the plan file "{plan}": {source}
    StoreRead {
        /// The plan file's name.
        plan: String,
        #[source]
        source: StoreError,
    },

    /// Failed to decode plan source as UTF-8: {0}
    InvalidUtf8(#[from] FromUtf8Error),

    /// Failed to load plan source: {0}
    Load(#[from] LoadError),

    /// Parameter validation failed: {0}
    Validate(#[from] ParamsValidationError),

    /// Failed to evaluate plan setup: {0}
    Eval(#[from] EvalError),

    /// Failed to convert plan item to resource: {0}
    PlanItemToResource(#[from] PlanItemToResourceError),
}

impl PlanError {
    /// Where in a plan file this error points: the innermost span it
    /// carries. `None` for an error that carries none, and for one whose
    /// only span is in no file, as that of a parameter given on the command
    /// line that the plan does not declare.
    pub fn span(&self) -> Option<Span> {
        let span = match self {
            Self::Load(error) => error.span(),
            Self::Validate(error) => error.span(),
            Self::Eval(error) => error.span(),
            Self::PlanItemToResource(error) => error.span(),
            Self::StoreRead { .. } | Self::InvalidUtf8(_) => None,
        };
        span.and_then(in_a_file)
    }

    /// Whether this error refuses a path for a `..` that follows a
    /// symlink: a `module`, or a host path an item or a handler of its
    /// `on_change` reads, in this plan or in a nested one. The symlink is
    /// on the machine the plan was read on, so a read of the plan on a
    /// copy of the project that holds no symlink does not meet it.
    pub fn dot_dot_after_symlink(&self) -> bool {
        match self {
            Self::PlanItemToResource(error) => error.dot_dot_after_symlink(),
            Self::StoreRead { .. }
            | Self::InvalidUtf8(_)
            | Self::Load(_)
            | Self::Validate(_)
            | Self::Eval(_) => false,
        }
    }

    /// The plan this error arose in: `root`, the plan that was planned, or
    /// the nested plan furthest down that failed.
    pub fn plan_id<'a>(&'a self, root: &'a PlanId) -> &'a PlanId {
        match self {
            Self::PlanItemToResource(PlanItemToResourceError::PlanSubtree { plan_id, error }) => {
                error.plan_id(plan_id)
            }
            _ => root,
        }
    }
}

/// What a plan describes: [`plan`]'s result.
#[derive(Debug, Clone)]
pub struct Described {
    /// The tree of typed resource params.
    pub tree: PlanTree<ResourceParams>,

    /// The keys the plan names to forget: the `forget` of the plan file
    /// and of each plan file it calls, in the order the files were read.
    /// A file called twice gives its keys twice.
    pub forget: Vec<ForgetKey>,
}

/// Plan a `.lusid` file recursively, producing a tree of typed resource params
/// and the keys the plan names to forget.
///
/// Wraps the recursive subplan in a root [`PlanTree::Branch`] with default metadata so
/// callers always get a tree (never a bare list).
///
/// `ctx` carries the project's directory as this machine holds it. Each plan
/// file is read from under it, at its name, and it is the fallback root
/// used to resolve relative `host-path` strings. The same `ctx` is shared across the
/// whole plan tree: each plan's `validate` rewrites string-shaped paths into
/// the typed Rimu variants before forwarding, so a sub-plan only ever sees a
/// `Value::String` for a `host-path` field if a literal one was written
/// in-source (in which case the literal's span source anchors the resolution
/// directly, not `ctx`).
#[tracing::instrument(skip_all)]
pub async fn plan(
    plan_id: PlanId,
    params_value: Option<Spanned<Value>>,
    ctx: &ParamsContext,
    store: &mut Store,
    system: &System,
) -> Result<Described, PlanError> {
    tracing::debug!("Plan {plan_id:?} with params {params_value:?}");
    let mut forget = Vec::new();
    let children =
        plan_recursive(plan_id, &[], params_value, ctx, store, system, &mut forget).await?;
    let tree = PlanTree::Branch {
        children,
        meta: PlanMeta::default(),
    };
    tracing::trace!("Planned resource tree: {:?}", tree);
    Ok(Described { tree, forget })
}

/// Recurse into a plan, producing its item subtrees. `calls` holds the ids
/// of the plan calls that reach this plan from the root, outermost first -
/// empty at the top-level call, one element deeper per nesting. Each item's
/// path is `calls` and then its own id, so two invocations of the same
/// subplan don't collide on their inner item ids. The keys each plan file
/// read names to forget are added to `forget`.
async fn plan_recursive(
    plan_id: PlanId,
    calls: &[ItemId],
    params_value: Option<Spanned<Value>>,
    ctx: &ParamsContext,
    store: &mut Store,
    system: &System,
    forget: &mut Vec<ForgetKey>,
) -> Result<Vec<PlanTree<ResourceParams>>, PlanError> {
    let root = ctx.root_path();
    let bytes = store
        .read(&StoreItemId::LocalFile(plan_id.location(root)))
        .await
        .map_err(|source| PlanError::StoreRead {
            plan: plan_id.name(),
            source,
        })?;
    let code = String::from_utf8(bytes)?;
    let plan = load(&code, plan_id.source_id(root))?;

    let Plan {
        name: _,
        version: _,
        params: param_types,
        setup,
        forget: named,
    } = plan.into_inner();
    forget.extend(named.into_iter().map(|key| {
        let (key, span) = key.take();
        ForgetKey {
            key,
            span,
            plan_id: plan_id.clone(),
        }
    }));

    // `validate` returns the coerced params value: relative `host-path`
    // strings have been rewritten into `Value::HostPath`, etc. Feeding the
    // coerced value into `evaluate` is what makes parent → sub-plan
    // forwarding work - by the time a forwarded value reaches a sub-plan's
    // `validate`, it's already typed and just passes through.
    let coerced_params = validate(param_types.as_ref(), params_value, ctx)?;

    let plan_items = evaluate(setup, coerced_params, system)?;

    let mut resources = Vec::with_capacity(plan_items.len());
    for plan_item in plan_items {
        let node = Box::pin(plan_item_to_resource(
            plan_item, &plan_id, calls, ctx, store, system, forget,
        ))
        .await?;
        resources.push(node);
    }

    Ok(resources)
}

/// The systems a resource type says it is for, which print as a list:
/// `linux, macos`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Systems(pub &'static [OsKind]);

impl std::fmt::Display for Systems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, kind) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            kind.fmt(f)?;
        }
        Ok(())
    }
}

#[derive(Debug, Error, Display)]
pub enum PlanItemToResourceError {
    /// Missing required parameters in plan item
    MissingParams {
        /// The item's module string.
        span: Span,
    },

    /// Failed to parse parameters for resource: {0}
    Parse(Spanned<ParseError>),

    /// unknown @resource/ module: "{id}"
    UnsupportedResourceModuleId { id: String, span: Span },

    /// `@resource/{id}` is not for {os}: it is for {systems}
    NotForSystem {
        id: &'static str,
        /// The kind of the declared system's OS.
        os: OsKind,
        /// The systems the type says it is for.
        systems: Systems,
        span: Span,
    },

    /// `@resource/user` {refusal}
    UserNotOnSystem {
        /// What the item writes that its declared system does not take.
        refusal: UserRefusal,
        /// The param, or the item's module string where it is left out.
        span: Span,
    },

    /// operations cannot appear at the top level - `@operation/{id}` is only valid inside `on_change`. To run an action when a resource changes, attach it via `on_change` on the relevant `@resource/*`. For idempotent imperative actions at the top level, see `@resource/command`.
    OperationModuleAsTopLevel { id: String, span: Span },

    /// `on_change` is only valid on `@resource/*` plan items, got `{module}`
    OnChangeOnNonResource { module: String, span: Span },

    /// `on_change` items must be `@operation/<id>`, got `{module}`. Resources describe desired state; operations describe imperative actions.
    OnChangeItemModuleNotAnOperation { module: String, span: Span },

    /// unknown @operation/ module: `{id}`. Available: {available}
    UnsupportedOperationModuleId {
        id: String,
        available: String,
        span: Span,
    },

    /// module "{module}" names no plan file of the project: {error}
    Module {
        module: String,
        #[source]
        error: PlanNameError,
        span: Span,
    },

    /// Failed to compute subtree for nested plan: {error}
    PlanSubtree {
        /// The nested plan.
        plan_id: PlanId,
        #[source]
        error: Box<PlanError>,
    },
}

impl PlanItemToResourceError {
    /// As [`PlanError::dot_dot_after_symlink`].
    fn dot_dot_after_symlink(&self) -> bool {
        match self {
            Self::Parse(error) => error.inner().dot_dot_after_symlink(),
            Self::Module { error, .. } => {
                matches!(error, PlanNameError::DotDotAfterSymlink { .. })
            }
            Self::PlanSubtree { error, .. } => error.dot_dot_after_symlink(),
            Self::MissingParams { .. }
            | Self::UnsupportedResourceModuleId { .. }
            | Self::NotForSystem { .. }
            | Self::UserNotOnSystem { .. }
            | Self::OperationModuleAsTopLevel { .. }
            | Self::OnChangeOnNonResource { .. }
            | Self::OnChangeItemModuleNotAnOperation { .. }
            | Self::UnsupportedOperationModuleId { .. } => false,
        }
    }

    /// The span this error points at, where it has one: the innermost.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::Parse(error) => Some(innermost_span(error, ParseError::span)),
            Self::UnsupportedResourceModuleId { span, .. }
            | Self::NotForSystem { span, .. }
            | Self::UserNotOnSystem { span, .. }
            | Self::OperationModuleAsTopLevel { span, .. }
            | Self::OnChangeOnNonResource { span, .. }
            | Self::OnChangeItemModuleNotAnOperation { span, .. }
            | Self::UnsupportedOperationModuleId { span, .. }
            | Self::Module { span, .. }
            | Self::MissingParams { span } => Some(span.clone()),
            Self::PlanSubtree { error, .. } => error.span(),
        }
    }
}

/// Lower a single `PlanItem` to a subtree. Resource modules produce a leaf with
/// [`ResourceParams`]; every other module name is treated as a path relative to the
/// parent plan, resolved by its text into the name of a plan file of the project, and
/// recursed into as a branch.
///
/// `calls` holds the ids of the plan calls that reach the current plan
/// (empty at the top level). This item's path is `calls` and then its own
/// id, and a `requires` or `required_by` entry that is an `id` names the
/// sibling at `calls` and then that id. A `requires` entry that is a key
/// names the atom of that key, wherever in the tree it is declared. When
/// this item is itself a nested-plan invocation, its path is the `calls` of
/// the plan it invokes.
async fn plan_item_to_resource(
    plan_item: Spanned<crate::model::PlanItem>,
    current_plan_id: &PlanId,
    calls: &[ItemId],
    ctx: &ParamsContext,
    store: &mut Store,
    system: &System,
    forget: &mut Vec<ForgetKey>,
) -> Result<PlanTree<ResourceParams>, PlanItemToResourceError> {
    let (plan_item, _span) = plan_item.take();
    let crate::model::PlanItem {
        id: item_id,
        module,
        params: params_value,
        requires,
        required_by,
        on_change,
    } = plan_item;

    if let Some(op_id) = is_operation_module(&module) {
        return Err(PlanItemToResourceError::OperationModuleAsTopLevel {
            id: op_id.to_string(),
            span: module.span(),
        });
    }

    let handlers = if on_change.is_empty() {
        Vec::new()
    } else {
        if is_resource_module(&module).is_none() {
            return Err(PlanItemToResourceError::OnChangeOnNonResource {
                module: module.inner().to_string(),
                span: module.span(),
            });
        }
        parse_on_change(on_change, ctx)?
    };

    let item_at = |id: ItemId| PlanNodeId::PlanItem {
        path: PlanPath::new(calls, id),
        plan_id: current_plan_id.clone(),
    };
    let path = PlanPath::new(calls, item_id.into_inner());
    let id = Some(PlanNodeId::PlanItem {
        path: path.clone(),
        plan_id: current_plan_id.clone(),
    });
    let requires = requires
        .into_iter()
        .map(|entry| match entry.into_inner() {
            Requirement::Sibling(id) => item_at(id),
            Requirement::Key(key) => PlanNodeId::Key(key),
        })
        .collect();
    let required_by = required_by
        .into_iter()
        .map(|id| item_at(id.into_inner()))
        .collect();

    if let Some(resource_module_id) = is_resource_module(&module) {
        let params = resource_module(
            resource_module_id,
            params_value,
            module.span(),
            ctx,
            &system.os,
        )?;
        Ok(PlanTree::Leaf {
            meta: PlanMeta {
                id,
                requires,
                required_by,
                handlers,
                ..PlanMeta::default()
            },
            node: params,
        })
    } else {
        let plan_id = current_plan_id
            .join(ctx.root_path(), module.inner())
            .map_err(|error| PlanItemToResourceError::Module {
                module: module.inner().to_string(),
                error,
                span: module.span(),
            })?;
        // Descending into a nested invocation: its path is the calls of the
        // plan it invokes, so two invocations of one subplan give their
        // items different paths.
        let children = plan_recursive(
            plan_id.clone(),
            path.ids(),
            params_value,
            ctx,
            store,
            system,
            forget,
        )
        .await
        .map_err(|error| PlanItemToResourceError::PlanSubtree {
            plan_id,
            error: Box::new(error),
        })?;
        Ok(PlanTree::Branch {
            meta: PlanMeta {
                id,
                requires,
                required_by,
                ..PlanMeta::default()
            },
            children,
        })
    }
}

/// Lower a parsed `on_change` list to a flat vector of typed [`Operation`]s.
///
/// Each entry must use a `@operation/<id>` module string; any other prefix
/// (nested plan path, `@resource/...`) surfaces as
/// `OnChangeItemModuleNotAnOperation`. `ctx` holds the project's directory,
/// which each operation's parser is handed.
fn parse_on_change(
    items: Vec<Spanned<crate::model::InlineOperation>>,
    ctx: &ParamsContext,
) -> Result<Vec<lusid_operation::Operation>, PlanItemToResourceError> {
    let mut out = Vec::with_capacity(items.len());
    for spanned in items {
        let (item, _item_span) = spanned.take();
        let op_id = operation::is_operation_module(&item.module).ok_or_else(|| {
            PlanItemToResourceError::OnChangeItemModuleNotAnOperation {
                module: item.module.inner().to_string(),
                span: item.module.span(),
            }
        })?;
        let op = operation::operation_module(op_id, item.params, item.module.span(), ctx)?;
        out.push(op);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use rimu::SourceId;
    use rimu_interop::to_rimu;

    use lusid_causality::{CausalityMeta, CausalityTree};
    use lusid_resource::{AtomKey, Resource};
    use lusid_system::{Arch, Hostname, Linux, Os, User};

    use super::*;

    /// The root plan: an item a condition drops, a call of `outer.lusid`,
    /// and an item after both.
    const ROOT_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

params:
  extra:
    type: "boolean"

setup: (params, system) =>
  - if params.extra
    then
      module: "@resource/directory"
      id: "extra"
      params:
        state: "present"
        path: "/scratch/extra"
    else null

  - module: "./outer.lusid"
    id: "web"

  - module: "@resource/directory"
    id: "data"
    params:
      state: "present"
      path: "/scratch/data"
"#;

    const OUTER_PLAN: &str = r#"name: "outer"
version: "0.1.0"

setup: (params, system) =>
  - module: "./inner.lusid"
    id: "nginx"
"#;

    /// A file item that sets a mode, so it makes two atoms.
    const INNER_PLAN: &str = r#"name: "inner"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "conf"
    params:
      state: "present"
      path: "/scratch/nginx.conf"
      mode: 0o644
"#;

    const THREE_PLANS: [(&str, &str); 3] = [
        ("plan.lusid", ROOT_PLAN),
        ("outer.lusid", OUTER_PLAN),
        ("inner.lusid", INNER_PLAN),
    ];

    /// A fixed system, with a user.
    fn scratch_system() -> System {
        System {
            hostname: Hostname::from("scratch".to_string()),
            arch: Arch::X86_64,
            os: Os::Linux(Linux::Debian { version: 13 }),
            user: Some(User {
                name: "scratch".into(),
                home: "/home/scratch".into(),
                primary_group: Some("scratch".into()),
            }),
        }
    }

    /// Plan `plan.lusid` of `files` in a fresh directory, with `params`
    /// where the plan declares any, and [`scratch_system`] as its system.
    async fn planned(
        files: &[(&str, &str)],
        params: Option<serde_json::Value>,
    ) -> Result<PlanTree<ResourceParams>, PlanError> {
        planned_on(files, params, &scratch_system()).await
    }

    /// As [`planned`], with `system` as the plan's system.
    async fn planned_on(
        files: &[(&str, &str)],
        params: Option<serde_json::Value>,
        system: &System,
    ) -> Result<PlanTree<ResourceParams>, PlanError> {
        described_on(files, params, system)
            .await
            .map(|described| described.tree)
    }

    /// As [`planned_on`], with the keys the plan names to forget.
    async fn described_on(
        files: &[(&str, &str)],
        params: Option<serde_json::Value>,
        system: &System,
    ) -> Result<Described, PlanError> {
        let dir = tempfile::TempDir::new().expect("create the scratch plan directory");
        for (name, source) in files {
            std::fs::write(dir.path().join(name), source).expect("write a plan file");
        }
        plan(
            PlanId::Path("plan.lusid".into()),
            params.map(|params| {
                to_rimu(params, SourceId::empty()).expect("the test's params convert")
            }),
            &ParamsContext::new(dir.path()),
            &mut Store::new(&dir.path().join("cache")),
            system,
        )
        .await
    }

    /// A plan whose nested plan reads the user's home, on line 9 from
    /// column 13.
    const READS_THE_USER: [(&str, &str); 2] = [
        (
            "plan.lusid",
            r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "./home.lusid"
    id: "home"
"#,
        ),
        (
            "home.lusid",
            r#"name: "home"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "config"
    params:
      state: "present"
      path: system.user.home + "/.config"
"#,
        ),
    ];

    /// The keys to forget are those of the plan file and of each plan
    /// file it calls, each with the file that names it, in the order the
    /// files are read. One that is no key ends the read as a plan error
    /// at its place, in the file that holds it.
    #[tokio::test]
    async fn a_plan_names_the_keys_to_forget_of_its_file_and_of_each_file_it_calls() {
        const ROOT: &str = r#"name: "scratch"
version: "0.1.0"

forget:
  - "file:/etc/motd"

setup: (params, system) =>
  - module: "./web.lusid"
    id: "web"
"#;
        let web = |key: &str| {
            format!(
                "name: \"web\"\nforget: [\"user:deploy\", \"{key}\"]\nsetup: (params, system) => []\n"
            )
        };
        let called = web("apt:curl");
        let described = described_on(
            &[("plan.lusid", ROOT), ("web.lusid", &called)],
            None,
            &scratch_system(),
        )
        .await
        .expect("the plan reads");
        let named: Vec<(String, String)> = described
            .forget
            .iter()
            .map(|forget| (forget.key.to_string(), forget.plan_id.name()))
            .collect();
        let of = |key: &str, file: &str| (key.to_owned(), file.to_owned());
        assert_eq!(
            named,
            [
                of("file:/etc/motd", "plan.lusid"),
                of("user:deploy", "web.lusid"),
                of("apt:curl", "web.lusid"),
            ]
        );

        let called = web("curl");
        let error = planned(&[("plan.lusid", ROOT), ("web.lusid", &called)], None)
            .await
            .expect_err("`curl` is no key");
        let span = error.span().expect("the error is at the entry");
        assert_eq!(&called[span.range()], "\"curl\"");
        assert!(span.source().as_str().ends_with("web.lusid"), "{span:?}");
        assert!(
            error
                .to_string()
                .contains("Invalid \"forget\" list item: invalid key \"curl\""),
            "{error}"
        );
    }

    /// A plan file that a root plan calls is held to the plan file's keys
    /// as the root is: one lusid does not know ends the read as a plan
    /// error that names it, at its value, in the file that holds it.
    #[tokio::test]
    async fn a_plan_a_root_plan_calls_with_a_key_lusid_does_not_know_is_an_error_in_that_file() {
        const ROOT: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "./web.lusid"
    id: "web"
"#;
        const WEB: &str =
            "name: \"web\"\nforgot: [\"user:deploy\"]\nsetup: (params, system) => []\n";
        let error = planned(&[("plan.lusid", ROOT), ("web.lusid", WEB)], None)
            .await
            .expect_err("`forgot` is no key of a plan file");
        let span = error.span().expect("the error is at the value");
        assert_eq!(&WEB[span.range()], "[\"user:deploy\"]");
        assert!(span.source().as_str().ends_with("web.lusid"), "{span:?}");
        assert!(
            error.to_string().contains("Unknown property \"forgot\""),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_plan_reads_the_user_its_system_holds() {
        let tree = planned(&READS_THE_USER, None)
            .await
            .expect("the plan reads a user that is there");

        let atoms: Vec<String> = atoms_with_paths(&expand(tree))
            .into_iter()
            .map(|(atom, _path)| atom.to_string())
            .collect();
        assert_eq!(atoms, ["DirectoryPresent(/home/scratch/.config)"]);
    }

    // Rests on `/` as the separator of a path on the machine lusid runs on,
    // which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_read_of_the_user_from_a_system_with_none_says_so_at_the_read() {
        let system = System {
            user: None,
            ..scratch_system()
        };

        let error = planned_on(&READS_THE_USER, None, &system)
            .await
            .expect_err("the system holds no user to read");

        let message = error.to_string();
        assert!(
            message.contains("reads `system.user`, and no user is declared for the machine"),
            "{message}"
        );
        // The place is the read itself, in the nested plan: `system.user`
        // on its ninth line, from column 13 up to column 24.
        let span = error.span().expect("the read has a place");
        assert!(span.source().as_str().ends_with("/home.lusid"), "{span:?}");
        let source = READS_THE_USER[1].1;
        assert_eq!(&source[span.start()..span.end()], "system.user");
    }

    #[tokio::test]
    async fn a_missing_key_of_another_object_keeps_rimu_s_own_error() {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "config"
    params:
      state: "present"
      path: system.os.user + "/.config"
"#;
        let system = System {
            user: None,
            ..scratch_system()
        };

        let error = planned_on(&[("plan.lusid", plan)], None, &system)
            .await
            .expect_err("the os holds no user");

        let message = error.to_string();
        assert!(message.contains("key error, key: user"), "{message}");
        assert!(!message.contains("no user is declared"), "{message}");
    }

    /// A plan of one item of `module`, with no params.
    fn names(module: &str) -> String {
        format!(
            r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "{module}"
    id: "it"
"#
        )
    }

    /// Whether a plan that names `module` for `os` is refused as not for
    /// that system. The item holds no params, so a type that is for the
    /// system is refused for those instead.
    async fn not_for(module: &str, os: Os) -> bool {
        let system = System {
            os,
            ..scratch_system()
        };
        let error = planned_on(&[("plan.lusid", &names(module))], None, &system)
            .await
            .expect_err("an item with no params is a mistake");
        match error {
            PlanError::PlanItemToResource(PlanItemToResourceError::NotForSystem { .. }) => true,
            PlanError::PlanItemToResource(PlanItemToResourceError::MissingParams { .. }) => false,
            other => panic!("{module}: {other}"),
        }
    }

    #[tokio::test]
    async fn a_type_is_refused_for_a_system_it_is_not_for_before_its_params_are_read() {
        let debian = || Os::Linux(Linux::Debian { version: 13 });
        let arch = || Os::Linux(Linux::Arch);
        let macos = || Os::Macos { version: 15 };

        // A type for Linux is for each distribution, and not for a Mac.
        for module in ["apt", "pacman", "systemd", "group"] {
            let module = format!("@resource/{module}");
            assert!(!not_for(&module, debian()).await, "{module}");
            assert!(!not_for(&module, arch()).await, "{module}");
            assert!(not_for(&module, macos()).await, "{module}");
        }
        // The types that carry over to a Mac.
        for module in ["file", "directory", "git", "command", "secret", "user"] {
            let module = format!("@resource/{module}");
            assert!(!not_for(&module, macos()).await, "{module}");
            assert!(!not_for(&module, debian()).await, "{module}");
        }
        // A type for a Mac alone is for no Linux.
        for module in ["@resource/brew", "@resource/defaults", "@resource/launchd"] {
            assert!(!not_for(module, macos()).await, "{module}");
            assert!(not_for(module, debian()).await, "{module}");
            assert!(not_for(module, arch()).await, "{module}");
        }
    }

    /// No type says it is for Windows yet, so a plan for a Windows entry
    /// that holds an item of any type is refused at that item, by the
    /// type's name and `windows`, before its params are read. The types
    /// are the catalog's, so a new one is held here too until it says it
    /// is for Windows.
    #[tokio::test]
    async fn a_windows_entry_s_plan_with_an_item_of_each_resource_type_is_refused_as_not_for_windows_by_the_type_s_name()
     {
        let system = System {
            os: Os::Windows { version: 11 },
            ..scratch_system()
        };
        let catalog = lusid_resource::catalog();
        assert!(!catalog.is_empty());
        for entry in catalog {
            let id = entry.resource_type;
            let plan = names(&format!("@resource/{id}"));
            let error = planned_on(&[("plan.lusid", &plan)], None, &system)
                .await
                .expect_err("no type is for Windows");
            let PlanError::PlanItemToResource(error) = error else {
                panic!("{id}: {error}");
            };
            let systems = Systems(entry.systems);
            assert_eq!(
                error.to_string(),
                format!("`@resource/{id}` is not for windows: it is for {systems}"),
            );
            let PlanItemToResourceError::NotForSystem { os, span, .. } = error else {
                panic!("{id}: {error}");
            };
            assert_eq!(os, OsKind::Windows, "{id}");
            // Placed at the item's `module` value.
            assert_eq!(
                &plan[span.start()..span.end()],
                format!("\"@resource/{id}\""),
                "{id}"
            );
        }
    }

    /// A plan of one item of `module` whose params are `params`, each a
    /// line of the plan.
    fn one_item_plan(module: &str, params: &[&str]) -> String {
        let mut plan = format!(
            r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "{module}"
    id: "item"
    params:
"#
        );
        for param in params {
            plan.push_str("      ");
            plan.push_str(param);
            plan.push('\n');
        }
        plan
    }

    fn defaults_plan(params: &[&str]) -> String {
        one_item_plan("@resource/defaults", params)
    }

    fn a_mac() -> System {
        System {
            os: Os::Macos { version: 15 },
            ..scratch_system()
        }
    }

    /// A plan that names `@resource/defaults` for a Linux entry is refused
    /// by name, at the item's `module`, though its params are a defaults
    /// item's. For a Mac the same plan reads.
    #[tokio::test]
    async fn a_plan_that_names_defaults_for_a_linux_entry_is_refused_by_the_resource_and_both_systems()
     {
        let plan = defaults_plan(&[
            r#"domain: "com.apple.dock""#,
            r#"key: "autohide""#,
            r#"type: "bool""#,
            "value: true",
        ]);
        let files = [("plan.lusid", plan.as_str())];
        let error = planned_on(&files, None, &scratch_system())
            .await
            .expect_err("a defaults item is not for Linux");
        let PlanError::PlanItemToResource(error) = error else {
            panic!("{error}");
        };
        assert_eq!(
            error.to_string(),
            "`@resource/defaults` is not for linux: it is for macos"
        );
        let PlanItemToResourceError::NotForSystem { span, .. } = error else {
            panic!("{error}");
        };
        assert_eq!(&plan[span.start()..span.end()], "\"@resource/defaults\"");

        planned_on(&files, None, &a_mac())
            .await
            .expect("a defaults item is for a Mac");
    }

    /// A value type the `defaults` type does not hold is refused as the
    /// plan is read, at the item's `type`, and so is a value that is not
    /// of the type the item writes: no type is guessed from a value.
    #[tokio::test]
    async fn a_defaults_item_of_a_value_type_the_type_does_not_hold_is_refused_as_the_plan_is_read()
    {
        for (type_line, value_line, at, says) in [
            (
                r#"type: "array""#,
                r#"value: "x""#,
                "\"array\"",
                r#"Discriminator field "type" had unexpected value "array"; expected one of: ["bool", "int", "float", "string"]"#,
            ),
            (
                r#"type: "date""#,
                r#"value: "2026-01-01""#,
                "\"date\"",
                r#"Discriminator field "type" had unexpected value "date"; expected one of: ["bool", "int", "float", "string"]"#,
            ),
            (
                r#"type: "bool""#,
                r#"value: "true""#,
                "\"true\"",
                "Failed to parse field \"value\"",
            ),
            (
                r#"type: "int""#,
                "value: 0.5",
                "0.5",
                "Failed to parse field \"value\"",
            ),
        ] {
            let plan = defaults_plan(&[
                r#"domain: "com.apple.dock""#,
                r#"key: "autohide""#,
                type_line,
                value_line,
            ]);
            let error = planned_on(&[("plan.lusid", plan.as_str())], None, &a_mac())
                .await
                .expect_err(type_line);
            let PlanError::PlanItemToResource(PlanItemToResourceError::Parse(error)) = error else {
                panic!("{type_line}: {error}");
            };
            let (error, span) = error.take();
            assert!(error.to_string().contains(says), "{type_line}: {error}");
            assert_eq!(&plan[span.start()..span.end()], at, "{type_line}");
        }
    }

    /// A plan that names `@resource/launchd` for a Linux entry is refused
    /// by name, at the item's `module`, though its params are a launchd
    /// item's. For a Mac the same plan reads, a user's job and the
    /// machine's, and so does an item that wants its job not loaded.
    #[tokio::test]
    async fn a_plan_that_names_launchd_for_a_linux_entry_is_refused_by_the_resource_and_both_systems()
     {
        let plan = one_item_plan(
            "@resource/launchd",
            &[
                r#"name: "com.example.sync""#,
                r#"plist: "/Users/me/Library/LaunchAgents/com.example.sync.plist""#,
                "user: true",
            ],
        );
        let files = [("plan.lusid", plan.as_str())];
        let error = planned_on(&files, None, &scratch_system())
            .await
            .expect_err("a launchd item is not for Linux");
        let PlanError::PlanItemToResource(error) = error else {
            panic!("{error}");
        };
        assert_eq!(
            error.to_string(),
            "`@resource/launchd` is not for linux: it is for macos"
        );
        let PlanItemToResourceError::NotForSystem { span, .. } = error else {
            panic!("{error}");
        };
        assert_eq!(&plan[span.start()..span.end()], "\"@resource/launchd\"");

        planned_on(&files, None, &a_mac())
            .await
            .expect("a launchd item is for a Mac");
        for params in [
            &[
                r#"name: "com.example.backup""#,
                r#"plist: "/Library/LaunchDaemons/com.example.backup.plist""#,
            ][..],
            &[r#"name: "com.example.sync""#, "user: true", "loaded: false"][..],
        ] {
            let plan = one_item_plan("@resource/launchd", params);
            planned_on(&[("plan.lusid", plan.as_str())], None, &a_mac())
                .await
                .unwrap_or_else(|error| panic!("{params:?}: {error}"));
        }
    }

    /// A `user` item reads for a Linux entry and for a Mac. For a Mac a
    /// param macOS has no meaning for is refused by name as the plan is
    /// read, at the param where the item writes it and at the item's
    /// `module` where it leaves it out. The same items read for Linux.
    #[tokio::test]
    async fn a_user_item_for_a_macos_entry_is_refused_a_param_macos_has_no_meaning_for_as_the_plan_is_read()
     {
        let on = async |params: &[&str], system: System| {
            let plan = one_item_plan("@resource/user", params);
            let read = planned_on(&[("plan.lusid", plan.as_str())], None, &system).await;
            (plan, read)
        };
        for params in [
            &[
                r#"state: "present""#,
                r#"name: "ada""#,
                "uid: 502",
                r#"append_groups: ["admin"]"#,
            ][..],
            &[r#"name: "ada""#, r#"state: "absent""#, "remove_home: true"][..],
        ] {
            let (_, read) = on(params, a_mac()).await;
            read.unwrap_or_else(|error| panic!("{params:?}: {error}"));
        }

        for (params, at, says) in [
            (
                &[
                    r#"state: "present""#,
                    r#"name: "svc""#,
                    "uid: 300",
                    "system: true",
                ][..],
                "true",
                "`@resource/user` takes no `system` for macos: a Mac has no system accounts a tool picks an id for. Give the account its `uid`, and `create_home: false` where it is to have no home",
            ),
            (
                &[r#"state: "present""#, r#"name: "ada""#][..],
                "\"@resource/user\"",
                "`@resource/user` needs a `uid` for macos where `state` is \"present\": nothing on a Mac picks one",
            ),
            (
                &[r#"name: "../Groups/admin""#, r#"state: "absent""#][..],
                "\"../Groups/admin\"",
                "`@resource/user` takes for macos only a `name` of a letter or `_`, then letters, digits, `_`, `-` and `.`: the name is a part of the account's record",
            ),
        ] {
            let (plan, read) = on(params, a_mac()).await;
            let error = read.expect_err(says);
            let PlanError::PlanItemToResource(error) = error else {
                panic!("{params:?}: {error}");
            };
            assert_eq!(error.to_string(), says);
            let span = error.span().expect("the refusal has a place");
            assert_eq!(&plan[span.start()..span.end()], at, "{params:?}");

            let (_, read) = on(params, scratch_system()).await;
            read.unwrap_or_else(|error| panic!("for Linux, {params:?}: {error}"));
        }
    }

    /// A `launchd` item that wants its job loaded and names no property
    /// list is refused as the plan is read, and so is one that names a
    /// list for a job it wants not loaded, each at its `loaded`.
    #[tokio::test]
    async fn a_launchd_item_whose_plist_and_loaded_disagree_is_refused_as_the_plan_is_read() {
        for (params, at) in [
            (&[r#"name: "com.example.sync""#, "loaded: true"][..], "true"),
            (
                &[
                    r#"name: "com.example.sync""#,
                    r#"plist: "/Library/LaunchDaemons/com.example.sync.plist""#,
                    "loaded: false",
                ][..],
                "false",
            ),
        ] {
            let plan = one_item_plan("@resource/launchd", params);
            let error = planned_on(&[("plan.lusid", plan.as_str())], None, &a_mac())
                .await
                .expect_err(at);
            let PlanError::PlanItemToResource(PlanItemToResourceError::Parse(error)) = error else {
                panic!("{params:?}: {error}");
            };
            let (error, span) = error.take();
            let said = error.to_string();
            assert!(said.contains("Failed to parse field \"loaded\""), "{said}");
            assert_eq!(&plan[span.start()..span.end()], at, "{params:?}");
        }
    }

    /// A plan that names `@resource/brew` for a Linux entry is refused by
    /// name, at the item's `module`, though its params are a brew item's.
    #[tokio::test]
    async fn a_plan_that_names_brew_for_a_linux_entry_is_refused_by_the_resource_and_both_systems()
    {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/brew"
    id: "tools"
    params:
      packages: ["wget", "jq"]
"#;
        let system = System {
            os: Os::Linux(Linux::Debian { version: 13 }),
            ..scratch_system()
        };
        let error = planned_on(&[("plan.lusid", plan)], None, &system)
            .await
            .expect_err("a brew item is not for Linux");
        let PlanError::PlanItemToResource(error) = error else {
            panic!("{error}");
        };
        assert_eq!(
            error.to_string(),
            "`@resource/brew` is not for linux: it is for macos"
        );
        let PlanItemToResourceError::NotForSystem { span, .. } = error else {
            panic!("{error}");
        };
        // The item's `module` value, on the plan's fifth line.
        assert_eq!(&plan[span.start()..span.end()], "\"@resource/brew\"");
    }

    #[test]
    fn the_refusal_names_the_resource_the_declared_system_and_each_system_the_type_is_for() {
        let refusal = |systems| PlanItemToResourceError::NotForSystem {
            id: "it",
            os: OsKind::Macos,
            systems: Systems(systems),
            span: Span::new(SourceId::empty(), 0, 0),
        };

        assert_eq!(
            refusal(&[OsKind::Linux]).to_string(),
            "`@resource/it` is not for macos: it is for linux"
        );
        assert_eq!(
            refusal(&[OsKind::Linux, OsKind::Macos]).to_string(),
            "`@resource/it` is not for macos: it is for linux, macos"
        );
    }

    /// The atoms of a planned tree, each item expanded under its own branch
    /// as the worker expands it.
    fn expand(tree: PlanTree<ResourceParams>) -> PlanTree<Resource> {
        match tree {
            PlanTree::Branch { meta, children } => {
                PlanTree::branch(meta, children.into_iter().map(expand))
            }
            PlanTree::Leaf { meta, node } => {
                let path = meta.item_path().expect("a leaf is a plan item").clone();
                let scope = SubItemScope::Atoms(path);
                let atoms = map_plan_subitems(scope, node, |params| {
                    let root = std::path::Path::new("/scratch");
                    params.resources(root, &root.join("secrets"))
                });
                PlanTree::branch(meta, atoms)
            }
        }
    }

    /// The atoms of [`THREE_PLANS`], with `extra` as given.
    async fn atoms(extra: bool) -> PlanTree<Resource> {
        let params = planned(&THREE_PLANS, Some(serde_json::json!({ "extra": extra })))
            .await
            .expect("the three plans have no mistake");
        expand(params)
    }

    /// Each atom of `tree` with the path of its item, in the tree's order.
    fn atoms_with_paths(tree: &PlanTree<Resource>) -> Vec<(Resource, PlanPath)> {
        item_leaves(tree)
            .into_iter()
            .map(|leaf| (leaf.node.clone(), leaf.path.clone()))
            .collect()
    }

    /// Each atom of `tree` by its `Display`, with the path of its item.
    fn atoms_by_name(tree: &PlanTree<Resource>) -> BTreeMap<String, PlanPath> {
        atoms_with_paths(tree)
            .into_iter()
            .map(|(atom, path)| (atom.to_string(), path))
            .collect()
    }

    fn written_paths(atoms: &BTreeMap<String, PlanPath>) -> BTreeMap<&str, String> {
        atoms
            .iter()
            .map(|(name, path)| (name.as_str(), path.to_string()))
            .collect()
    }

    #[tokio::test]
    async fn an_atom_two_plan_calls_deep_has_the_calls_ids_then_its_item_s_id_as_its_path() {
        let atoms = atoms_by_name(&atoms(false).await);

        assert_eq!(
            written_paths(&atoms),
            BTreeMap::from([
                (
                    "FilePresent(/scratch/nginx.conf)",
                    "web/nginx/conf".to_string()
                ),
                (
                    "FileMode(/scratch/nginx.conf, mode = 644)",
                    "web/nginx/conf".to_string()
                ),
                ("DirectoryPresent(/scratch/data)", "data".to_string()),
            ])
        );
        let ids =
            |name: &str| -> Vec<&str> { atoms[name].ids().iter().map(ItemId::as_str).collect() };
        assert_eq!(
            ids("FileMode(/scratch/nginx.conf, mode = 644)"),
            ["web", "nginx", "conf"]
        );
    }

    #[tokio::test]
    async fn dropping_an_item_by_a_condition_leaves_the_path_of_every_other_atom_as_it_was() {
        let with = atoms_by_name(&atoms(true).await);
        let without = atoms_by_name(&atoms(false).await);

        let mut kept = with.clone();
        let dropped = kept
            .remove("DirectoryPresent(/scratch/extra)")
            .expect("the condition's item is planned when it holds");
        assert_eq!(dropped.to_string(), "extra");
        assert_eq!(kept, without);
    }

    #[tokio::test]
    async fn an_atom_s_operations_take_the_same_scope_on_two_calls_and_another_than_its_sibling_s()
    {
        /// The scope of the operations of each atom, by the atom's `Display`.
        async fn scopes() -> BTreeMap<String, SubItemScope> {
            atoms_with_paths(&atoms(false).await)
                .into_iter()
                .map(|(atom, path)| (atom.to_string(), SubItemScope::Operations(atom.key(&path))))
                .collect()
        }
        let first = scopes().await;
        let second = scopes().await;
        let scope = |scopes: &BTreeMap<String, SubItemScope>, name: &str| scopes[name].clone();
        let content = "FilePresent(/scratch/nginx.conf)";
        let mode = "FileMode(/scratch/nginx.conf, mode = 644)";

        assert_eq!(scope(&first, content), scope(&second, content));
        assert_eq!(scope(&first, mode), scope(&second, mode));
        // Two atoms of one item, and a scope each.
        assert_ne!(scope(&first, content), scope(&first, mode));

        // One inner id under each scope is two ids, so the operations of
        // two atoms of one item never collide.
        let write = |scope: SubItemScope| -> Option<PlanNodeId> {
            let trees = map_plan_subitems(scope, (), |()| {
                vec![CausalityTree::leaf(
                    CausalityMeta::id("write".to_string()),
                    (),
                )]
            });
            match trees.into_iter().next() {
                Some(PlanTree::Leaf { meta, .. }) => meta.id,
                _ => None,
            }
        };
        let content_write = write(scope(&first, content));
        assert!(content_write.is_some());
        assert_eq!(content_write, write(scope(&second, content)));
        assert_ne!(content_write, write(scope(&first, mode)));
    }

    /// A root plan that calls `every.lusid` once, as `web`.
    const CALLING_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "./every.lusid"
    id: "web"
"#;

    /// An item of every resource type, each with every aspect its type
    /// makes an atom for. Two items are `@resource/command`.
    const EVERY_TYPE_PLAN: &str = r#"name: "every"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/apt"
    id: "apt"
    params:
      package: "curl"

  - module: "@resource/apt-repo"
    id: "apt-repo"
    params:
      name: "docker"
      uris: ["https://download.docker.com/linux/debian"]
      suites: ["trixie"]
      components: ["stable"]
      key_url: "https://download.docker.com/linux/debian/gpg"

  - module: "@resource/aur"
    id: "aur"
    params:
      package: "paru"

  - module: "@resource/command"
    id: "migrate"
    params:
      status: "install"
      install: "true"
      is_installed: "true"

  - module: "@resource/command"
    id: "reload"
    params:
      status: "install"
      install: "true"
      is_installed: "true"

  - module: "@resource/directory"
    id: "directory"
    params:
      state: "present"
      path: "/srv/www"
      keep_only: ["index.html"]
      mode: 0o755
      user: "www"
      group: "www"

  - module: "@resource/file"
    id: "file"
    params:
      state: "present"
      path: "/etc/motd"
      mode: 0o644
      user: "root"
      group: "root"

  - module: "@resource/flatpak"
    id: "flatpak"
    params:
      state: "present"
      name: "org.signal.Signal"
      user: true

  - module: "@resource/flatpak-remote"
    id: "flatpak-remote"
    params:
      state: "present"
      name: "flathub"
      url: "https://flathub.org/repo/flathub.flatpakrepo"

  - module: "@resource/git"
    id: "git"
    params:
      repo: "https://example.com/dotfiles.git"
      path: "/home/me/dotfiles"

  - module: "@resource/group"
    id: "group"
    params:
      state: "present"
      name: "deploy"

  - module: "@resource/pacman"
    id: "pacman"
    params:
      package: "git"

  - module: "@resource/podman"
    id: "podman"
    params:
      state: "absent"
      name: "redis"

  - module: "@resource/secret"
    id: "secret"
    params:
      name: "api_token"
      path: "/etc/myapp/token"

  - module: "@resource/systemd"
    id: "systemd"
    params:
      name: "nginx.service"

  - module: "@resource/user"
    id: "user"
    params:
      state: "present"
      name: "deploy"
"#;

    /// The key of every atom of [`EVERY_TYPE_PLAN`], with its item's path.
    async fn keys_of_every_type() -> Vec<(AtomKey, PlanPath)> {
        let files = [
            ("plan.lusid", CALLING_PLAN),
            ("every.lusid", EVERY_TYPE_PLAN),
        ];
        let params = planned(&files, None)
            .await
            .expect("the plan of every type has no mistake");
        atoms_with_paths(&expand(params))
            .into_iter()
            .map(|(resource, path)| (resource.key(&path), path))
            .collect()
    }

    #[tokio::test]
    async fn a_command_atom_s_key_is_its_path() {
        let keys = keys_of_every_type().await;
        let commands: Vec<_> = keys
            .iter()
            .filter(|(key, _)| key.resource_type() == "command")
            .collect();

        let written: Vec<String> = commands.iter().map(|(key, _)| key.to_string()).collect();
        assert_eq!(written, ["command:web/migrate", "command:web/reload"]);
        for (key, path) in commands {
            assert_eq!(key.name(), path.to_string());
            assert_eq!(key.name().parse(), Ok(path.clone()));
        }
    }

    /// A selection takes a key or a path, and `requires` a key or a
    /// sibling's `id`, with no mark to say which. So the three written
    /// forms never overlap.
    #[tokio::test]
    async fn no_written_key_of_any_resource_type_reads_as_a_path_or_as_an_id() {
        let keys = keys_of_every_type().await;

        let written: BTreeSet<String> = keys.iter().map(|(key, _)| key.to_string()).collect();
        let expected = [
            "apt:curl",
            "apt-repo:docker",
            "aur:paru",
            "command:web/migrate",
            "command:web/reload",
            "directory:/srv/www",
            "directory.keep-only:/srv/www",
            "directory.mode:/srv/www",
            "directory.user:/srv/www",
            "directory.group:/srv/www",
            "file:/etc/motd",
            "file.mode:/etc/motd",
            "file.user:/etc/motd",
            "file.group:/etc/motd",
            "flatpak@user:org.signal.Signal",
            "flatpak-remote:flathub",
            "git:/home/me/dotfiles",
            "group:deploy",
            "pacman:git",
            "podman@user:redis",
            "file:/etc/myapp/token",
            "file.mode:/etc/myapp/token",
            "systemd:nginx.service",
            "user:deploy",
        ];
        assert_eq!(written, expected.map(String::from).into());

        for (key, path) in &keys {
            let written = key.to_string();
            assert!(written.parse::<PlanPath>().is_err(), "{written}");
            assert!(ItemId::new(written.as_str()).is_err(), "{written}");
            assert_eq!(written.parse().as_ref(), Ok(key));

            let path = path.to_string();
            assert!(path.parse::<AtomKey>().is_err(), "{path}");
            assert!(path.split('/').all(|id| id.parse::<AtomKey>().is_err()));
        }
    }

    #[tokio::test]
    async fn a_location_spelled_another_way_is_a_plan_error_at_its_place() {
        let source = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "conf"
    params:
      state: "present"
      path: "/etc/a/../b"
"#;
        let error = planned(&[("plan.lusid", source)], None)
            .await
            .expect_err("a second spelling of `/etc/b` is refused");

        let span = error.span().expect("the error is placed in the plan file");
        assert_eq!(&source[span.range()], "\"/etc/a/../b\"");
        assert!(error.to_string().contains("spelled one way"), "{error}");
    }

    /// A unit is named whole, in an item and in an operation, so one unit
    /// has one name in every plan.
    #[tokio::test]
    async fn a_unit_name_with_no_unit_type_or_a_stray_character_is_a_plan_error_at_the_name_s_place()
     {
        let item = |name: &str| {
            format!(
                r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/systemd"
    id: "web"
    params:
      name: "{name}"
"#
            )
        };
        let operation = |name: &str| {
            format!(
                r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "conf"
    params:
      state: "present"
      path: "/etc/nginx/nginx.conf"
    on_change:
      - module: "@operation/systemd"
        params: {{ action: "reload", name: "{name}" }}
"#
            )
        };
        for name in ["nginx", "nginx.conf"] {
            for source in [item(name), operation(name)] {
                let error = planned(&[("plan.lusid", &source)], None)
                    .await
                    .expect_err("a unit's short name is refused");

                let span = error.span().expect("the error is placed in the plan file");
                assert_eq!(&source[span.range()], format!("\"{name}\""));
                assert!(
                    error
                        .to_string()
                        .contains(&format!(r#"as "{name}.service""#)),
                    "{error}"
                );
            }
        }
        for source in [item("nginx.service"), operation("nginx.service")] {
            planned(&[("plan.lusid", &source)], None)
                .await
                .expect("a unit's whole name passes");
        }

        // `systemctl` reads each of these as a pattern or as another name,
        // so each is refused where it is written.
        for (name, told) in [
            ("ss*.service", "'*'"),
            ("ss?.service", "'?'"),
            ("ss[h].service", "'['"),
            ("a b.service", "' '"),
            ("/home.mount", "'/'"),
            ("/home", "'/'"),
            (".service", "names no unit"),
        ] {
            for source in [item(name), operation(name)] {
                let error = planned(&[("plan.lusid", &source)], None)
                    .await
                    .expect_err("no unit's name holds it");

                let span = error.span().expect("the error is placed in the plan file");
                assert_eq!(&source[span.range()], format!("\"{name}\""));
                assert!(error.to_string().contains(told), "{error}");
            }
        }
    }

    /// A plan's own `target-path` param is spelled one way, typed or a
    /// string, and another spelling is refused where its caller wrote it.
    /// The called plan reads it into no resource's path, as it would into a
    /// container's volume, so the param's own type is what refuses it.
    // Rests on `/` as the separator of a path on the machine lusid runs on,
    // which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_target_path_param_spelled_another_way_is_a_plan_error_where_its_caller_wrote_it() {
        const CALLED: &str = r#"name: "site"
version: "0.1.0"

params:
  root:
    type: "target-path"

setup: (params, system) => []
"#;
        for written in [r#""/srv/www/""#, r#"target_path("/srv/./www")"#] {
            let source = format!(
                r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "./site.lusid"
    id: "site"
    params:
      root: {written}
"#
            );
            let error = planned(&[("plan.lusid", &source), ("site.lusid", CALLED)], None)
                .await
                .expect_err("another spelling of `/srv/www` is refused");

            let span = error.span().expect("the error is placed in the plan file");
            assert_eq!(&source[span.range()], written);
            assert!(span.source().as_str().ends_with("/plan.lusid"), "{span:?}");

            let message = error.to_string();
            assert!(message.contains(r#"Invalid parameter "root""#), "{message}");
            assert!(message.contains("must be spelled one way"), "{message}");
        }
    }

    #[tokio::test]
    async fn a_param_of_the_wrong_type_is_a_plan_error_that_names_the_param_the_type_and_the_value()
    {
        const COUNTED: &str = r#"name: "counted"
version: "0.1.0"

params:
  count:
    type: "number"

setup: (params, system) => []
"#;
        let source = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "./counted.lusid"
    id: "counted"
    params:
      count: "three"
"#;
        let error = planned(&[("plan.lusid", source), ("counted.lusid", COUNTED)], None)
            .await
            .expect_err("a string is no number");

        let message = error.to_string();
        assert!(
            message.contains(r#"Invalid parameter "count": Expected number, got value "three""#),
            "{message}"
        );
    }

    #[tokio::test]
    async fn an_id_the_rule_refuses_is_a_plan_error_at_the_id_s_place() {
        for (id, says) in [
            ("web/data", "not '/'"),
            ("Web-data", "not 'W'"),
            ("web_data", "not '_'"),
        ] {
            let source = format!(
                r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "{id}"
    params:
      state: "present"
      path: "/scratch/data"
"#
            );
            let error = planned(&[("plan.lusid", &source)], None)
                .await
                .expect_err("the rule refuses the id");

            let span = error.span().expect("the error is placed in the plan file");
            assert_eq!(&source[span.range()], format!("\"{id}\""));
            assert!(error.to_string().contains(says), "{error}");
        }
    }
}
