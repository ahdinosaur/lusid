//! Planning: turn a `.lusid` plan (written in Rimu) into a tree of typed resource params.
//!
//! The entry point is [`plan`]. Given a root [`PlanId`] (local path, eventually also git),
//! optional Rimu params, and a reference to the current [`System`], it:
//!
//! 1. Reads the plan source from the [`Store`].
//! 2. Parses + evaluates Rimu into a [`Plan`] (via [`load::load`]).
//! 3. Validates user params against the plan's `params` schema.
//! 4. Invokes the plan's `setup(params, system)` function to get a list of `PlanItem`s.
//! 5. For each item, either:
//!    - If `module` starts with `@resource/<id>` → convert to [`ResourceParams`] (a leaf).
//!    - Otherwise → resolve the module as a sibling `.lusid` file, recurse, and attach
//!      as a subtree (a branch).
//!
//! The result is a [`PlanTree<ResourceParams>`] whose branch/leaf metadata carries the
//! [`PlanNodeId`] identifiers used by causality scheduling downstream.

use displaydoc::Display;
use lusid_params::{
    ParamsContext, ParamsValidationError, ParseError, in_a_file, innermost_span, validate,
};
use lusid_resource::ResourceParams;
use lusid_store::{Store, StoreError, StoreItemId};
use lusid_system::System;
use rimu::{Span, Spanned, Value};
use std::{path::PathBuf, string::FromUtf8Error};
use thiserror::Error;

mod eval;
mod id;
mod load;
mod model;
mod operation;
mod path;
mod resource;
mod tree;

pub use crate::id::{ItemAtom, PlanId, PlanNodeId, SubItemScope};
pub use crate::path::{ItemId, ItemIdError, PlanPath, PlanPathError};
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
    /// Failed to read plan source from store for id {id:?}: {source}
    StoreRead {
        id: StoreItemId,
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

/// Plan a `.lusid` file recursively, producing a tree of typed resource params.
///
/// Wraps the recursive subplan in a root [`PlanTree::Branch`] with default metadata so
/// callers always get a tree (never a bare list).
///
/// `ctx` carries the fallback root path used to resolve relative `host-path`
/// strings - typically the project root. The same `ctx` is shared across the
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
) -> Result<PlanTree<ResourceParams>, PlanError> {
    tracing::debug!("Plan {plan_id:?} with params {params_value:?}");
    let children = plan_recursive(plan_id, &[], params_value, ctx, store, system).await?;
    let tree = PlanTree::Branch {
        children,
        meta: PlanMeta::default(),
    };
    tracing::trace!("Planned resource tree: {:?}", tree);
    Ok(tree)
}

/// Recurse into a plan, producing its item subtrees. `calls` holds the ids
/// of the plan calls that reach this plan from the root, outermost first -
/// empty at the top-level call, one element deeper per nesting. Each item's
/// path is `calls` and then its own id, so two invocations of the same
/// subplan don't collide on their inner item ids.
async fn plan_recursive(
    plan_id: PlanId,
    calls: &[ItemId],
    params_value: Option<Spanned<Value>>,
    ctx: &ParamsContext,
    store: &mut Store,
    system: &System,
) -> Result<Vec<PlanTree<ResourceParams>>, PlanError> {
    let store_item_id: StoreItemId = plan_id.clone().into();
    let bytes = store
        .read(&store_item_id)
        .await
        .map_err(|source| PlanError::StoreRead {
            id: store_item_id.clone(),
            source,
        })?;
    let code = String::from_utf8(bytes)?;
    let plan = load(&code, &plan_id)?;

    let Plan {
        name: _,
        version: _,
        params: param_types,
        setup,
    } = plan.into_inner();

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
            plan_item, &plan_id, calls, ctx, store, system,
        ))
        .await?;
        resources.push(node);
    }

    Ok(resources)
}

#[derive(Debug, Error, Display)]
pub enum PlanItemToResourceError {
    /// Missing required parameters in plan item
    MissingParams,

    /// Failed to parse parameters for resource: {0}
    Parse(Spanned<ParseError>),

    /// unknown @resource/ module: \"{id}\"
    UnsupportedResourceModuleId { id: String, span: Span },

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

    /// Failed to compute subtree for nested plan: {error}
    PlanSubtree {
        /// The nested plan.
        plan_id: PlanId,
        #[source]
        error: Box<PlanError>,
    },
}

impl PlanItemToResourceError {
    /// The span this error points at, where it has one: the innermost.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::Parse(error) => Some(innermost_span(error, ParseError::span)),
            Self::UnsupportedResourceModuleId { span, .. }
            | Self::OperationModuleAsTopLevel { span, .. }
            | Self::OnChangeOnNonResource { span, .. }
            | Self::OnChangeItemModuleNotAnOperation { span, .. }
            | Self::UnsupportedOperationModuleId { span, .. } => Some(span.clone()),
            Self::PlanSubtree { error, .. } => error.span(),
            Self::MissingParams => None,
        }
    }
}

/// Lower a single `PlanItem` to a subtree. Resource modules produce a leaf with
/// [`ResourceParams`]; every other module name is treated as a path relative to the
/// parent plan and recursed into as a branch.
///
/// `calls` holds the ids of the plan calls that reach the current plan
/// (empty at the top level). This item's path is `calls` and then its own
/// id, and a `requires` or `required_by` entry names the sibling at `calls`
/// and then that id. When this item is itself a nested-plan invocation, its
/// path is the `calls` of the plan it invokes.
async fn plan_item_to_resource(
    plan_item: Spanned<crate::model::PlanItem>,
    current_plan_id: &PlanId,
    calls: &[ItemId],
    ctx: &ParamsContext,
    store: &mut Store,
    system: &System,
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
        parse_on_change(on_change)?
    };

    let item_at = |id: Spanned<ItemId>| PlanNodeId::PlanItem {
        path: PlanPath::new(calls, id.into_inner()),
        plan_id: current_plan_id.clone(),
    };
    let path = PlanPath::new(calls, item_id.into_inner());
    let id = Some(PlanNodeId::PlanItem {
        path: path.clone(),
        plan_id: current_plan_id.clone(),
    });
    let requires = requires.into_iter().map(item_at).collect();
    let required_by = required_by.into_iter().map(item_at).collect();

    if let Some(resource_module_id) = is_resource_module(&module) {
        let params = resource_module(resource_module_id, params_value, module.span())?;
        Ok(PlanTree::Leaf {
            meta: PlanMeta {
                id,
                requires,
                required_by,
                handlers,
            },
            node: params,
        })
    } else {
        let plan_id = current_plan_id.join(PathBuf::from(module.inner()));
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
                handlers: Vec::new(),
            },
            children,
        })
    }
}

/// Lower a parsed `on_change` list to a flat vector of typed [`Operation`]s.
///
/// Each entry must use a `@operation/<id>` module string; any other prefix
/// (nested plan path, `@resource/...`) surfaces as
/// `OnChangeItemModuleNotAnOperation`.
fn parse_on_change(
    items: Vec<Spanned<crate::model::InlineOperation>>,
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
        let op = operation::operation_module(op_id, item.params, item.module.span())?;
        out.push(op);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use rimu::SourceId;
    use rimu_interop::to_rimu;

    use lusid_causality::{CausalityMeta, CausalityTree};
    use lusid_resource::Resource;
    use lusid_system::{Arch, Hostname, Linux, Os, User};
    use lusid_tree::FlatTree;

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

    /// Plan `plan.lusid` of `files` in a fresh directory, with `params`
    /// where the plan declares any. The system is a fixed one, which no
    /// plan here reads.
    async fn planned(
        files: &[(&str, &str)],
        params: Option<serde_json::Value>,
    ) -> Result<PlanTree<ResourceParams>, PlanError> {
        let dir = tempfile::TempDir::new().expect("create the scratch plan directory");
        for (name, source) in files {
            std::fs::write(dir.path().join(name), source).expect("write a plan file");
        }
        let system = System {
            hostname: Hostname::from("scratch".to_string()),
            arch: Arch::X86_64,
            os: Os::Linux(Linux::Debian { version: 13 }),
            user: User {
                name: "scratch".into(),
                home: "/home/scratch".into(),
                primary_group: "scratch".into(),
            },
        };
        plan(
            PlanId::Path(dir.path().join("plan.lusid")),
            params.map(|params| {
                to_rimu(params, SourceId::empty()).expect("the test's params convert")
            }),
            &ParamsContext::new(dir.path()),
            &mut Store::new(&dir.path().join("cache")),
            &system,
        )
        .await
    }

    /// The atoms of [`THREE_PLANS`], each item expanded under its own
    /// branch as the worker expands it, with `extra` as given.
    async fn atoms(extra: bool) -> PlanTree<Resource> {
        let params = planned(&THREE_PLANS, Some(serde_json::json!({ "extra": extra })))
            .await
            .expect("the three plans have no mistake");
        fn expand(tree: PlanTree<ResourceParams>) -> PlanTree<Resource> {
            match tree {
                PlanTree::Branch { meta, children } => {
                    PlanTree::branch(meta, children.into_iter().map(expand))
                }
                PlanTree::Leaf { meta, node } => {
                    let path = meta.item_path().expect("a leaf is a plan item").clone();
                    let scope = SubItemScope::Atoms(path);
                    let atoms = map_plan_subitems(scope, node, |params| {
                        params.resources(std::path::Path::new("/scratch/secrets"))
                    });
                    PlanTree::branch(meta, atoms)
                }
            }
        }
        expand(params)
    }

    /// Each atom of `tree` by its `Display`, with the item atom it is.
    fn atoms_by_name(tree: &PlanTree<Resource>) -> BTreeMap<String, ItemAtom> {
        let item_atoms = item_atoms(tree);
        let flat = FlatTree::from(tree.clone());
        flat.nodes_indexed()
            .filter_map(|(index, node)| match node {
                lusid_tree::FlatTreeNode::Leaf { node, .. } => {
                    Some((node.to_string(), item_atoms[&index].clone()))
                }
                lusid_tree::FlatTreeNode::Branch { .. } => None,
            })
            .collect()
    }

    fn written_paths(atoms: &BTreeMap<String, ItemAtom>) -> BTreeMap<&str, String> {
        atoms
            .iter()
            .map(|(name, atom)| (name.as_str(), atom.path.to_string()))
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
        let ids = |name: &str| -> Vec<&str> {
            atoms[name].path.ids().iter().map(ItemId::as_str).collect()
        };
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
        assert_eq!(dropped.path.to_string(), "extra");
        assert_eq!(kept, without);
    }

    #[tokio::test]
    async fn an_atom_s_operations_take_the_same_scope_on_two_calls_and_another_than_its_sibling_s()
    {
        let first = atoms_by_name(&atoms(false).await);
        let second = atoms_by_name(&atoms(false).await);
        let scope = |atoms: &BTreeMap<String, ItemAtom>, name: &str| {
            SubItemScope::Operations(atoms[name].clone())
        };
        let content = "FilePresent(/scratch/nginx.conf)";
        let mode = "FileMode(/scratch/nginx.conf, mode = 644)";

        assert_eq!(scope(&first, content), scope(&second, content));
        assert_eq!(scope(&first, mode), scope(&second, mode));
        assert_ne!(scope(&first, content), scope(&first, mode));
        assert_eq!(first[content].path, first[mode].path);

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

    #[tokio::test]
    async fn an_id_the_rule_refuses_is_a_plan_error_at_the_id_s_place() {
        let source = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "web/data"
    params:
      state: "present"
      path: "/scratch/data"
"#;
        let error = planned(&[("plan.lusid", source)], None)
            .await
            .expect_err("an id holds no `/`");

        let span = error.span().expect("the error is placed in the plan file");
        assert_eq!(&source[span.range()], "\"web/data\"");
        assert!(error.to_string().contains("not '/'"), "{error}");
    }
}
