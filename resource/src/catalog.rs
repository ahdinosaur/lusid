//! The catalog: what a plan can declare, as data a program can read.
//!
//! Each resource type declares the shapes of its params beside its parser,
//! in its impl of [`DeclaredParams`], and the systems it is for in its
//! impl of [`ResourceType`]. [`catalog`] lists every type with both, and
//! the MCP tool `resource_types` returns that list.
//!
//! The parser decides what a plan may write, and the test below holds each
//! type's shapes to it: a param the parser takes and no shape holds fails
//! it, and so does a param a shape holds that the parser does not take.

use serde::Serialize;

use lusid_params::{DeclaredParams, Shape};
use lusid_system::OsKind;

use crate::ResourceType;
use crate::resources::{
    apt::Apt, apt_refresh::AptRefresh, apt_repo::AptRepo, apt_upgrade::AptUpgrade, aur::Aur,
    brew::Brew, brew_refresh::BrewRefresh, brew_upgrade::BrewUpgrade, command::Command,
    defaults::Defaults, directory::Directory, file::File, flatpak::Flatpak,
    flatpak_remote::FlatpakRemote, git::Git, group::Group, launchd::Launchd, pacman::Pacman,
    pacman_upgrade::PacmanUpgrade, podman::Podman, registry::Registry,
    scheduled_task::ScheduledTask, secret::Secret, systemd::Systemd, user::User,
    windows_service::WindowsService, winget::Winget, winget_upgrade::WingetUpgrade,
};

/// One resource type of the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CatalogEntry {
    /// The type's id. A plan item names the type as `@resource/<id>`.
    pub resource_type: &'static str,

    /// What the type manages, in a line.
    pub means: &'static str,

    /// The systems the type is for. A plan that names it for a machine
    /// of another system has a mistake.
    pub systems: &'static [OsKind],

    /// Each shape the type's params take.
    pub shapes: &'static [Shape],
}

/// Something done once for each resource type.
trait EachType {
    fn of<R: ResourceType>(&mut self);
}

/// Every resource type a plan can name, in the order of their ids. A new
/// type gets its line here, which puts it in the catalog and under the
/// test that holds its shapes to its parser.
fn each_type(each: &mut impl EachType) {
    each.of::<Apt>();
    each.of::<AptRefresh>();
    each.of::<AptRepo>();
    each.of::<AptUpgrade>();
    each.of::<Aur>();
    each.of::<Brew>();
    each.of::<BrewRefresh>();
    each.of::<BrewUpgrade>();
    each.of::<Command>();
    each.of::<Defaults>();
    each.of::<Directory>();
    each.of::<File>();
    each.of::<Flatpak>();
    each.of::<FlatpakRemote>();
    each.of::<Git>();
    each.of::<Group>();
    each.of::<Launchd>();
    each.of::<Pacman>();
    each.of::<PacmanUpgrade>();
    each.of::<Podman>();
    each.of::<Registry>();
    each.of::<ScheduledTask>();
    each.of::<Secret>();
    each.of::<Systemd>();
    each.of::<User>();
    each.of::<WindowsService>();
    each.of::<Winget>();
    each.of::<WingetUpgrade>();
}

/// The catalog: every resource type a plan can name, in the order of their
/// ids, each with the shapes its params take.
pub fn catalog() -> Vec<CatalogEntry> {
    struct Entries(Vec<CatalogEntry>);

    impl EachType for Entries {
        fn of<R: ResourceType>(&mut self) {
            self.0.push(CatalogEntry {
                resource_type: R::ID,
                means: R::Params::MEANS,
                systems: R::SYSTEMS,
                shapes: R::Params::SHAPES,
            });
        }
    }

    let mut entries = Entries(Vec::new());
    each_type(&mut entries);
    entries.0
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;

    use indexmap::IndexMap;
    use rimu::{Number, SourceId, Span, Spanned, Value};

    use lusid_params::{How, Kind, Param, ParamsContext, ParseError, ParseParams, StructFields};

    use super::*;

    fn spanned(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn strings(items: &[&str]) -> Value {
        let items = items
            .iter()
            .map(|item| spanned(Value::String((*item).into())));
        Value::List(items.collect())
    }

    /// A value a plan could write for `param`: one of the param's type,
    /// or, for a param whose parser holds the value to more than its type,
    /// one that passes.
    fn example(resource_type: &str, shape: &Shape, param: &Param) -> Value {
        // An apt repository of exact paths, which is the shape that need
        // not hold `components`.
        let flat = shape
            .required
            .iter()
            .all(|param| param.name != "components");
        match (resource_type, param.name) {
            ("apt-repo", "suites") if flat => strings(&["/"]),
            ("apt-repo", "components") if flat => strings(&[]),
            ("apt-repo", "key_fingerprints") => {
                strings(&["0218 2e60 104f cdc2 6eae  1b85 97a5 d4cb 8793 f200"])
            }
            ("systemd", "name") => Value::String("x.service".into()),
            ("apt" | "aur" | "brew" | "pacman", "state") => Value::String("absent".into()),
            ("defaults", "state") => Value::String("present".into()),
            // A job to be loaded names its property list, and one that is
            // not to be loaded names none.
            ("launchd", "loaded") => {
                Value::Boolean(shape.required.iter().any(|param| param.name == "plist"))
            }
            ("launchd", "name") => Value::String("com.example.x".into()),
            // A value of the user's own hive, which takes no mark.
            ("registry", "key") => Value::String("HKCU\\Software\\x".into()),
            ("registry", "state") => Value::String("present".into()),
            ("registry", "sudo") => Value::Boolean(false),
            ("scheduled-task", "state") => Value::String("present".into()),
            ("scheduled-task", "account") => Value::String("LocalService".into()),
            ("windows-service", "state") => Value::String("present".into()),
            ("windows-service", "start") => Value::String("auto".into()),
            ("windows-service", "account") => Value::String("LocalService".into()),
            ("winget", "id") => Value::String("Publisher.Package".into()),
            ("winget", "state") => Value::String("absent".into()),
            _ => match param.kind {
                Kind::String => Value::String("x".into()),
                Kind::Number => Value::Number(Number::from(1u32)),
                Kind::Boolean => Value::Boolean(true),
                Kind::HostPath => Value::HostPath(PathBuf::from("/project/x")),
                Kind::TargetPath => Value::String("/x".into()),
                Kind::StringList => strings(&["x"]),
                Kind::HostPathList => {
                    Value::List(vec![spanned(Value::HostPath(PathBuf::from("/project/x")))])
                }
            },
        }
    }

    /// An item of `shape`: what picks the shape, then each of `params`,
    /// then `more`.
    fn item(
        resource_type: &str,
        shape: &Shape,
        params: &[&Param],
        more: Option<&str>,
    ) -> Spanned<Value> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        if let Some(when) = shape.when {
            map.insert(when.param.into(), spanned(Value::String(when.is.into())));
        }
        for param in params {
            let value = example(resource_type, shape, param);
            map.insert(param.name.into(), spanned(value));
        }
        if let Some(key) = more {
            map.insert(key.into(), spanned(Value::Boolean(true)));
        }
        spanned(Value::Object(map))
    }

    /// How the shapes say each key of `shape` is asked for: the key that
    /// picks the shape as one of the values that pick the type's shapes.
    fn declared(shapes: &[Shape], shape: &Shape) -> Result<BTreeMap<String, How>, String> {
        let mut keys = BTreeMap::new();
        let mut hold = |key: &str, how: How| match keys.insert(key.to_owned(), how) {
            None => Ok(()),
            Some(_) => Err(format!("the shape holds `{key}` twice")),
        };
        if let Some(when) = shape.when {
            let values = shapes.iter().filter_map(|shape| shape.when);
            let values = values.filter(|other| other.param == when.param);
            hold(when.param, one_of(values.map(|other| other.is)))?;
        }
        for param in shape.required {
            hold(param.name, How::Required)?;
        }
        for param in shape.optional {
            hold(param.name, How::Optional)?;
        }
        Ok(keys)
    }

    /// The values that pick a shape, in one order whoever lists them.
    fn one_of(values: impl IntoIterator<Item = &'static str>) -> How {
        let values: BTreeSet<&str> = values.into_iter().collect();
        How::OneOf(values.into_iter().collect())
    }

    /// Where the shapes of `R` and its parser disagree, in words.
    fn disagreements<R: ResourceType>() -> Vec<String> {
        let shapes = R::Params::SHAPES;
        // A key a shape holds, or one whose value picks a shape: a parser
        // may look for either before it reads it.
        let named: BTreeSet<&str> = shapes
            .iter()
            .flat_map(|shape| shape.params().map(|param| param.name))
            .chain(
                shapes
                    .iter()
                    .filter_map(|shape| shape.when.map(|when| when.param)),
            )
            .collect();
        let project = ParamsContext::new("/project", OsKind::Linux);
        let mut found = Vec::new();
        let mut picked = BTreeSet::new();
        for when in shapes.iter().filter_map(|shape| shape.when) {
            if !picked.insert((when.param, when.is)) {
                found.push(format!(
                    "@resource/{}: two shapes are picked by `{}: \"{}\"`",
                    R::ID,
                    when.param,
                    when.is
                ));
            }
        }
        for (index, shape) in shapes.iter().enumerate() {
            let mut differs =
                |what: String| found.push(format!("@resource/{}, shape {index}: {what}", R::ID));
            let required: Vec<&Param> = shape.required.iter().collect();
            let all: Vec<&Param> = shape.params().collect();

            // What the parser asks for, on its way through an item of the
            // shape's required params.
            let value = item(R::ID, shape, &required, None);
            let mut fields = StructFields::new(value, &project).expect("the item is an object");
            if let Err(error) = R::Params::parse_fields(&mut fields) {
                differs(format!(
                    "an item of its required params is refused: {error}"
                ));
                continue;
            }
            let mut asked = BTreeMap::new();
            for ask in fields.asked() {
                match &ask.how {
                    How::Peeked if named.contains(ask.key.as_str()) => {}
                    How::Peeked => differs(format!(
                        "the parser looks for `{}`, which no shape holds",
                        ask.key
                    )),
                    How::OneOf(values) => {
                        asked.insert(ask.key.clone(), one_of(values.iter().copied()));
                    }
                    how => {
                        asked.insert(ask.key.clone(), how.clone());
                    }
                }
            }
            match declared(shapes, shape) {
                Ok(declared) if declared == asked => {}
                Ok(declared) => differs(format!(
                    "the shape holds {declared:?}, and the parser asks for {asked:?}"
                )),
                Err(twice) => differs(twice),
            }

            if let Err(error) = R::Params::parse_params(item(R::ID, shape, &all, None), &project) {
                differs(format!("an item of all its params is refused: {error}"));
            }

            let unknown = "no_such_param";
            match R::Params::parse_params(item(R::ID, shape, &required, Some(unknown)), &project) {
                Err(error) if matches!(error.inner(), ParseError::UnknownField { key, .. } if key == unknown) =>
                    {}
                Err(error) => differs(format!(
                    "a param no shape holds is refused as something else: {error}"
                )),
                Ok(_) => differs("a param no shape holds is taken".to_owned()),
            }
        }
        found
    }

    #[test]
    fn the_catalog_and_the_parser_agree_for_every_type() {
        struct Found(Vec<String>);

        impl EachType for Found {
            fn of<R: ResourceType>(&mut self) {
                self.0.extend(disagreements::<R>());
            }
        }

        let mut found = Found(Vec::new());
        each_type(&mut found);

        assert!(found.0.is_empty(), "{:#?}", found.0);
    }

    #[test]
    fn the_catalog_lists_each_type_with_its_shapes_in_the_order_of_the_ids() {
        let catalog = catalog();

        let ids: Vec<&str> = catalog.iter().map(|entry| entry.resource_type).collect();
        let mut in_order = ids.clone();
        in_order.sort_unstable();
        in_order.dedup();
        assert_eq!(ids, in_order);
        for entry in &catalog {
            assert!(!entry.shapes.is_empty(), "{}", entry.resource_type);
            assert!(!entry.means.is_empty(), "{}", entry.resource_type);
        }
        let file = catalog
            .iter()
            .find(|entry| entry.resource_type == "file")
            .expect("the catalog holds the file type");
        assert_eq!(
            serde_json::to_value(file.shapes[3]).expect("encode"),
            serde_json::json!({
                "when": { "param": "state", "is": "absent", "means": "The file is not there." },
                "required": [{
                    "name": "path",
                    "type": "target-path",
                    "means": "Where the file is on the machine.",
                }],
                "optional": [{
                    "name": "sudo",
                    "type": "boolean",
                    "means": "True to read and write the file under `sudo -A`. \
                              False where it is left out.",
                }],
            })
        );
    }

    #[test]
    fn each_type_says_the_systems_it_is_for() {
        use OsKind::{Linux, Macos, Windows};

        let said: Vec<(&str, &[OsKind])> = catalog()
            .iter()
            .map(|entry| (entry.resource_type, entry.systems))
            .collect();

        let wanted: [(&str, &[OsKind]); 28] = [
            ("apt", &[Linux]),
            ("apt-refresh", &[Linux]),
            ("apt-repo", &[Linux]),
            ("apt-upgrade", &[Linux]),
            ("aur", &[Linux]),
            ("brew", &[Macos]),
            ("brew-refresh", &[Macos]),
            ("brew-upgrade", &[Macos]),
            ("command", &[Linux, Macos]),
            ("defaults", &[Macos]),
            ("directory", &[Linux, Macos, Windows]),
            ("file", &[Linux, Macos, Windows]),
            ("flatpak", &[Linux]),
            ("flatpak-remote", &[Linux]),
            ("git", &[Linux, Macos]),
            ("group", &[Linux]),
            ("launchd", &[Macos]),
            ("pacman", &[Linux]),
            ("pacman-upgrade", &[Linux]),
            ("podman", &[Linux]),
            ("registry", &[Windows]),
            ("scheduled-task", &[Windows]),
            ("secret", &[Linux, Macos]),
            ("systemd", &[Linux]),
            ("user", &[Linux, Macos, Windows]),
            ("windows-service", &[Windows]),
            ("winget", &[Windows]),
            ("winget-upgrade", &[Windows]),
        ];
        assert_eq!(said, wanted);
    }

    #[test]
    fn the_catalog_lists_each_type_s_systems() {
        let catalog = serde_json::to_value(catalog()).expect("encode");

        let systems_of = |id: &str| {
            let entries = catalog.as_array().expect("a list");
            let entry = entries.iter().find(|entry| entry["resource_type"] == id);
            entry.expect("the catalog holds the type")["systems"].clone()
        };
        assert_eq!(systems_of("apt"), serde_json::json!(["linux"]));
        assert_eq!(
            systems_of("file"),
            serde_json::json!(["linux", "macos", "windows"])
        );
        assert_eq!(systems_of("git"), serde_json::json!(["linux", "macos"]));
        for entry in catalog.as_array().expect("a list") {
            let systems = entry["systems"].as_array().expect("a list");
            assert!(!systems.is_empty(), "{}", entry["resource_type"]);
        }
    }

    /// The row of the systems table of the resources reference for
    /// `entry`'s type, as the catalog has it.
    fn systems_row(entry: &CatalogEntry) -> String {
        let systems: Vec<String> = entry.systems.iter().map(OsKind::to_string).collect();
        format!("| `{}` | {} |", entry.resource_type, systems.join(", "))
    }

    #[test]
    fn the_resources_reference_lists_each_type_s_systems_as_the_catalog_does() {
        let page = include_str!("../../docs/reference/resources.md");
        let rows: Vec<String> = catalog().iter().map(systems_row).collect();

        let missing: Vec<&String> = rows.iter().filter(|row| !page.contains(*row)).collect();
        assert!(missing.is_empty(), "{missing:#?}");
    }

    /// The section of the resources reference for the type `id`: from its
    /// heading to the next type's.
    fn section_of<'page>(page: &'page str, id: &str) -> &'page str {
        let heading = format!("\n## `@resource/{id}`");
        let start = page
            .find(&heading)
            .unwrap_or_else(|| panic!("the resources reference has a section for {id}"));
        let rest = &page[start + heading.len()..];
        let end = rest.find("\n## `@resource/").unwrap_or(rest.len());
        &rest[..end]
    }

    #[test]
    fn the_resources_reference_names_every_param_and_state_the_catalog_holds() {
        let page = include_str!("../../docs/reference/resources.md");
        let mut missing = Vec::new();
        for entry in catalog() {
            let section = section_of(page, entry.resource_type);
            // A value that picks a shape, as a plan writes it, then each
            // param by its name.
            let whens = entry.shapes.iter().filter_map(|shape| shape.when);
            let params = entry.shapes.iter().flat_map(Shape::params);
            let names: BTreeSet<String> = whens
                .map(|when| format!("\"{}\"", when.is))
                .chain(params.map(|param| format!("`{}`", param.name)))
                .collect();
            for name in names {
                if !section.contains(&name) {
                    missing.push(format!("@resource/{}: {name}", entry.resource_type));
                }
            }
        }

        assert!(missing.is_empty(), "{missing:#?}");
    }
}
