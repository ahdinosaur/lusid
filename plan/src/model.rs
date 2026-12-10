#![allow(dead_code)]

use std::str::FromStr;

use displaydoc::Display;
use rimu::{Function, Span, Spanned, Value, ValueObject};
use rimu_interop::FromRimu;
use thiserror::Error;

use lusid_params::{ParamTypes, ParamTypesFromRimuError, innermost_span};
use lusid_resource::{AtomKey, AtomKeyError};

use crate::path::{ItemId, ItemIdError};

#[derive(Debug, Clone)]
pub struct Name(pub String);

#[derive(Debug, Clone, Error, Display)]
pub enum NameFromRimuError {
    /// Expected a string for plan name
    NotAString,
}

impl FromRimu for Name {
    type Error = NameFromRimuError;

    fn from_rimu(value: Value) -> Result<Self, Self::Error> {
        let Value::String(string) = value else {
            return Err(NameFromRimuError::NotAString);
        };
        Ok(Name(string))
    }
}

#[derive(Debug, Clone)]
pub struct Version(pub String);

#[derive(Debug, Clone, Error, Display)]
pub enum VersionFromRimuError {
    /// Expected a string for plan version
    NotAString,
}

impl FromRimu for Version {
    type Error = VersionFromRimuError;

    fn from_rimu(value: Value) -> Result<Self, Self::Error> {
        let Value::String(string) = value else {
            return Err(VersionFromRimuError::NotAString);
        };
        Ok(Version(string))
    }
}

/// The keys of a plan file. Any other is an error, so that `forgot:`
/// written for `forget:` is reported, not dropped.
const PLAN_FIELDS: [&str; 5] = ["name", "version", "params", "setup", "forget"];

/// The fields of a plan item. Any other is an error, so that a misspelled
/// field such as `require:` is reported, not dropped.
const PLAN_ITEM_FIELDS: [&str; 6] = [
    "module",
    "id",
    "params",
    "requires",
    "required_by",
    "on_change",
];

/// The fields an `on_change` entry may hold, and those of a plan item it
/// refuses with errors of their own. Any other is an unknown field.
const INLINE_OPERATION_FIELDS: [&str; 5] = ["module", "params", "id", "requires", "required_by"];

/// The first field of `object` not in `known`, with its value's span. An
/// evaluated Rimu object keeps no key's span, so the value's span is the
/// nearest place to point at.
fn unknown_field(object: &ValueObject, known: &[&str]) -> Option<(String, Span)> {
    object
        .iter()
        .find(|(key, _)| !known.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.span()))
}

/// One entry of an item's `requires`: what the item waits on.
///
/// An entry is written as an `id` or as a key is. A written key holds a
/// `:` and no `id` can, so an entry needs no mark to say which it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requirement {
    /// The item of this `id` in the same plan file, in the same call of
    /// it.
    Sibling(ItemId),

    /// The atom of this key, wherever in the tree it is declared.
    Key(AtomKey),
}

/// Why a string is no entry of `requires`.
#[derive(Debug, Clone, PartialEq, Eq, Error, Display)]
pub enum RequirementError {
    /// an entry with a ":" in it is read as a key: {0}
    Key(#[from] AtomKeyError),

    /// an entry with no ":" in it is read as an id: {0}
    Id(#[from] ItemIdError),
}

/// The entry as a plan writes it: the `id`, or the key.
impl std::fmt::Display for Requirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Requirement::Sibling(id) => id.fmt(f),
            Requirement::Key(key) => key.fmt(f),
        }
    }
}

impl FromStr for Requirement {
    type Err = RequirementError;

    fn from_str(entry: &str) -> Result<Self, Self::Err> {
        if entry.contains(':') {
            Ok(Requirement::Key(entry.parse()?))
        } else {
            Ok(Requirement::Sibling(ItemId::new(entry)?))
        }
    }
}

/// An item from setup's returned list.
/// Example:
///   { module: "@resource/pkg", id: "install-nvim", params: { package: "nvim" } }
#[derive(Debug, Clone)]
pub struct PlanItem {
    pub id: Spanned<ItemId>,
    pub module: Spanned<String>,
    pub params: Option<Spanned<Value>>,
    pub requires: Vec<Spanned<Requirement>>,
    pub required_by: Vec<Spanned<ItemId>>,
    /// Inline `@operation/<id>` items to run when this plan item's resource has
    /// any change to apply. Must be empty unless `module` is `@resource/<id>`;
    /// rejected at lowering time on nested plans and `@operation/*` items.
    pub on_change: Vec<Spanned<InlineOperation>>,
}

/// One entry inside a plan item's `on_change` list.
///
/// Shape mirrors [`PlanItem`] but is restricted: only `module` and `params`
/// are accepted (and `module` must be `@operation/<id>`). Declaring `id`,
/// `requires`, or `required_by` on an inline operation is rejected with an
/// error pointing to the offending field's span.
///
/// TODO(cc): named, by-reference hooks. Today hooks are inline only, which
/// rules out reuse (`on_change: ["reload-nginx"]`) and any per-hook id /
/// requires / required_by. A fix needs a registry of named handlers
/// resolved before causality runs, plus a relaxation of the rejections in
/// `parse_inline_operation` for handler items whose module is a registered
/// handler reference.
#[derive(Debug, Clone)]
pub struct InlineOperation {
    pub module: Spanned<String>,
    pub params: Option<Spanned<Value>>,
}

#[derive(Debug, Clone, Error, Display)]
pub enum IntoPlanItemError {
    /// Expected an object for plan action
    NotAnObject,
    /// Missing property: "module"
    ModuleMissing,
    /// Property "module" must be a string
    ModuleNotAString { span: Span },
    /// Missing property: "id"
    IdMissing,
    /// Property "id" must be a string
    IdNotAString { span: Span },
    /// Invalid property "id": {error}
    IdRefused { error: ItemIdError, span: Span },
    /// Property "requires" must be a list
    RequiresNotAList { span: Span },
    /// "requires" list item must be a string
    RequiresItemNotAString { item_span: Span },
    /// Invalid "requires" list item: {error}
    RequiresItemRefused {
        error: RequirementError,
        item_span: Span,
    },
    /// Property "required_by" must be a list
    RequiredByNotAList { span: Span },
    /// "required_by" list item must be a string
    RequiredByItemNotAString { item_span: Span },
    /// Invalid "required_by" list item: {error}
    RequiredByItemRefused { error: ItemIdError, item_span: Span },

    /// Property "on_change" must be a list
    OnChangeNotAList { span: Span },
    /// "on_change" list item must be an object
    OnChangeItemNotAnObject { item_span: Span },
    /// "on_change" item is missing required property "module"
    OnChangeItemModuleMissing { item_span: Span },
    /// "on_change" item property "module" must be a string
    OnChangeItemModuleNotAString { item_span: Span },
    /// "on_change" items cannot declare "id" - hooks are anonymous and cannot be referenced from elsewhere. If you need a named, reusable action, declare a separate `@resource/command` with an `is_installed` probe.
    InlineOperationHasId { span: Span },
    /// "on_change" items cannot declare "requires" - handlers run after the resource they're attached to. To order one hook before another, combine them into a single shell operation, or attach the second hook to a downstream resource.
    InlineOperationHasRequires { span: Span },
    /// "on_change" items cannot declare "required_by" - see `InlineOperationHasRequires`.
    InlineOperationHasRequiredBy { span: Span },

    /// Unknown property "{field}": a plan item has only "module", "id", "params", "requires", "required_by" and "on_change"
    UnknownField { field: String, span: Span },

    /// Unknown property "{field}" on an "on_change" item: it has only "module" and "params"
    OnChangeItemUnknownField { field: String, span: Span },
}

impl IntoPlanItemError {
    /// The span of the property that is wrong, where the error names one.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::ModuleNotAString { span }
            | Self::IdNotAString { span }
            | Self::IdRefused { span, .. }
            | Self::RequiresNotAList { span }
            | Self::RequiredByNotAList { span }
            | Self::OnChangeNotAList { span }
            | Self::InlineOperationHasId { span }
            | Self::InlineOperationHasRequires { span }
            | Self::InlineOperationHasRequiredBy { span }
            | Self::UnknownField { span, .. }
            | Self::OnChangeItemUnknownField { span, .. } => Some(span.clone()),
            Self::RequiresItemNotAString { item_span }
            | Self::RequiresItemRefused { item_span, .. }
            | Self::RequiredByItemNotAString { item_span }
            | Self::RequiredByItemRefused { item_span, .. }
            | Self::OnChangeItemNotAnObject { item_span }
            | Self::OnChangeItemModuleMissing { item_span }
            | Self::OnChangeItemModuleNotAString { item_span } => Some(item_span.clone()),
            Self::NotAnObject | Self::ModuleMissing | Self::IdMissing => None,
        }
    }
}

impl FromRimu for PlanItem {
    type Error = IntoPlanItemError;

    fn from_rimu(value: Value) -> Result<Self, Self::Error> {
        let Value::Object(mut object) = value else {
            return Err(IntoPlanItemError::NotAnObject);
        };

        // Checked first, so that `modul:` is named rather than reported as a
        // missing `module`.
        if let Some((field, span)) = unknown_field(&object, &PLAN_ITEM_FIELDS) {
            return Err(IntoPlanItemError::UnknownField { field, span });
        }

        let module = match object.swap_remove("module") {
            Some(sp) => {
                let (value, span) = sp.clone().take();
                match value {
                    Value::String(s) => Spanned::new(s, span),
                    _ => {
                        return Err(IntoPlanItemError::ModuleNotAString { span });
                    }
                }
            }
            None => return Err(IntoPlanItemError::ModuleMissing),
        };

        let id = match object.swap_remove("id") {
            Some(sp) => {
                let (value, span) = sp.take();
                match value {
                    Value::String(s) => match ItemId::new(s) {
                        Ok(id) => Spanned::new(id, span),
                        Err(error) => return Err(IntoPlanItemError::IdRefused { error, span }),
                    },
                    _ => return Err(IntoPlanItemError::IdNotAString { span }),
                }
            }
            None => return Err(IntoPlanItemError::IdMissing),
        };

        let params = object.swap_remove("params");

        let requires = match object.swap_remove("requires") {
            None => Vec::new(),
            Some(value) => {
                let (value, span) = value.clone().take();
                match value {
                    Value::List(items) => {
                        let mut out = Vec::with_capacity(items.len());
                        for item in items {
                            let (item_value, item_span) = item.clone().take();
                            match item_value {
                                Value::String(s) => match s.parse::<Requirement>() {
                                    Ok(entry) => out.push(Spanned::new(entry, item_span)),
                                    Err(error) => {
                                        return Err(IntoPlanItemError::RequiresItemRefused {
                                            error,
                                            item_span,
                                        });
                                    }
                                },
                                _ => {
                                    return Err(IntoPlanItemError::RequiresItemNotAString {
                                        item_span,
                                    });
                                }
                            }
                        }
                        out
                    }
                    _ => return Err(IntoPlanItemError::RequiresNotAList { span }),
                }
            }
        };

        let required_by = match object.swap_remove("required_by") {
            None => Vec::new(),
            Some(value) => {
                let (value, span) = value.clone().take();
                match value {
                    Value::List(items) => {
                        let mut out = Vec::with_capacity(items.len());
                        for item in items {
                            let (item_value, item_span) = item.clone().take();
                            match item_value {
                                Value::String(s) => match ItemId::new(s) {
                                    Ok(id) => out.push(Spanned::new(id, item_span)),
                                    Err(error) => {
                                        return Err(IntoPlanItemError::RequiredByItemRefused {
                                            error,
                                            item_span,
                                        });
                                    }
                                },
                                _ => {
                                    return Err(IntoPlanItemError::RequiredByItemNotAString {
                                        item_span,
                                    });
                                }
                            }
                        }
                        out
                    }
                    _ => return Err(IntoPlanItemError::RequiredByNotAList { span }),
                }
            }
        };

        let on_change = match object.swap_remove("on_change") {
            None => Vec::new(),
            Some(value) => {
                let (value, span) = value.clone().take();
                match value {
                    Value::List(items) => {
                        let mut out = Vec::with_capacity(items.len());
                        for item in items {
                            let (item_value, item_span) = item.clone().take();
                            let op = parse_inline_operation(item_value, item_span.clone())?;
                            out.push(Spanned::new(op, item_span));
                        }
                        out
                    }
                    _ => return Err(IntoPlanItemError::OnChangeNotAList { span }),
                }
            }
        };

        Ok(PlanItem {
            id,
            module,
            params,
            requires,
            required_by,
            on_change,
        })
    }
}

/// Parse one `on_change` entry into an [`InlineOperation`].
///
/// Not a [`FromRimu`] impl because we need the enclosing list-item span at
/// hand for error variants like `OnChangeItemNotAnObject` and
/// `OnChangeItemModuleMissing` where the offending location is the item itself,
/// not a sub-field.
fn parse_inline_operation(
    value: Value,
    item_span: Span,
) -> Result<InlineOperation, IntoPlanItemError> {
    let Value::Object(mut object) = value else {
        return Err(IntoPlanItemError::OnChangeItemNotAnObject { item_span });
    };

    if let Some((field, span)) = unknown_field(&object, &INLINE_OPERATION_FIELDS) {
        return Err(IntoPlanItemError::OnChangeItemUnknownField { field, span });
    }

    // Reject disallowed fields with span pointing at the offending key's
    // value. See `InlineOperation`'s TODO(cc) for the named-hooks fix that
    // would lift these rejections.
    if let Some(sp) = object.swap_remove("id") {
        let (_, span) = sp.take();
        return Err(IntoPlanItemError::InlineOperationHasId { span });
    }
    if let Some(sp) = object.swap_remove("requires") {
        let (_, span) = sp.take();
        return Err(IntoPlanItemError::InlineOperationHasRequires { span });
    }
    if let Some(sp) = object.swap_remove("required_by") {
        let (_, span) = sp.take();
        return Err(IntoPlanItemError::InlineOperationHasRequiredBy { span });
    }

    let module = match object.swap_remove("module") {
        Some(sp) => {
            let (value, span) = sp.clone().take();
            match value {
                Value::String(s) => Spanned::new(s, span),
                _ => {
                    return Err(IntoPlanItemError::OnChangeItemModuleNotAString {
                        item_span: span,
                    });
                }
            }
        }
        None => {
            return Err(IntoPlanItemError::OnChangeItemModuleMissing { item_span });
        }
    };

    let params = object.swap_remove("params");

    Ok(InlineOperation { module, params })
}

#[derive(Debug, Clone)]
pub struct SetupFunction(pub Function);

#[derive(Debug, Clone, Error, Display)]
pub enum SetupFunctionFromRimuError {
    /// Expected a function for "setup"
    NotAFunction,
}

impl FromRimu for SetupFunction {
    type Error = SetupFunctionFromRimuError;

    fn from_rimu(value: Value) -> Result<Self, Self::Error> {
        let Value::Function(func) = value else {
            return Err(SetupFunctionFromRimuError::NotAFunction);
        };
        Ok(SetupFunction(func))
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub name: Option<Spanned<Name>>,
    pub version: Option<Spanned<Version>>,
    pub params: Option<Spanned<ParamTypes>>,
    /// setup: (params, system) => list of PlanItem
    pub setup: Spanned<SetupFunction>,
    /// The keys the plan file names to forget, as `forget` lists them:
    /// each a thing the machine keeps and lusid is to track no longer.
    pub forget: Vec<Spanned<AtomKey>>,
}

#[derive(Debug, Clone, Error, Display)]
pub enum PlanFromRimuError {
    /// Expected an object for plan
    NotAnObject,
    /// Invalid plan name: {0}
    Name(Spanned<NameFromRimuError>),
    /// Invalid plan version: {0}
    Version(Spanned<VersionFromRimuError>),
    /// Invalid plan params: {0}
    Params(Spanned<ParamTypesFromRimuError>),
    /// Missing property: "setup"
    SetupMissing,
    /// "setup" is not a function: {0}
    SetupNotAFunction(Spanned<SetupFunctionFromRimuError>),

    /// Property "forget" must be a list of keys, each a string as "file:/etc/motd"
    ForgetNotAList { span: Span },

    /// "forget" list item must be a string, a key as "file:/etc/motd"
    ForgetItemNotAString { item_span: Span },

    /// Invalid "forget" list item: {error}
    ForgetItemRefused {
        #[source]
        error: AtomKeyError,
        item_span: Span,
    },

    /// Unknown property "{field}": a plan file has only "name", "version", "params", "setup" and "forget"
    UnknownField { field: String, span: Span },
}

impl PlanFromRimuError {
    /// The span of the property that is wrong, where the error names one:
    /// the innermost.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::Name(error) => Some(error.span()),
            Self::Version(error) => Some(error.span()),
            Self::Params(error) => Some(innermost_span(error, ParamTypesFromRimuError::span)),
            Self::SetupNotAFunction(error) => Some(error.span()),
            Self::ForgetNotAList { span } | Self::UnknownField { span, .. } => Some(span.clone()),
            Self::ForgetItemNotAString { item_span }
            | Self::ForgetItemRefused { item_span, .. } => Some(item_span.clone()),
            Self::NotAnObject | Self::SetupMissing => None,
        }
    }
}

impl FromRimu for Plan {
    type Error = PlanFromRimuError;

    fn from_rimu(value: Value) -> Result<Self, Self::Error> {
        let Value::Object(mut object) = value else {
            return Err(PlanFromRimuError::NotAnObject);
        };

        // Checked first, so that `setp:` is named rather than reported as a
        // missing `setup`.
        if let Some((field, span)) = unknown_field(&object, &PLAN_FIELDS) {
            return Err(PlanFromRimuError::UnknownField { field, span });
        }

        let name = object
            .swap_remove("name")
            .map(|name| Name::from_rimu_spanned(name).map_err(PlanFromRimuError::Name))
            .transpose()?;

        let version = object
            .swap_remove("version")
            .map(|v| Version::from_rimu_spanned(v).map_err(PlanFromRimuError::Version))
            .transpose()?;

        let params = object
            .swap_remove("params")
            .map(|params| ParamTypes::from_rimu_spanned(params).map_err(PlanFromRimuError::Params))
            .transpose()?;

        let setup_sp = object
            .swap_remove("setup")
            .ok_or(PlanFromRimuError::SetupMissing)?;
        let setup = SetupFunction::from_rimu_spanned(setup_sp)
            .map_err(PlanFromRimuError::SetupNotAFunction)?;

        let forget = match object.swap_remove("forget") {
            None => Vec::new(),
            Some(value) => {
                let (value, span) = value.take();
                let Value::List(items) = value else {
                    return Err(PlanFromRimuError::ForgetNotAList { span });
                };
                let mut keys = Vec::with_capacity(items.len());
                for item in items {
                    let (item, item_span) = item.take();
                    let Value::String(written) = item else {
                        return Err(PlanFromRimuError::ForgetItemNotAString { item_span });
                    };
                    match written.parse::<AtomKey>() {
                        Ok(key) => keys.push(Spanned::new(key, item_span)),
                        Err(error) => {
                            return Err(PlanFromRimuError::ForgetItemRefused { error, item_span });
                        }
                    }
                }
                keys
            }
        };

        Ok(Plan {
            name,
            version,
            params,
            setup,
            forget,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use rimu::SourceId;

    use super::*;

    /// Evaluate `code`, a Rimu object, into the spanned value a plan's
    /// `setup` would return as one item.
    fn item_value(code: &str) -> Spanned<Value> {
        let (ast, errors) = rimu::parse(code, SourceId::empty());
        assert!(errors.is_empty(), "the test's Rimu must parse: {errors:?}");
        let env = Rc::new(RefCell::new(rimu::Environment::new()));
        rimu::evaluate(&ast.expect("the test's Rimu has code"), env)
            .expect("the test's Rimu must evaluate")
    }

    /// A plan file's `forget` is a list of keys, each read as a key is
    /// written, with its place. One that is no key is refused by name, at
    /// its place, and so is a `forget` that is no list and an entry that
    /// is no string. A plan file with no `forget` names none.
    #[test]
    fn a_plan_file_s_keys_to_forget_parse_and_one_that_is_no_key_is_refused_by_name() {
        let plan = |forget: &str| {
            let code = format!("name: \"web\"\nsetup: (params, system) => []\n{forget}");
            let read = Plan::from_rimu(item_value(&code).into_inner());
            (code, read)
        };

        let (code, read) = plan("forget:\n  - \"file:/etc/motd\"\n  - \"user:deploy\"\n");
        let forget = read.expect("the plan reads").forget;
        let written: Vec<(String, &str)> = forget
            .iter()
            .map(|key| (key.inner().to_string(), &code[key.span().range()]))
            .collect();
        assert_eq!(
            written,
            [
                ("file:/etc/motd".to_owned(), "\"file:/etc/motd\""),
                ("user:deploy".to_owned(), "\"user:deploy\""),
            ]
        );
        let (_, read) = plan("");
        assert!(read.expect("the plan reads").forget.is_empty());

        let (code, read) = plan("forget:\n  - \"file:/etc/motd\"\n  - \"motd\"\n");
        let error = read.expect_err("`motd` is no key");
        let PlanFromRimuError::ForgetItemRefused { item_span, .. } = &error else {
            panic!("expected ForgetItemRefused, got {error:?}");
        };
        assert_eq!(&code[item_span.range()], "\"motd\"");
        assert_eq!(error.span(), Some(item_span.clone()));
        assert_eq!(
            error.to_string(),
            "Invalid \"forget\" list item: invalid key \"motd\": no \":\" between a resource \
             type and a name"
        );

        let (code, read) = plan("forget: \"file:/etc/motd\"\n");
        let error = read.expect_err("a string is no list");
        let PlanFromRimuError::ForgetNotAList { span } = &error else {
            panic!("expected ForgetNotAList, got {error:?}");
        };
        assert_eq!(&code[span.range()], "\"file:/etc/motd\"");

        let (code, read) = plan("forget: [7]\n");
        let error = read.expect_err("a number is no key");
        let PlanFromRimuError::ForgetItemNotAString { item_span } = &error else {
            panic!("expected ForgetItemNotAString, got {error:?}");
        };
        assert_eq!(&code[item_span.range()], "7");
    }

    /// `forgot:` written for `forget:` would forget nothing, so the file
    /// meant to be kept would be removed: a key of a plan file lusid does
    /// not know is an error that names it, at its value, before any
    /// other reading.
    #[test]
    fn a_plan_file_with_a_key_lusid_does_not_know_is_an_error_naming_it() {
        let code = "name: \"web\"\nsetup: (params, system) => []\nforgot: [\"file:/etc/motd\"]\n";
        let error = Plan::from_rimu(item_value(code).into_inner())
            .expect_err("`forgot` is no key of a plan file");
        let PlanFromRimuError::UnknownField { field, span } = &error else {
            panic!("expected UnknownField, got {error:?}");
        };
        assert_eq!(field, "forgot");
        assert_eq!(&code[span.range()], "[\"file:/etc/motd\"]");
        assert_eq!(error.span(), Some(span.clone()));
        assert_eq!(
            error.to_string(),
            "Unknown property \"forgot\": a plan file has only \"name\", \"version\", \
             \"params\", \"setup\" and \"forget\""
        );

        // Named ahead of a missing `setup`, so `setp:` is reported as itself.
        let code = "name: \"web\"\nsetp: (params, system) => []\n";
        let error = Plan::from_rimu(item_value(code).into_inner())
            .expect_err("`setp` is no key of a plan file");
        assert!(
            matches!(&error, PlanFromRimuError::UnknownField { field, .. } if field == "setp"),
            "{error:?}"
        );

        let code = "name: \"web\"\nversion: \"0.1.0\"\nparams: {}\nsetup: (params, system) => []\nforget: []\n";
        Plan::from_rimu(item_value(code).into_inner()).expect("each key is known");
    }

    #[test]
    fn an_item_with_a_field_lusid_does_not_know_is_an_error_naming_it() {
        let code = "module: \"@resource/apt\"\nrequire: [\"firewall\"]\n";
        let error = PlanItem::from_rimu(item_value(code).into_inner())
            .expect_err("`require` is no field of a plan item");
        let IntoPlanItemError::UnknownField { field, span } = &error else {
            panic!("expected UnknownField, got {error:?}");
        };
        assert_eq!(field, "require");
        assert_eq!(&code[span.range()], "[\"firewall\"]");
        assert_eq!(error.span(), Some(span.clone()));
        assert!(error.to_string().contains("\"require\""), "{error}");
    }

    #[test]
    fn an_on_change_entry_with_a_field_lusid_does_not_know_is_an_error_naming_it() {
        let code = "module: \"@resource/file\"\nid: \"conf\"\non_change:\n  - module: \"@operation/systemd\"\n    parms: { name: \"nginx.service\" }\n";
        let error = PlanItem::from_rimu(item_value(code).into_inner())
            .expect_err("`parms` is no field of an on_change entry");
        let IntoPlanItemError::OnChangeItemUnknownField { field, span } = &error else {
            panic!("expected OnChangeItemUnknownField, got {error:?}");
        };
        assert_eq!(field, "parms");
        assert_eq!(&code[span.range()], "{ name: \"nginx.service\" }");
        assert_eq!(error.span(), Some(span.clone()));
        assert!(error.to_string().contains("\"parms\""), "{error}");
    }

    #[test]
    fn an_on_change_entry_keeps_its_own_error_for_each_field_of_a_plan_item() {
        for field in ["id", "requires", "required_by"] {
            let code = format!(
                "module: \"@resource/file\"\nid: \"conf\"\non_change:\n  - module: \"@operation/systemd\"\n    {field}: \"a\"\n"
            );
            let error = PlanItem::from_rimu(item_value(&code).into_inner())
                .expect_err("an on_change entry cannot declare a plan item's own field");
            let kept = match field {
                "id" => matches!(error, IntoPlanItemError::InlineOperationHasId { .. }),
                "requires" => matches!(error, IntoPlanItemError::InlineOperationHasRequires { .. }),
                _ => matches!(
                    error,
                    IntoPlanItemError::InlineOperationHasRequiredBy { .. }
                ),
            };
            assert!(kept, "{field}: {error:?}");
        }
    }

    #[test]
    fn an_item_with_no_id_is_an_error_with_no_span_of_its_own() {
        let code = "module: \"@resource/apt\"\nparams: { package: \"nvim\" }\n";
        let error = PlanItem::from_rimu(item_value(code).into_inner())
            .expect_err("every plan item declares an id");
        assert!(matches!(error, IntoPlanItemError::IdMissing), "{error:?}");
        // The item's own span places it, as the caller holds it.
        assert_eq!(error.span(), None);
        assert!(error.to_string().contains("\"id\""), "{error}");
    }

    #[test]
    fn an_id_the_rule_refuses_is_an_error_at_the_id_s_place() {
        let code = "module: \"@resource/apt\"\nid: \"web/conf\"\n";
        let error =
            PlanItem::from_rimu(item_value(code).into_inner()).expect_err("an id holds no `/`");
        let IntoPlanItemError::IdRefused {
            error: refused,
            span,
        } = &error
        else {
            panic!("expected IdRefused, got {error:?}");
        };
        assert_eq!(refused, &ItemIdError::Character { found: '/' });
        assert_eq!(&code[span.range()], "\"web/conf\"");
        assert_eq!(error.span(), Some(span.clone()));
        assert!(error.to_string().contains("'/'"), "{error}");
    }

    #[test]
    fn a_requires_or_required_by_entry_that_is_no_id_is_an_error_at_the_entry_s_place() {
        let no_space = ItemIdError::Character { found: ' ' };
        for field in ["requires", "required_by"] {
            let code =
                format!("module: \"@resource/apt\"\nid: \"web\"\n{field}: [\"a\", \"b c\"]\n");
            let error = PlanItem::from_rimu(item_value(&code).into_inner())
                .expect_err("an id holds no space");
            let span = match &error {
                IntoPlanItemError::RequiresItemRefused { error, item_span }
                    if field == "requires" =>
                {
                    assert_eq!(error, &RequirementError::Id(no_space.clone()));
                    item_span
                }
                IntoPlanItemError::RequiredByItemRefused { error, item_span }
                    if field == "required_by" =>
                {
                    assert_eq!(error, &no_space);
                    item_span
                }
                other => panic!("{field}: expected its own refusal, got {other:?}"),
            };
            assert_eq!(&code[span.range()], "\"b c\"");
            assert_eq!(error.span(), Some(span.clone()));
        }
    }

    #[test]
    fn a_requires_or_required_by_entry_with_a_capital_or_an_underscore_is_refused_at_its_place() {
        for (entry, refused) in [
            ("Firewall", ItemIdError::Start { found: 'F' }),
            ("state_dir", ItemIdError::Character { found: '_' }),
        ] {
            for field in ["requires", "required_by"] {
                let code = format!(
                    "module: \"@resource/apt\"\nid: \"web\"\n{field}: [\"a\", \"{entry}\"]\n"
                );
                let error = PlanItem::from_rimu(item_value(&code).into_inner())
                    .expect_err("an id holds no capital and no `_`");
                let span = match &error {
                    IntoPlanItemError::RequiresItemRefused { error, item_span }
                        if field == "requires" =>
                    {
                        assert_eq!(error, &RequirementError::Id(refused.clone()));
                        item_span
                    }
                    IntoPlanItemError::RequiredByItemRefused { error, item_span }
                        if field == "required_by" =>
                    {
                        assert_eq!(error, &refused);
                        item_span
                    }
                    other => panic!("{field}: expected its own refusal, got {other:?}"),
                };
                assert_eq!(&code[span.range()], format!("\"{entry}\""));
                assert_eq!(error.span(), Some(span.clone()));
            }
        }
    }

    #[test]
    fn a_requires_entry_with_a_colon_reads_as_a_key_and_one_with_none_as_an_id() {
        let code = "module: \"@resource/apt\"\nid: \"web\"\nrequires: [\"firewall\", \"apt:curl\", \"file.mode:/etc/a:b\"]\n";
        let item = PlanItem::from_rimu(item_value(code).into_inner())
            .expect("each entry is an id or a key");

        let entries: Vec<Requirement> =
            item.requires.into_iter().map(Spanned::into_inner).collect();
        let key = |key: &str| Requirement::Key(key.parse().expect("the test's key is one"));
        assert_eq!(
            entries,
            [
                Requirement::Sibling(ItemId::new("firewall").expect("an id")),
                key("apt:curl"),
                // A key's name is everything after its first `:`.
                key("file.mode:/etc/a:b"),
            ]
        );
    }

    /// `Apt:curl` holds a `:`, so it is read as a key, and is none.
    /// `web/conf` holds none, so it is read as an `id`, and is none: an
    /// entry that reads as a path names nothing.
    #[test]
    fn a_requires_entry_that_is_neither_a_key_nor_an_id_is_an_error_at_the_entry_s_place() {
        for (entry, says) in [
            ("Apt:curl", "read as a key: invalid key \"Apt:curl\""),
            ("web/conf", "read as an id: an id holds only"),
        ] {
            let code = format!("module: \"@resource/apt\"\nid: \"web\"\nrequires: [\"{entry}\"]\n");
            let error = PlanItem::from_rimu(item_value(&code).into_inner())
                .expect_err("the entry is no key and no id");
            let IntoPlanItemError::RequiresItemRefused { item_span, .. } = &error else {
                panic!("{entry}: expected RequiresItemRefused, got {error:?}");
            };
            assert_eq!(&code[item_span.range()], format!("\"{entry}\""));
            assert_eq!(error.span(), Some(item_span.clone()));
            assert!(error.to_string().contains(says), "{error}");
        }
    }

    #[test]
    fn a_required_by_entry_names_an_id_alone_so_a_key_there_is_refused() {
        let code = "module: \"@resource/apt\"\nid: \"web\"\nrequired_by: [\"apt:curl\"]\n";
        let error = PlanItem::from_rimu(item_value(code).into_inner())
            .expect_err("`required_by` takes no key");
        let IntoPlanItemError::RequiredByItemRefused { error, item_span } = &error else {
            panic!("expected RequiredByItemRefused, got {error:?}");
        };
        assert_eq!(error, &ItemIdError::Character { found: ':' });
        assert_eq!(&code[item_span.range()], "\"apt:curl\"");
    }

    #[test]
    fn a_misspelled_module_is_named_rather_than_reported_missing() {
        let code = "modul: \"@resource/apt\"\n";
        let error = PlanItem::from_rimu(item_value(code).into_inner())
            .expect_err("`modul` is no field of a plan item");
        assert!(
            matches!(&error, IntoPlanItemError::UnknownField { field, .. } if field == "modul"),
            "{error:?}"
        );
    }

    #[test]
    fn an_item_with_every_known_field_parses() {
        let code = r#"
module: "@resource/file"
id: "nginx-conf"
params: { path: "/etc/nginx/nginx.conf" }
requires: ["firewall"]
required_by: ["nginx"]
on_change:
  - module: "@operation/systemd"
    params: { name: "nginx.service", action: "reload" }
"#;
        let item = PlanItem::from_rimu(item_value(code).into_inner())
            .expect("every field here is one lusid knows");
        assert_eq!(item.module.inner(), "@resource/file");
        assert_eq!(item.id.inner().as_str(), "nginx-conf");
        assert!(item.params.is_some());
        assert_eq!(item.requires.len(), 1);
        assert_eq!(item.required_by.len(), 1);
        assert_eq!(item.on_change.len(), 1);
        assert!(item.on_change[0].inner().params.is_some());
    }
}
