//! The keys a plan names to forget, and the check that no item of the plan
//! names one of them.

use std::fmt;

use rimu::Span;
use thiserror::Error;

use lusid_resource::AtomKey;

use crate::{Atom, ItemPlace, PlanId, PlanTree, item_leaves};

/// A key a plan file names to forget, in its `forget`: a thing the machine
/// keeps, which lusid is to track no longer. A run drops such a key from
/// its managed set and does nothing to the thing.
#[derive(Debug, Clone)]
pub struct ForgetKey {
    /// What the thing is on the machine.
    pub key: AtomKey,

    /// Where the plan file writes the key.
    pub span: Span,

    /// The plan file that names it.
    pub plan_id: PlanId,
}

/// Hold that no atom of `tree` has a key of `forget`: a plan that names a
/// thing is to keep it, and a plan that names its key to forget is to let
/// it go, so a plan that does both says two things of one thing.
///
/// `tree` is the whole plan, whatever part of it a run covers. Where
/// several keys are named both ways, the error is the first of `forget`,
/// with the first item of the tree that declares it. It is boxed, as it
/// holds a key and a path and would make every `Ok` as large.
pub fn check_forget(
    tree: &PlanTree<Atom>,
    forget: &[ForgetKey],
) -> Result<(), Box<ForgetNamesAnAtom>> {
    let atoms = item_leaves(tree);
    for named in forget {
        if let Some(atom) = atoms.iter().find(|atom| atom.node.key == named.key) {
            return Err(Box::new(ForgetNamesAnAtom {
                forget: named.clone(),
                place: ItemPlace {
                    path: atom.path.clone(),
                    plan_id: atom.plan_id.clone(),
                },
            }));
        }
    }
    Ok(())
}

/// A key a plan names to forget that an item of the plan declares too.
#[derive(Debug, Clone, Error)]
pub struct ForgetNamesAnAtom {
    /// The entry of `forget`.
    pub forget: ForgetKey,

    /// The first item of the tree that declares the key.
    pub place: ItemPlace,
}

impl fmt::Display for ForgetNamesAnAtom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { forget, place } = self;
        write!(
            f,
            "the 'forget' of {} names {}, which the item {place} declares: a key is forgotten \
             only once no item of the plan names it. Drop the item, or the entry of 'forget'",
            forget.plan_id.name(),
            forget.key,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rimu::SourceId;

    use lusid_operation::operations::file::FilePath;
    use lusid_resource::{Resource, file::FileResource};

    use super::*;
    use crate::{PlanMeta, PlanNodeId, merge_atoms};

    fn item(path: &str, file: &str, at: &str) -> PlanTree<Resource> {
        let meta = PlanMeta {
            id: Some(PlanNodeId::PlanItem {
                path: path.parse().expect("the test's path is one"),
                plan_id: PlanId::Path(PathBuf::from(file)),
            }),
            ..PlanMeta::default()
        };
        let atom = PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: Resource::File(FileResource::Present {
                mode: None,
                owner: Default::default(),
                path: FilePath::new(at),
                sudo: false,
            }),
        };
        PlanTree::branch(meta, [atom])
    }

    fn forget(key: &str, file: &str) -> ForgetKey {
        ForgetKey {
            key: key.parse().expect("the test's key is one"),
            span: Span::new(SourceId::empty(), 0, 0),
            plan_id: PlanId::Path(PathBuf::from(file)),
        }
    }

    /// A key no item declares passes, whichever plan file names it. One
    /// an item declares is refused by a message that names the key, the
    /// plan file whose `forget` holds it and the item, though that item
    /// stands in another plan file.
    #[test]
    fn a_key_named_to_forget_that_an_item_of_the_plan_declares_is_refused_by_name() {
        let tree = PlanTree::branch(
            PlanMeta::default(),
            [
                item("motd", "plan.lusid", "/etc/motd"),
                item("web/issue", "web.lusid", "/etc/issue"),
            ],
        );
        let tree = merge_atoms(&tree).expect("the test's atoms agree");

        let gone = [
            forget("file:/etc/gone", "plan.lusid"),
            forget("user:deploy", "web.lusid"),
        ];
        check_forget(&tree, &gone).expect("no item declares either key");
        check_forget(&tree, &[]).expect("a plan that names none passes");

        let named = [
            forget("file:/etc/gone", "plan.lusid"),
            forget("file:/etc/issue", "plan.lusid"),
        ];
        let error = check_forget(&tree, &named).expect_err("an item declares the second key");
        assert_eq!(error.forget.key.to_string(), "file:/etc/issue");
        assert_eq!(
            error.to_string(),
            "the 'forget' of plan.lusid names file:/etc/issue, which the item web/issue in \
             web.lusid declares: a key is forgotten only once no item of the plan names it. \
             Drop the item, or the entry of 'forget'"
        );
    }
}
