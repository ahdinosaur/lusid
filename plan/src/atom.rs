//! An atom with its names: its key, and the path of each item that
//! declares it.

use serde::{Deserialize, Serialize};

use lusid_resource::{AtomKey, Resource};

use crate::PlanPath;

/// An atom as a tree of atoms names it: what it is on the machine, where
/// the plan declares it, and what the plan asks of it.
///
/// The key and the paths hold from run to run of one plan, and for every
/// other atom where an item is added or dropped. An atom's place in the
/// tree does not.
///
/// On the wire: `{"key":"apt:curl","paths":["web/tools"],"resource":{...}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Atom {
    /// What the atom is on the machine.
    pub key: AtomKey,

    /// The path of each plan item that declares the atom, each once, in
    /// the tree's order. Empty for one atom alone, which no item
    /// declares: the one a locked machine's worker makes from its lock.
    pub paths: Vec<PlanPath>,

    /// What the plan asks of the thing.
    pub resource: Resource,
}

impl Atom {
    /// The atom the item at `path` declares as `resource`, and no other
    /// item with it.
    pub fn of(resource: Resource, path: PlanPath) -> Self {
        Self {
            key: resource.key(&path),
            paths: vec![path],
            resource,
        }
    }
}

#[cfg(test)]
mod tests {
    use lusid_resource::apt::AptResource;

    use super::*;

    #[test]
    fn an_atom_goes_on_the_wire_as_its_key_its_paths_and_its_resource() {
        let resource = Resource::Apt(AptResource::Present {
            package: "curl".into(),
        });
        let atom = Atom::of(resource, "web/tools".parse().expect("a path"));

        let wire = serde_json::to_value(&atom).expect("an atom encodes");

        assert_eq!(
            wire,
            serde_json::json!({
                "key": "apt:curl",
                "paths": ["web/tools"],
                "resource": { "Apt": { "Present": { "package": "curl" } } },
            })
        );
        let read: Atom = serde_json::from_value(wire).expect("an atom decodes");
        assert_eq!(read, atom);
    }
}
