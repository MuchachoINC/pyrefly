/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use pyrefly_python::ast::Ast;
use pyrefly_python::docstring::DocRanges;
use pyrefly_python::dunder;
use pyrefly_python::module_name::ModuleName;
use pyrefly_python::module_path::ModuleStyle;
use pyrefly_python::short_identifier::ShortIdentifier;
use pyrefly_python::symbol_kind::SymbolKind;
use pyrefly_python::sys_info::SysInfo;
use pyrefly_types::function::Deprecation;
use pyrefly_types::globals::ImplicitGlobal;
use pyrefly_util::visit::Visit;
use ruff_python_ast::Comprehension;
use ruff_python_ast::ExceptHandler;
use ruff_python_ast::Expr;
use ruff_python_ast::ExprAttribute;
use ruff_python_ast::ExprBinOp;
use ruff_python_ast::ExprCall;
use ruff_python_ast::ExprContext;
use ruff_python_ast::ExprDictComp;
use ruff_python_ast::ExprGenerator;
use ruff_python_ast::ExprLambda;
use ruff_python_ast::ExprListComp;
use ruff_python_ast::ExprName;
use ruff_python_ast::ExprSetComp;
use ruff_python_ast::ExprStarred;
use ruff_python_ast::Identifier;
use ruff_python_ast::Operator;
use ruff_python_ast::Parameters;
use ruff_python_ast::Pattern;
use ruff_python_ast::Stmt;
use ruff_python_ast::StmtClassDef;
use ruff_python_ast::StmtExpr;
use ruff_python_ast::StmtFunctionDef;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;
use ruff_text_size::TextRange;
use starlark_map::small_map::Entry;
use starlark_map::small_map::SmallMap;
use starlark_map::small_set::SmallSet;

use crate::binding::scope::is_constant_name;
use crate::binding::stmt::SpecialImportForm;
use crate::binding::stmt::is_special_import_function;
use crate::binding::stmt::special_import_form;
use crate::binding::stmt::special_import_module;
use crate::export::deprecation::parse_deprecation;
use crate::export::doc_ranges::class_doc_ranges;
use crate::export::doc_ranges::function_doc_ranges;
use crate::export::special::SpecialExport;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum MutableCaptureKind {
    /// Mutable capture coming from a `global` statement
    Global,
    /// Mutable capture coming from a `nonlocal` statement
    Nonlocal,
}

/// How a name is defined. If a name is defined outside of this
/// module, we additionally store the module we got it from.
///
/// This type is ordered - if there are multiple statements defining
/// the name, then the minimal style is the one we track.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum DefinitionStyle {
    /// A name defined by a mutable capture. In valid code, the current scope
    /// must be nested in some enclosing scope that defines the name.
    MutableCapture(MutableCaptureKind),
    /// An annotated definition or declaration, e.g. `x: int = 1` or `x: int`
    Annotated(SymbolKind, ShortIdentifier),
    /// An unannotated definition in this module, e.g. `x = 1` or `def x(): ...`
    Unannotated(SymbolKind),
    /// Defined as an implicit global like `__name__`.
    ImplicitGlobal,
    /// Imported with an alias, e.g. `from x import y as z`
    /// Name is the previous name before the alias
    ImportAs(ModuleName, Name),
    /// Imported directly with an alias, e.g. `import x.y as z` (which adds `z` for `x.y`)
    ImportModuleAs(ModuleName),
    /// Imported with an alias, where the alias is identical, e.g. `from x import y as y`
    ImportAsEq(ModuleName),
    /// Imported from another module, e.g. `from x import y`
    Import(ModuleName),
    /// Imported directly, e.g. `import x` or `import x.y` (both of which add `x`)
    ImportModule(ModuleName),
    /// A relative import that does not exist: we do `....` more than we have depth
    ImportInvalidRelative,
    /// A statement like `del x` defines `x` in the current scope, even if `x` has no
    /// other definition.
    Delete,
}

impl DefinitionStyle {
    /// Returns true if this definition style represents an import from another module.
    pub(crate) fn is_import(&self) -> bool {
        matches!(
            self,
            DefinitionStyle::ImportAs(..)
                | DefinitionStyle::ImportModuleAs(..)
                | DefinitionStyle::ImportAsEq(..)
                | DefinitionStyle::Import(..)
                | DefinitionStyle::ImportModule(..)
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Definition {
    /// If the definition occurs multiple times, the lowest `DefinitionStyle` is used (e.g. prefer `Local`).
    pub(crate) style: DefinitionStyle,
    /// A location where the name is defined. Always matches the source of `self.style`.
    pub(crate) range: TextRange,
    /// Does this definition require an `Anywhere` binding at binding time? Typically yes if there
    /// are multiple definitions, but mutable captures and `del` both require special handling.
    pub(crate) needs_anywhere: bool,
    /// The documentation of a class or function definition.
    pub(crate) doc_ranges: DocRanges,
    /// The range of the textually first site that defines this name. Unlike `range`, which follows
    /// the preferred style, this does not depend on the kinds of the definitions.
    pub(crate) first_range: TextRange,
    /// The range of the textually last site that assigns or rebinds this name, including an
    /// `import foo.bar` that rebinds an alias bound by `import foo as <alias>`. When there is
    /// only one definition, this equals `range`. Used to determine if a variable is
    /// reassigned after a given point (e.g. after a nested function definition).
    pub(crate) last_range: TextRange,
    /// True while every definition site is inside an `if __name__ == "__main__":` body.
    /// Such names resolve in-module but are not importable, so the export surface excludes them.
    pub(crate) main_guard_only: bool,
    /// Whether the definition sites bind a value to the name.
    pub(crate) sites: DefinitionSites,
}

/// Whether a name's definition sites bind a value to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DefinitionSites {
    /// No site binds a value: each one declares the name (`global`, `nonlocal`, or a bare
    /// `x: int`) or deletes it.
    NoValue,
    /// Some site binds a value by assigning or importing the name.
    SomeValue,
    /// Every site is a `def` or `class` statement. This is purely syntactic: a decorated `def`
    /// (e.g. `@property`) counts, but a method- or class-like assignment such as
    /// `f = staticmethod(g)`, `f = lambda self: 1`, or `Color = Enum("Color", "A B")` does not.
    /// Telling such assignments apart from data attributes would need type information, so the
    /// syntactic rule is much simpler and stays predictable.
    OnlyDefOrClass,
}

impl DefinitionSites {
    /// Classifies a single site by its style. A bare annotation has the same style as an
    /// annotated assignment, so its caller classifies it instead. Implicit globals are injected
    /// module-level, not defined here.
    fn of_style(style: &DefinitionStyle) -> Self {
        match style {
            DefinitionStyle::Unannotated(SymbolKind::Function | SymbolKind::Class) => {
                Self::OnlyDefOrClass
            }
            DefinitionStyle::Annotated(..)
            | DefinitionStyle::Unannotated(..)
            | DefinitionStyle::ImportAs(..)
            | DefinitionStyle::ImportModuleAs(..)
            | DefinitionStyle::ImportAsEq(..)
            | DefinitionStyle::Import(..)
            | DefinitionStyle::ImportModule(..) => Self::SomeValue,
            DefinitionStyle::MutableCapture(..)
            | DefinitionStyle::ImplicitGlobal
            | DefinitionStyle::ImportInvalidRelative
            | DefinitionStyle::Delete => Self::NoValue,
        }
    }

    /// Combines the sites of two definitions of the same name.
    pub(crate) fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::OnlyDefOrClass, Self::OnlyDefOrClass) => Self::OnlyDefOrClass,
            (Self::NoValue, Self::NoValue) => Self::NoValue,
            _ => Self::SomeValue,
        }
    }

    pub(crate) fn binds_value(self) -> bool {
        self != Self::NoValue
    }
}

impl Definition {
    pub(crate) fn annotation(&self) -> Option<ShortIdentifier> {
        match &self.style {
            DefinitionStyle::Annotated(_, ann) => Some(*ann),
            _ => None,
        }
    }

    fn merge(
        &mut self,
        other: DefinitionStyle,
        range: TextRange,
        in_main_guard: bool,
        sites: DefinitionSites,
    ) {
        self.main_guard_only &= in_main_guard;
        self.sites = self.sites.merge(sites);
        // To ensure binding code cannot produce invalid lookups, we ensure that
        // `self.style` and `self.range` always match.
        if other < self.style {
            self.style = other;
            self.range = range;
        }
        // Track the textually first and last definition sites.
        if range.start() < self.first_range.start() {
            self.first_range = range;
        }
        if range.start() > self.last_range.start() {
            self.last_range = range;
        }
        // If we've merged a Definition, then there are multiple definition sites.
        //
        // We want an Anywhere at bindings time unless either:
        // - it is defined only by `del` statements (in which case we have to
        //   avoid `Anywhere` because no one will ever actually populate it - this
        //   is an implementation detail but can lead to panics if mis-handled).
        // - this is a mutable capture (in which case it's not actually owned
        //   by the current scope)
        self.needs_anywhere = match &self.style {
            DefinitionStyle::MutableCapture(..) | DefinitionStyle::Delete => false,
            _ => true,
        };
    }
}

/// A walk of a module for `Definitions::nested_globals`.
struct NestedGlobals {
    module_name: ModuleName,
    is_init: bool,
    sys_info: SysInfo,
    /// The names that a function or class body declares `global` and binds, with the range of the
    /// first such declaration, and whether only one body binds the name.
    found: SmallMap<Name, (TextRange, bool)>,
}

impl NestedGlobals {
    /// Walk the statements of a body, and return whether they include a `global` statement of the
    /// body's own. A `global` statement applies wherever it is in the body, but a definition in a
    /// suite that this configuration rules out never runs, as for the binder: `live` says whether
    /// the statements can run.
    fn body(&mut self, body: &[Stmt], live: bool) -> bool {
        body.iter()
            .fold(false, |has_global, stmt| self.stmt(stmt, live) | has_global)
    }

    fn stmt(&mut self, stmt: &Stmt, live: bool) -> bool {
        match stmt {
            Stmt::Global(_) => true,
            Stmt::FunctionDef(x) => {
                if live {
                    self.scope(&x.body);
                }
                false
            }
            Stmt::ClassDef(x) => {
                if live {
                    self.scope(&x.body);
                }
                false
            }
            Stmt::If(x) => {
                let sys_info = self.sys_info;
                let mut live_branches = sys_info
                    .pruned_if_branches(x)
                    .map(|(range, ..)| range)
                    .peekable();
                Ast::if_branches(x).fold(false, |has_global, (range, _, body)| {
                    let live = live && live_branches.next_if_eq(&range).is_some();
                    self.body(body, live) | has_global
                })
            }
            Stmt::For(x) => self.body(&x.body, live) | self.body(&x.orelse, live),
            Stmt::While(x) => {
                let live_body = live && self.sys_info.evaluate_bool(&x.test) != Some(false);
                self.body(&x.body, live_body) | self.body(&x.orelse, live)
            }
            Stmt::With(x) => self.body(&x.body, live),
            Stmt::Try(x) => {
                let handlers = x.handlers.iter().fold(false, |has_global, handler| {
                    let ExceptHandler::ExceptHandler(handler) = handler;
                    self.body(&handler.body, live) | has_global
                });
                self.body(&x.body, live)
                    | handlers
                    | self.body(&x.orelse, live)
                    | self.body(&x.finalbody, live)
            }
            Stmt::Match(x) => x.cases.iter().fold(false, |has_global, case| {
                self.body(&case.body, live) | has_global
            }),
            // The other statements contain no statements.
            _ => false,
        }
    }

    /// Walk the body of a function or a class, and record the names it declares `global` and binds.
    fn scope(&mut self, body: &[Stmt]) {
        if !self.body(body, true) {
            return;
        }
        let definitions =
            Definitions::new(body, self.module_name, self.is_init, false, self.sys_info);
        for (name, definition) in definitions.definitions {
            if matches!(
                definition.style,
                DefinitionStyle::MutableCapture(MutableCaptureKind::Global)
            ) && definition.sites.binds_value()
            {
                match self.found.entry(name) {
                    Entry::Vacant(e) => {
                        e.insert((definition.range, true));
                    }
                    Entry::Occupied(mut e) => e.get_mut().1 = false,
                }
            }
        }
    }
}

/// What the export step records about a name marked `Final`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FinalName {
    /// The assigned value, if it is a string literal (e.g. `X: Final = "x"`), used to resolve
    /// Final variable references in synthesized class field names.
    pub(crate) string_value: Option<String>,
    /// Whether the name's type is declared rather than inferred: `Final[T]` gives the type, and
    /// a bare `Final` assigned a literal has the literal's type.
    pub(crate) has_declared_type: bool,
}

/// What the suites the configuration rules out in a function body bind.
#[derive(Debug, Clone, Default)]
pub(crate) struct RuledOutNames {
    /// The names that these suites define, other than by a `global` or `nonlocal` declaration,
    /// each with the range of a definition, unless a suite that runs at runtime (see
    /// `runtime_names`) defines them too. Python decides a function's locals from every binding in
    /// its body, so such a name is local in a function even if nothing reachable binds it, unless
    /// the function declares it.
    pub(crate) unreachable_names: SmallMap<Name, TextRange>,
    /// The names that the suites a test reading `TYPE_CHECKING` rules out define, other than by a
    /// `global` or `nonlocal` declaration, each with the range of a definition. Such a suite runs
    /// at runtime unless a suite enclosing it never runs.
    runtime_names: SmallMap<Name, TextRange>,
}

/// Find the definitions available in a scope. Does not traverse inside classes/functions,
/// since they are separate scopes.
#[derive(Debug, Clone, Default)]
pub(crate) struct Definitions {
    /// All the names defined in this scope, including mutable captures
    /// (`global` and `nonlocal` declarations)
    pub(crate) definitions: SmallMap<Name, Definition>,
    /// All the modules that are imported with `from x import *`.
    pub(crate) import_all: SmallMap<ModuleName, TextRange>,
    /// The `__all__` variable contents.
    pub(crate) dunder_all: DunderAll,
    /// If the containing module `foo` is a __init__ file, then this is the set of submodules
    /// that are guaranteed to be imported under `foo` when `foo` is itself imported in downstream
    /// files.
    pub(crate) implicitly_imported_submodules: SmallSet<Name>,
    /// Deprecated names that are defined in this module.
    pub(crate) deprecated: SmallMap<Name, Deprecation>,
    /// Names that are marked `Final`.
    pub(crate) final_names: SmallMap<Name, FinalName>,
    /// Names with a definition inside an `if` whose tests depend on the environment, which
    /// another configuration would replace with another definition or none.
    pub(crate) environment_names: SmallSet<Name>,
    /// Modules imported with `from ... import *` inside an `if` whose tests depend on the
    /// environment, so that every name they bring in is chosen by the environment.
    pub(crate) environment_import_all: SmallSet<ModuleName>,
    /// What the suites this configuration rules out bind, collected only for a function body that
    /// runs, and only if it has such a suite.
    pub(crate) ruled_out: Option<Box<RuledOutNames>>,
    /// Special exports defined in this module
    pub(crate) special_exports: SmallMap<Name, SpecialExport>,
    /// Names read by a function or method body, in first-read order. Other scans
    /// have no implicit captures to compute and leave this set empty.
    pub(crate) name_reads: SmallSet<Name>,
    /// The last outermost statement containing a finally suite or an eager class scope.
    /// Nested function scopes are excluded.
    pub(crate) last_finally_or_class: Option<TextRange>,
}

/// Whether `__all__` was explicitly defined by the user or synthesized from module definitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum DunderAllKind {
    /// `__all__` was synthesized from module definitions
    #[default]
    Inferred,
    /// `__all__` was explicitly defined by the user
    Specified,
    /// `__all__` was explicitly defined but could not be statically analyzed.
    /// The range points to the RHS of the assignment, for diagnostics.
    Unresolvable(TextRange),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum DunderAllEntry {
    /// The optional content range excludes the delimiters of a single string literal.
    Name(TextRange, Name, Option<TextRange>),
    Module(TextRange, ModuleName),
    // We have to have this explicitly, as you might remove something in a Module
    Remove(TextRange, Name, Option<TextRange>),
}

/// The `__all__` variable contents with tracking of whether it was user-specified.
#[derive(Debug, Clone, Default)]
pub(crate) struct DunderAll {
    pub(crate) kind: DunderAllKind,
    pub(crate) entries: Vec<DunderAllEntry>,
}

impl DunderAllEntry {
    fn is_all(x: &Expr) -> bool {
        matches!(x, Expr::Name(ExprName { id, .. }) if id == &dunder::ALL)
    }

    /// Try to statically resolve the RHS of an `__all__` assignment.
    /// Returns `None` if the expression cannot be analyzed (e.g. a function call,
    /// variable reference, or comprehension). Returns `Some(entries)` on success,
    /// including `Some(vec![])` for legitimately empty containers like `[]` or `()`.
    fn as_list(x: &Expr) -> Option<Vec<Self>> {
        match x {
            Expr::List(x) => Self::as_elts_all(&x.elts),
            Expr::Tuple(x) => Self::as_elts_all(&x.elts),
            Expr::Attribute(ExprAttribute { value, attr, .. })
                if let Expr::Name(name) = &**value
                    && attr.id == dunder::ALL =>
            {
                Some(vec![DunderAllEntry::Module(
                    name.range,
                    ModuleName::from_name(&name.id),
                )])
            }
            Expr::BinOp(ExprBinOp {
                left,
                op: Operator::Add,
                right,
                ..
            }) => {
                let mut result = Self::as_list(left)?;
                result.extend(Self::as_list(right)?);
                Some(result)
            }
            _ => None,
        }
    }

    /// Handle a single element inside a list/tuple literal in `__all__`.
    /// For starred expressions like `*foo.__all__`, delegates to `as_list` to
    /// recursively resolve the unpacked value. For everything else, tries
    /// `as_item` (which handles string literals).
    fn as_elts(x: &Expr) -> Option<Vec<Self>> {
        match x {
            Expr::Starred(ExprStarred { value, .. }) => Self::as_list(value),
            _ => Self::as_item(x).map(|item| vec![item]),
        }
    }

    /// Try to resolve all elements of a list/tuple. Returns `None` if any
    /// element is unresolvable.
    fn as_elts_all(elts: &[Expr]) -> Option<Vec<Self>> {
        let mut result = Vec::new();
        for elt in elts {
            result.extend(Self::as_elts(elt)?);
        }
        Some(result)
    }

    fn as_item(x: &Expr) -> Option<Self> {
        match x {
            Expr::StringLiteral(x) => Some(DunderAllEntry::Name(
                x.range,
                Name::new(x.value.to_str()),
                x.as_single_part_string().map(|part| part.content_range()),
            )),
            _ => None,
        }
    }
}

/// Which results the caller of the definitions walk needs.
#[derive(Clone, Copy, Default)]
struct Scan {
    /// `global` does nothing at module level.
    is_module_scope: bool,
    /// Only executable function bodies need the locals of unreachable suites.
    collects_unreachable_names: bool,
    /// Only functions and methods seed implicit captures.
    collects_reads: bool,
}

struct DefinitionsBuilder {
    module_name: ModuleName,
    is_init: bool,
    scan: Scan,
    sys_info: SysInfo,
    inner: Definitions,
    in_main_guard: bool,
    /// Whether we are inside an `if` with a test that depends on the environment, such as
    /// `sys.platform`, so the definitions here hold for this configuration only.
    in_environment_branch: bool,
    /// Top-level modules with an `import foo.bar` in this scope, with the range of the last one.
    submodule_import_roots: SmallMap<Name, TextRange>,
    /// Names bound by `import foo as <alias>` in this scope, keyed by `foo`.
    module_aliases: SmallMap<Name, Vec<Name>>,
}

/// Whether `test` reads `TYPE_CHECKING`, which is true when type checking but false at runtime, so
/// a suite that it rules out may still run.
fn reads_type_checking(test: &Expr) -> bool {
    match test {
        Expr::Name(name) => SysInfo::is_type_checking_constant_name(name.id()),
        Expr::Attribute(x) if SysInfo::is_type_checking_constant_name(x.attr.as_str()) => true,
        _ => {
            let mut reads = false;
            test.recurse(&mut |x| reads |= reads_type_checking(x));
            reads
        }
    }
}

fn is_private_name(name: &Name) -> bool {
    // Names starting with underscore are private, except for a single underscore `_`
    // which is commonly used as an alias for gettext.
    name.starts_with('_') && name.as_str() != "_"
}

fn implicitly_imported_submodule(
    importing_module_name: ModuleName,
    imported_module_name: ModuleName,
) -> Option<Name> {
    imported_module_name
        .components()
        .strip_prefix(importing_module_name.components().as_slice())
        .and_then(|components| components.first())
        .cloned()
}

/// Check if an annotation refers to `Final` or `Final[T]`,
/// handling both bare names and qualified forms like `typing.Final`.
pub(crate) fn is_final_annotation(annotation: &Expr) -> bool {
    let target = match annotation {
        Expr::Subscript(sub) => &*sub.value,
        other => other,
    };
    SpecialExport::from_syntax(target) == Some(SpecialExport::Final)
}

/// The symbol kind of a name that an assignment binds, matching `Binding::symbol_kind` for the
/// binding that the binding step creates for the same assignment.
fn assignment_symbol_kind(name: &Name, value: Option<&Expr>, is_final: bool) -> SymbolKind {
    match value {
        _ if is_final => SymbolKind::Constant,
        Some(Expr::Call(call))
            if matches!(
                SpecialExport::from_syntax(&call.func),
                Some(
                    SpecialExport::TypeVar
                        | SpecialExport::IntVar
                        | SpecialExport::ParamSpec
                        | SpecialExport::TypeVarTuple
                )
            ) =>
        {
            SymbolKind::TypeParameter
        }
        Some(_) if is_constant_name(name) => SymbolKind::Constant,
        _ => SymbolKind::Variable,
    }
}

impl Definitions {
    pub(crate) fn new(
        x: &[Stmt],
        module_name: ModuleName,
        is_init: bool,
        is_module_scope: bool,
        sys_info: SysInfo,
    ) -> Self {
        Self::build(
            x,
            module_name,
            is_init,
            Scan {
                is_module_scope,
                ..Scan::default()
            },
            sys_info,
        )
    }

    /// Collect implicit capture candidates even in stubs, which don't need `ruled_out`.
    pub(crate) fn new_function_body(
        x: &[Stmt],
        module_name: ModuleName,
        is_init: bool,
        collects_unreachable_names: bool,
        sys_info: SysInfo,
    ) -> Self {
        Self::build(
            x,
            module_name,
            is_init,
            Scan {
                is_module_scope: false,
                collects_unreachable_names,
                collects_reads: true,
            },
            sys_info,
        )
    }

    fn build(
        x: &[Stmt],
        module_name: ModuleName,
        is_init: bool,
        scan: Scan,
        sys_info: SysInfo,
    ) -> Self {
        let mut builder = DefinitionsBuilder {
            module_name,
            sys_info,
            is_init,
            scan,
            inner: Definitions::default(),
            in_main_guard: false,
            in_environment_branch: false,
            submodule_import_roots: SmallMap::new(),
            module_aliases: SmallMap::new(),
        };
        builder.stmts(x);
        // A suite that runs at runtime may bind a name that only a suite that never runs binds
        // too.
        if let Some(ruled_out) = &mut builder.inner.ruled_out {
            let RuledOutNames {
                unreachable_names,
                runtime_names,
            } = &mut **ruled_out;
            unreachable_names.retain(|name, _| !runtime_names.contains_key(name));
        }
        // An `import foo.bar` rebinds a name that is bound by `import foo as <alias>` at
        // that point in the same scope, so it is a definition site of the alias: reads from
        // an enclosed scope need an `Anywhere` to see the rebinding, and the import counts
        // as the alias's last definition site, as it already does for `foo` itself. A `global` or
        // `nonlocal` alias is owned by another scope and never has an `Anywhere` here.
        for (root, range) in &builder.submodule_import_roots {
            for alias in builder.module_aliases.get(root).into_iter().flatten() {
                if let Some(definition) = builder.inner.definitions.get_mut(alias)
                    && !matches!(definition.style, DefinitionStyle::MutableCapture(..))
                {
                    definition.needs_anywhere = true;
                    if range.start() > definition.last_range.start() {
                        definition.last_range = *range;
                    }
                }
            }
        }

        builder.inner
    }

    pub(crate) fn inject_implicit_globals(&mut self) {
        for global in ImplicitGlobal::implicit_globals(false) {
            self.definitions.insert(
                global.name().clone(),
                Definition {
                    range: TextRange::default(),
                    style: DefinitionStyle::ImplicitGlobal,
                    needs_anywhere: false,
                    doc_ranges: DocRanges::default(),
                    first_range: TextRange::default(),
                    last_range: TextRange::default(),
                    main_guard_only: false,
                    sites: DefinitionSites::NoValue,
                },
            );
        }
    }

    /// The names that a function or class body anywhere in the module `x` declares `global` and
    /// binds, with the range of the first such declaration of each, and whether only one body
    /// binds the name. Running that body binds the name in the module.
    pub(crate) fn nested_globals(
        x: &[Stmt],
        module_name: ModuleName,
        is_init: bool,
        sys_info: SysInfo,
    ) -> SmallMap<Name, (TextRange, bool)> {
        let mut walk = NestedGlobals {
            module_name,
            is_init,
            sys_info,
            found: SmallMap::new(),
        };
        walk.body(x, true);
        walk.found
    }

    /// Ensure that `dunder_all` is populated, synthesising it if `__all__` isn't present
    /// or if `__all__` is present but cannot be statically analyzed.
    pub(crate) fn ensure_dunder_all(&mut self, style: ModuleStyle) {
        // An `__all__` assigned only inside `if __name__ == "__main__":` never runs at
        // import time, so it must be treated as absent and the default synthesized instead.
        let all_main_guard_only = self
            .definitions
            .get(&dunder::ALL)
            .is_some_and(|def| def.main_guard_only);
        if self.definitions.contains_key(&dunder::ALL)
            && !matches!(self.dunder_all.kind, DunderAllKind::Unresolvable(_))
            && !all_main_guard_only
        {
            // Explicitly defined and resolvable, so don't redefine it
            return;
        }
        if all_main_guard_only {
            // Discard the guard-only entries so synthesis starts from a clean slate.
            self.dunder_all = DunderAll::default();
        }
        for (x, range) in self.import_all.iter() {
            self.dunder_all
                .entries
                .push(DunderAllEntry::Module(*range, *x));
        }
        for (name, def) in self.definitions.iter() {
            if !is_private_name(name)
                && !def.main_guard_only
                && (style == ModuleStyle::Executable
                    || matches!(
                        def.style,
                        DefinitionStyle::Annotated(..)
                            | DefinitionStyle::Unannotated(..)
                            | DefinitionStyle::ImportAsEq(_)
                    ))
            {
                self.dunder_all
                    .entries
                    .push(DunderAllEntry::Name(def.range, name.clone(), None));
            }
        }
    }

    /// Add these names to `dunder_all`, if they are defined in the module.
    pub(crate) fn extend_dunder_all(&mut self, extra: &[Name]) {
        for name in extra {
            if let Some(def) = self.definitions.get(name) {
                self.dunder_all
                    .entries
                    .push(DunderAllEntry::Name(def.range, name.clone(), None))
            }
        }
    }
}

impl DefinitionsBuilder {
    fn decorator_special_export(&self, expr: &Expr) -> Option<SpecialExport> {
        let (name, member) = match expr {
            Expr::Name(name) => (&name.id, None),
            Expr::Attribute(ExprAttribute { value, attr, .. })
                if let Expr::Name(base) = &**value =>
            {
                (&base.id, Some(&attr.id))
            }
            _ => return None,
        };
        let Some(def) = self.inner.definitions.get(name) else {
            return SpecialExport::from_syntax(expr);
        };
        let (module, exported_name) = match (&def.style, member) {
            (DefinitionStyle::Import(module) | DefinitionStyle::ImportAsEq(module), None) => {
                (*module, name)
            }
            (DefinitionStyle::ImportAs(module, original), None) => (*module, original),
            (DefinitionStyle::ImportModule(_), Some(member)) => {
                (ModuleName::from_name(name), member)
            }
            (DefinitionStyle::ImportModuleAs(module), Some(member)) => (*module, member),
            (DefinitionStyle::ImportAsEq(module), Some(member))
                if ModuleName::from_name(name) == *module =>
            {
                (*module, member)
            }
            _ => return None,
        };
        SpecialExport::new(exported_name).filter(|special| special.defined_in(module))
    }

    fn is_deprecated_decorator(&self, func: &Expr) -> bool {
        SpecialExport::from_syntax(func) == Some(SpecialExport::Deprecated)
            || self.decorator_special_export(func) == Some(SpecialExport::Deprecated)
    }

    fn stmts(&mut self, xs: &[Stmt]) {
        for x in xs {
            let previous = self.inner.last_finally_or_class;
            self.stmt(x);
            if self.inner.last_finally_or_class != previous {
                // Include the enclosing statement: loops can revisit an earlier cleanup.
                self.inner.last_finally_or_class = Some(x.range());
            }
        }
    }

    fn add_name_with_docs(
        &mut self,
        x: &Name,
        range: TextRange,
        style: DefinitionStyle,
        doc_ranges: DocRanges,
        sites: DefinitionSites,
    ) {
        if x.is_empty() {
            return;
        }
        let in_main_guard = self.in_main_guard;
        if self.in_environment_branch {
            self.inner.environment_names.insert(x.clone());
        }
        match self.inner.definitions.entry(x.clone()) {
            Entry::Occupied(mut e) => {
                e.get_mut().merge(style, range, in_main_guard, sites);
            }
            Entry::Vacant(e) => {
                e.insert(Definition {
                    range,
                    style,
                    needs_anywhere: false,
                    doc_ranges,
                    first_range: range,
                    last_range: range,
                    main_guard_only: in_main_guard,
                    sites,
                });
            }
        }
    }

    fn add_name(&mut self, x: &Name, range: TextRange, style: DefinitionStyle) {
        let sites = DefinitionSites::of_style(&style);
        self.add_name_with_sites(x, range, style, sites)
    }

    fn add_name_with_sites(
        &mut self,
        x: &Name,
        range: TextRange,
        style: DefinitionStyle,
        sites: DefinitionSites,
    ) {
        if self.scan.is_module_scope
            && matches!(
                style,
                DefinitionStyle::Annotated(..) | DefinitionStyle::Unannotated(..)
            )
            && let Some(special_export) = SpecialExport::new(x)
            && special_export.defined_in(self.module_name)
        {
            self.inner.special_exports.insert(x.clone(), special_export);
        }
        self.add_name_with_docs(x, range, style, DocRanges::default(), sites)
    }

    fn add_identifier(&mut self, x: &Identifier, style: DefinitionStyle) {
        self.add_name(&x.id, x.range, style);
    }

    fn add_identifier_with_docs(
        &mut self,
        x: &Identifier,
        style: DefinitionStyle,
        doc_ranges: impl FnOnce() -> DocRanges,
    ) {
        // Only module exports read documentation here. Class fields and function bindings
        // collect their own documentation when the binder reaches them.
        let doc_ranges = if self.scan.is_module_scope {
            doc_ranges()
        } else {
            DocRanges::default()
        };
        let sites = DefinitionSites::of_style(&style);
        self.add_name_with_docs(&x.id, x.range, style, doc_ranges, sites);
    }

    fn expr_lvalue(&mut self, x: &Expr) {
        let mut add_name = |x: &ExprName| {
            self.add_name(
                &x.id,
                x.range,
                DefinitionStyle::Unannotated(SymbolKind::Variable),
            )
        };
        Ast::expr_lvalue(x, &mut add_name);
        self.named_in_expr(x);
    }

    fn pattern(&mut self, x: &Pattern) {
        Ast::pattern_lvalue(x, &mut |x| {
            self.add_identifier(x, DefinitionStyle::Unannotated(SymbolKind::Variable))
        });
    }

    /// Resolve bare module names in `DunderAllEntry::Module` entries to their
    /// fully qualified names using import definitions in scope.
    ///
    /// When `as_list` sees `foo.__all__`, it creates `ModuleName::from_name("foo")`
    /// which is a bare unqualified name. If `foo` was imported via a relative import
    /// (e.g. `from . import foo`), the actual module is fully qualified (e.g. `pkg.foo`).
    /// This method resolves such bare names using the definitions already collected.
    fn resolve_module_entries(&self, entries: &mut [DunderAllEntry]) {
        for entry in entries.iter_mut() {
            if let DunderAllEntry::Module(_, module_name) = entry {
                let key = Name::new(module_name.as_str());
                if let Some(def) = self.inner.definitions.get(&key) {
                    match &def.style {
                        DefinitionStyle::Import(base) | DefinitionStyle::ImportAsEq(base) => {
                            *module_name = base.append(&key);
                        }
                        DefinitionStyle::ImportAs(base, original) => {
                            *module_name = base.append(original);
                        }
                        DefinitionStyle::ImportModuleAs(module) => {
                            *module_name = *module;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// Record what a suite that the configuration rules out defines, which the binder does not
    /// bind. `chosen_by_environment` says whether a test of the environment rules the suite out,
    /// so that another configuration may run it, and `runs_at_runtime` whether a test reading
    /// `TYPE_CHECKING` does, so that it may run at runtime.
    fn ruled_out_suite(
        &mut self,
        body: &[Stmt],
        chosen_by_environment: bool,
        runs_at_runtime: bool,
    ) {
        // At module scope, `global` does nothing, so only another configuration needs what the
        // suite defines.
        if self.scan.is_module_scope && !chosen_by_environment {
            return;
        }
        let skipped = Definitions::build(
            body,
            self.module_name,
            self.is_init,
            Scan {
                collects_reads: false,
                ..self.scan
            },
            self.sys_info,
        );
        // Python applies a `global` or `nonlocal` declaration to the whole body, even in a suite
        // that never runs, so the declarations of a function or class body include those of the
        // suites it rules out, which the binder makes when it skips them. The scan rules out
        // nested suites too, and its definitions include their declarations.
        let declares = |definition: &Definition| {
            matches!(definition.style, DefinitionStyle::MutableCapture(_))
        };
        if !self.scan.is_module_scope {
            for (name, definition) in &skipped.definitions {
                if declares(definition) {
                    self.add_name(name, definition.range, definition.style.clone());
                }
            }
        }
        // The scan records what nested suites define. A suite inside one that never runs never
        // runs either, whatever its test reads.
        if self.scan.collects_unreachable_names {
            let skipped_ruled_out = skipped.ruled_out.as_deref();
            let ruled_out = self.inner.ruled_out.get_or_insert_default();
            let defined = skipped
                .definitions
                .iter()
                .filter(|(_, definition)| !declares(definition))
                .map(|(name, definition)| (name, &definition.range))
                .chain(skipped_ruled_out.into_iter().flat_map(|x| &x.runtime_names));
            let names = if runs_at_runtime {
                &mut ruled_out.runtime_names
            } else {
                &mut ruled_out.unreachable_names
            };
            for (name, range) in defined {
                names.entry(name.clone()).or_insert(*range);
            }
            for (name, range) in skipped_ruled_out
                .into_iter()
                .flat_map(|x| &x.unreachable_names)
            {
                ruled_out
                    .unreachable_names
                    .entry(name.clone())
                    .or_insert(*range);
            }
        }
        if chosen_by_environment {
            self.inner.environment_names.extend(
                skipped
                    .definitions
                    .into_keys()
                    .chain(skipped.environment_names),
            );
            self.inner.environment_import_all.extend(
                skipped
                    .import_all
                    .into_keys()
                    .chain(skipped.environment_import_all),
            );
        }
    }

    fn stmt(&mut self, x: &Stmt) {
        match x {
            Stmt::Import(x) => {
                for a in &x.names {
                    let imported_module = ModuleName::from_name(&a.name.id);
                    if self.is_init
                        && let Some(submodule) =
                            implicitly_imported_submodule(self.module_name, imported_module)
                    {
                        self.inner.implicitly_imported_submodules.insert(submodule);
                    }
                    match &a.asname {
                        None => {
                            if imported_module.as_str().contains('.') {
                                self.submodule_import_roots
                                    .insert(imported_module.first_component(), a.name.range);
                            }
                            self.add_name(
                                &imported_module.first_component(),
                                a.name.range,
                                DefinitionStyle::ImportModule(imported_module),
                            )
                        }
                        Some(alias) => {
                            if !imported_module.as_str().contains('.') {
                                self.module_aliases
                                    .entry(imported_module.first_component())
                                    .or_default()
                                    .push(alias.id.clone());
                            }
                            self.add_identifier(
                                alias,
                                if alias.id == a.name.id {
                                    DefinitionStyle::ImportAsEq(imported_module)
                                } else {
                                    DefinitionStyle::ImportModuleAs(imported_module)
                                },
                            )
                        }
                    };
                }
            }
            Stmt::ImportFrom(x) => {
                let name = self.module_name.new_maybe_relative(
                    self.is_init,
                    x.level,
                    x.module.as_ref().map(|x| &x.id),
                );
                if self.is_init
                    && let Some(imported_module) = name
                    && let Some(submodule) =
                        implicitly_imported_submodule(self.module_name, imported_module)
                {
                    self.inner.implicitly_imported_submodules.insert(submodule);
                }
                for a in &x.names {
                    if &a.name == "*" {
                        if let Some(module) = name {
                            self.inner.import_all.insert(module, a.name.range);
                            if self.in_environment_branch {
                                self.inner.environment_import_all.insert(module);
                            }
                        }
                    } else {
                        let style = match name {
                            None => DefinitionStyle::ImportInvalidRelative,
                            Some(name) => {
                                if a.asname.as_ref().map(|x| &x.id) == Some(&a.name.id) {
                                    DefinitionStyle::ImportAsEq(name)
                                } else if a.asname.is_some() {
                                    DefinitionStyle::ImportAs(name, a.name.id.clone())
                                } else {
                                    DefinitionStyle::Import(name)
                                }
                            }
                        };
                        if matches!(&style, &DefinitionStyle::ImportAsEq(_))
                            && a.name.id == dunder::ALL
                            && let Some(module) = name
                        {
                            self.inner.dunder_all = DunderAll {
                                kind: DunderAllKind::Specified,
                                entries: vec![DunderAllEntry::Module(x.range, module)],
                            }
                        }
                        self.add_identifier(a.asname.as_ref().unwrap_or(&a.name), style);
                    }
                }
            }
            Stmt::ClassDef(
                class_def @ StmtClassDef {
                    name,
                    decorator_list,
                    type_params,
                    arguments,
                    ..
                },
            ) => {
                self.inner.last_finally_or_class = Some(x.range());
                let mut deprecated_decoration = None;
                for d in decorator_list {
                    self.named_in_expr(&d.expression);
                    if self.scan.is_module_scope && deprecated_decoration.is_none() {
                        deprecated_decoration = parse_deprecation(&d.expression, |func| {
                            self.is_deprecated_decorator(func)
                        });
                    }
                }
                // The bases and keywords of a class without type parameters are evaluated here,
                // before the class is defined.
                if type_params.is_none()
                    && let Some(arguments) = arguments
                {
                    for arg in &arguments.args {
                        self.named_in_expr(arg);
                    }
                    for keyword in &arguments.keywords {
                        self.named_in_expr(&keyword.value);
                    }
                }
                if let Some(decoration) = deprecated_decoration {
                    self.inner.deprecated.insert(name.id.clone(), decoration);
                }
                self.add_identifier_with_docs(
                    name,
                    DefinitionStyle::Unannotated(SymbolKind::Class),
                    || class_doc_ranges(class_def),
                );
            }
            Stmt::Nonlocal(x) => {
                for name in &x.names {
                    self.add_name(
                        &name.id,
                        name.range,
                        DefinitionStyle::MutableCapture(MutableCaptureKind::Nonlocal),
                    );
                }
            }
            // `global` does nothing at module scope. Recording it would hide the real definitions
            // of its names, because a mutable capture is the lowest style.
            Stmt::Global(_) if self.scan.is_module_scope => {}
            Stmt::Global(x) => {
                for name in &x.names {
                    self.add_name(
                        &name.id,
                        name.range,
                        DefinitionStyle::MutableCapture(MutableCaptureKind::Global),
                    );
                }
            }
            Stmt::Assign(x) => {
                self.named_in_expr(&x.value);
                match x.targets.as_slice() {
                    [Expr::Name(name)] => self.add_name(
                        &name.id,
                        name.range,
                        DefinitionStyle::Unannotated(assignment_symbol_kind(
                            &name.id,
                            Some(&x.value),
                            false,
                        )),
                    ),
                    targets => targets.iter().for_each(|t| self.expr_lvalue(t)),
                }
                for t in &x.targets {
                    if DunderAllEntry::is_all(t) {
                        match DunderAllEntry::as_list(&x.value) {
                            Some(mut entries) => {
                                self.resolve_module_entries(&mut entries);
                                self.inner.dunder_all = DunderAll {
                                    kind: DunderAllKind::Specified,
                                    entries,
                                };
                            }
                            None => {
                                self.inner.dunder_all = DunderAll {
                                    kind: DunderAllKind::Unresolvable(x.value.range()),
                                    entries: Vec::new(),
                                };
                            }
                        }
                    }
                }
            }
            Stmt::AnnAssign(x) => {
                // The binder binds the annotation here, but it is not evaluated in a function, so
                // only the names it assigns count.
                self.expr::<false>(&x.annotation);
                if let Some(value) = &x.value {
                    self.named_in_expr(value);
                }
                if let Some(v) = &x.value
                    && DunderAllEntry::is_all(&x.target)
                {
                    match DunderAllEntry::as_list(v.as_ref()) {
                        Some(mut entries) => {
                            self.resolve_module_entries(&mut entries);
                            self.inner.dunder_all = DunderAll {
                                kind: DunderAllKind::Specified,
                                entries,
                            };
                        }
                        None => {
                            self.inner.dunder_all = DunderAll {
                                kind: DunderAllKind::Unresolvable(v.range()),
                                entries: Vec::new(),
                            };
                        }
                    }
                }
                let final_name = is_final_annotation(&x.annotation).then(|| FinalName {
                    string_value: match x.value.as_deref() {
                        Some(Expr::StringLiteral(s)) => Some(s.value.to_string()),
                        _ => None,
                    },
                    has_declared_type: matches!(*x.annotation, Expr::Subscript(_))
                        || matches!(
                            x.value.as_deref(),
                            Some(
                                Expr::BooleanLiteral(_)
                                    | Expr::NoneLiteral(_)
                                    | Expr::NumberLiteral(_)
                                    | Expr::StringLiteral(_)
                                    | Expr::BytesLiteral(_)
                            )
                        ),
                });
                match &*x.target {
                    Expr::Name(name) => {
                        self.add_name_with_sites(
                            &name.id,
                            name.range,
                            DefinitionStyle::Annotated(
                                assignment_symbol_kind(
                                    &name.id,
                                    x.value.as_deref(),
                                    final_name.is_some(),
                                ),
                                ShortIdentifier::expr_name(name),
                            ),
                            if x.value.is_some() {
                                DefinitionSites::SomeValue
                            } else {
                                DefinitionSites::NoValue
                            },
                        );
                        if let Some(final_name) = final_name {
                            self.inner.final_names.insert(name.id.clone(), final_name);
                        }
                    }
                    _ => self.expr_lvalue(&x.target),
                }
            }
            Stmt::AugAssign(x) => {
                self.named_in_expr(&x.target);
                self.named_in_expr(&x.value);
                if DunderAllEntry::is_all(&x.target) && x.op == Operator::Add {
                    match DunderAllEntry::as_list(&x.value) {
                        Some(mut entries) => {
                            self.resolve_module_entries(&mut entries);
                            self.inner.dunder_all.kind = DunderAllKind::Specified;
                            self.inner.dunder_all.entries.extend(entries);
                        }
                        None => {
                            self.inner.dunder_all = DunderAll {
                                kind: DunderAllKind::Unresolvable(x.value.range()),
                                entries: Vec::new(),
                            };
                        }
                    }
                }
                if let Expr::Name(name) = &*x.target {
                    self.add_name(
                        &name.id,
                        name.range,
                        DefinitionStyle::Unannotated(SymbolKind::Variable),
                    )
                }
            }
            Stmt::Delete(x) => {
                for target in &x.targets {
                    self.named_in_expr(target);
                    Ast::expr_lvalue(target, &mut |name| {
                        self.add_name(&name.id, name.range, DefinitionStyle::Delete)
                    });
                }
            }
            Stmt::Expr(StmtExpr { value, .. }) => {
                self.named_in_expr(value);
                // Handle special import function calls:
                //   import_thrift("path", "*") → from path import *
                //   import_thrift("path", "alias") → import path as alias
                //   import_thrift("path", ["A", "B"]) → from path import A, B
                if let Expr::Call(ExprCall {
                    func, arguments, ..
                }) = &**value
                    && let Expr::Name(func_name) = &**func
                    && is_special_import_function(&func_name.id)
                    && arguments.keywords.is_empty()
                    && !arguments.args.is_empty()
                    && let Expr::StringLiteral(path_lit) = &arguments.args[0]
                {
                    let m = special_import_module(path_lit.value.to_str());

                    match special_import_form(&arguments.args) {
                        SpecialImportForm::Wildcard => {
                            self.inner.import_all.insert(m, func_name.range);
                        }
                        SpecialImportForm::Alias(alias) => {
                            self.add_name(
                                &Name::new(alias),
                                func_name.range,
                                DefinitionStyle::Import(m),
                            );
                        }
                        SpecialImportForm::Symbols(symbols) => {
                            for (symbol, range) in symbols {
                                self.add_name(
                                    &Name::new(symbol),
                                    range,
                                    DefinitionStyle::Import(m),
                                );
                            }
                        }
                    }
                }
                if let Expr::Call(
                    ExprCall {
                        func, arguments, ..
                    },
                    ..,
                ) = &**value
                    && let Expr::Attribute(ExprAttribute { value, attr, .. }) = &**func
                    && DunderAllEntry::is_all(value)
                    && arguments.len() == 1
                    && arguments.keywords.is_empty()
                    && !self.in_main_guard
                {
                    if !matches!(self.inner.dunder_all.kind, DunderAllKind::Unresolvable(_)) {
                        self.inner.dunder_all.kind = DunderAllKind::Specified;
                    }
                    match attr.as_str() {
                        "extend" => match DunderAllEntry::as_list(&arguments.args[0]) {
                            Some(mut entries) => {
                                self.resolve_module_entries(&mut entries);
                                self.inner.dunder_all.entries.extend(entries);
                            }
                            None => {
                                self.inner.dunder_all.kind =
                                    DunderAllKind::Unresolvable(arguments.args[0].range());
                            }
                        },
                        "append" => match DunderAllEntry::as_item(&arguments.args[0]) {
                            Some(entry) => self.inner.dunder_all.entries.push(entry),
                            None => {
                                self.inner.dunder_all.kind =
                                    DunderAllKind::Unresolvable(arguments.args[0].range());
                            }
                        },
                        "remove" => {
                            if let Some(DunderAllEntry::Name(range, remove, content_range)) =
                                DunderAllEntry::as_item(&arguments.args[0])
                            {
                                self.inner.dunder_all.entries.push(DunderAllEntry::Remove(
                                    range,
                                    remove,
                                    content_range,
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Stmt::TypeAlias(x) => {
                // Note: We don't call named_in_expr here because named expressions
                // are not allowed inside type aliases (PEP 695). Type aliases create
                // their own scope, so any walrus operators would be scoped there anyway.
                if matches!(&*x.name, Expr::Name(_)) {
                    self.expr_lvalue(&x.name)
                }
            }
            Stmt::FunctionDef(
                func_def @ StmtFunctionDef {
                    name,
                    decorator_list,
                    parameters,
                    ..
                },
            ) => {
                let mut is_overload = false;
                let mut deprecated_decoration = None;
                for d in decorator_list {
                    self.named_in_expr(&d.expression);
                    if !self.scan.is_module_scope {
                        continue;
                    }
                    is_overload = is_overload
                        || self.decorator_special_export(&d.expression)
                            == Some(SpecialExport::Overload);
                    if deprecated_decoration.is_none() {
                        deprecated_decoration = parse_deprecation(&d.expression, |func| {
                            self.is_deprecated_decorator(func)
                        });
                    }
                }
                // If the function is not an overload and decorated with
                // `@deprecated`, we mark it as deprecated.
                if let Some(deprecated_decoration) = deprecated_decoration
                    && !is_overload
                {
                    self.inner
                        .deprecated
                        .insert(name.id.clone(), deprecated_decoration);
                }
                // The defaults are evaluated here, before the function is defined. A walrus in an
                // annotation assigns here only where annotations are evaluated eagerly, which this
                // pass does not know, and the binder adds such a name when it binds it.
                for default in parameter_defaults(parameters) {
                    self.named_in_expr(default);
                }
                self.add_identifier_with_docs(
                    name,
                    DefinitionStyle::Unannotated(SymbolKind::Function),
                    || function_doc_ranges(func_def),
                );
            }
            Stmt::For(x) => {
                self.named_in_expr(&x.iter);
                self.expr_lvalue(&x.target);
                self.stmts(&x.body);
                self.stmts(&x.orelse);
            }
            Stmt::With(x) => {
                for x in &x.items {
                    self.named_in_expr(&x.context_expr);
                    if let Some(target) = &x.optional_vars {
                        self.expr_lvalue(target);
                    }
                }
                self.stmts(&x.body);
            }
            Stmt::Match(x) => {
                self.named_in_expr(&x.subject);
                for x in &x.cases {
                    self.pattern(&x.pattern);
                    if let Some(guard) = &x.guard {
                        self.named_in_expr(guard);
                    }
                }
                for case in &x.cases {
                    self.stmts(&case.body);
                }
            }
            Stmt::Try(x) => {
                if !x.finalbody.is_empty() {
                    self.inner.last_finally_or_class = Some(x.range());
                }
                for x in &x.handlers {
                    match x {
                        ExceptHandler::ExceptHandler(x) => {
                            if let Some(type_) = &x.type_ {
                                self.named_in_expr(type_);
                            }
                            if let Some(name) = &x.name {
                                self.add_identifier(
                                    name,
                                    DefinitionStyle::Unannotated(SymbolKind::Variable),
                                );
                            }
                        }
                    }
                }
                self.stmts(&x.body);
                for ExceptHandler::ExceptHandler(handler) in &x.handlers {
                    self.stmts(&handler.body);
                }
                self.stmts(&x.orelse);
                self.stmts(&x.finalbody);
            }
            // A function body needs no export metadata. With no later clauses we can
            // decide the suite while visiting the test, without walking the branches again.
            Stmt::If(x) if self.scan.collects_reads && x.elif_else_clauses.is_empty() => {
                self.named_in_expr(&x.test);
                if self.sys_info.evaluate_bool(&x.test) == Some(false) {
                    self.ruled_out_suite(&x.body, false, reads_type_checking(&x.test));
                } else {
                    self.stmts(&x.body);
                }
            }
            Stmt::If(x) => {
                let sys_info = self.sys_info;
                // The binder binds each test up to the first one that this configuration makes
                // true, after which no clause is reached.
                for (_, test, _) in Ast::if_branches(x) {
                    let Some(test) = test else {
                        break;
                    };
                    self.named_in_expr(test);
                    if sys_info.evaluate_bool(test) == Some(true) {
                        break;
                    }
                }
                // Suites before the first test of the environment are chosen the same way under
                // every configuration, so only that test's suite and later ones are chosen by it.
                let environment_start = Ast::if_branches(x)
                    .find(|(_, test, _)| test.is_some_and(SysInfo::depends_on_sys_info))
                    .map(|(range, _, _)| range.start());
                let chosen_by_environment = |range: TextRange| {
                    environment_start.is_some_and(|start| range.start() >= start)
                };
                let outer_environment = self.in_environment_branch;
                let mut live = sys_info.pruned_if_branches(x).peekable();
                let mut skipped = Vec::new();
                for (range, _, body) in Ast::if_branches(x) {
                    let Some((_, test, _)) = live.next_if(|(r, ..)| *r == range) else {
                        // Process ruled-out declarations after all the reachable definitions.
                        skipped.push((range, body));
                        continue;
                    };
                    self.in_environment_branch = outer_environment || chosen_by_environment(range);
                    let outer = self.in_main_guard;
                    self.in_main_guard = outer || test.is_some_and(Ast::is_main_guard);
                    self.stmts(body);
                    self.in_main_guard = outer;
                }
                self.in_environment_branch = outer_environment;
                // Another configuration walks the suites this one rules out instead, so the names
                // they define or star-import are chosen by the environment too.
                for (range, body) in skipped {
                    // A suite that a test reading `TYPE_CHECKING` rules out may run at runtime,
                    // and so may every later one.
                    let runs_at_runtime = Ast::if_branches(x)
                        .take_while(|(earlier, _, _)| earlier.start() <= range.start())
                        .any(|(_, test, _)| test.is_some_and(reads_type_checking));
                    self.ruled_out_suite(body, chosen_by_environment(range), runs_at_runtime);
                }
            }
            Stmt::While(x) => {
                self.named_in_expr(&x.test);
                // The binder skips a body that the test rules out, as it does an `if` suite.
                if self.sys_info.evaluate_bool(&x.test) == Some(false) {
                    self.ruled_out_suite(
                        &x.body,
                        SysInfo::depends_on_sys_info(&x.test),
                        reads_type_checking(&x.test),
                    );
                } else {
                    self.stmts(&x.body);
                }
                self.stmts(&x.orelse);
            }
            Stmt::Assert(x) => {
                self.named_in_expr(&x.test);
                if let Some(msg) = &x.msg {
                    self.named_in_expr(msg);
                }
            }
            Stmt::Raise(x) => {
                if let Some(exc) = &x.exc {
                    self.named_in_expr(exc);
                }
                if let Some(c) = &x.cause {
                    self.named_in_expr(c);
                }
            }
            Stmt::Return(x) => {
                if let Some(value) = &x.value {
                    self.named_in_expr(value);
                }
            }
            Stmt::Pass(..) | Stmt::Break(..) | Stmt::Continue(..) | Stmt::IpyEscapeCommand(..) => {}
        }
    }

    /// Accumulate names defined by walrus operators in an expression,
    /// and collect all name reads for implicit capture analysis.
    fn named_in_expr(&mut self, x: &Expr) {
        if self.scan.collects_reads {
            self.expr::<true>(x);
        } else {
            self.expr::<false>(x);
        }
    }

    /// A walk that only needs definitions still visits expressions for walrus targets.
    /// Keep the common expression shapes on a direct recursive path, in `Visit` order.
    #[inline]
    fn expr<const READS: bool>(&mut self, mut x: &Expr) {
        while let Expr::Attribute(attr) = x {
            x = &attr.value;
        }
        match x {
            Expr::Name(name) => {
                if READS {
                    self.inner.name_reads.get_or_insert_owned(&name.id);
                }
            }
            Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NoneLiteral(_)
            | Expr::EllipsisLiteral(_) => {}
            _ => self.compound_expr::<READS>(x),
        }
    }

    fn compound_expr<const READS: bool>(&mut self, x: &Expr) {
        match x {
            Expr::Named(expr_named) => {
                self.expr_lvalue(&expr_named.target);
                self.expr::<READS>(&expr_named.value);
            }
            Expr::Call(x) => {
                self.expr::<READS>(&x.func);
                for arg in &x.arguments.args {
                    self.expr::<READS>(arg);
                }
                for keyword in &x.arguments.keywords {
                    self.expr::<READS>(&keyword.value);
                }
            }
            Expr::BinOp(x) => {
                self.expr::<READS>(&x.left);
                self.expr::<READS>(&x.right);
            }
            Expr::Subscript(x) => {
                self.expr::<READS>(&x.value);
                self.expr::<READS>(&x.slice);
            }
            // The binder skips a ternary branch that the environment rules out, so a
            // walrus in that branch has no binding and must not be defined.
            Expr::If(x) => {
                self.expr::<READS>(&x.test);
                let sys_info = self.sys_info;
                for branch in sys_info.pruned_ternary_branches(x) {
                    self.expr::<READS>(branch);
                }
            }
            // A lambda defines a separate scope: walrus operators inside it are scoped to the
            // lambda, and it reads the names it does not bind from this scope. Its defaults are
            // evaluated here, so a walrus in one of them assigns here.
            Expr::Lambda(lambda) => {
                for default in lambda_defaults(lambda) {
                    self.expr::<false>(default);
                }
                if READS {
                    self.nested_scope_reads(x, &SmallSet::new());
                }
            }
            // Per PEP 572, walrus operators inside comprehensions assign to the enclosing scope,
            // not the comprehension scope. A comprehension reads the names it does not bind from
            // this scope.
            Expr::SetComp(..) | Expr::DictComp(..) | Expr::ListComp(..) | Expr::Generator(..) => {
                x.recurse(&mut |x| self.expr::<false>(x));
                if READS {
                    self.nested_scope_reads(x, &SmallSet::new());
                }
            }
            _ => x.recurse(&mut |x| self.expr::<READS>(x)),
        }
    }

    /// Collect the names that `x`, inside a lambda or a comprehension, reads from this scope: the
    /// names it reads that are not in `bound`, the names that the lambdas and comprehensions
    /// around `x` bind.
    fn nested_scope_reads(&mut self, x: &Expr, bound: &SmallSet<Name>) {
        match x {
            Expr::Name(name) => {
                if name.ctx == ExprContext::Load && !bound.contains(&name.id) {
                    self.inner.name_reads.get_or_insert_owned(&name.id);
                }
            }
            Expr::Lambda(lambda) => {
                let mut inner = bound.clone();
                // Defaults are evaluated where the lambda is.
                for default in lambda_defaults(lambda) {
                    self.nested_scope_reads(default, bound);
                }
                if let Some(parameters) = &lambda.parameters {
                    inner.extend(parameters.iter().map(|param| param.name().id.clone()));
                }
                self.nested_scope_reads(&lambda.body, &inner);
            }
            Expr::ListComp(ExprListComp {
                elt, generators, ..
            })
            | Expr::SetComp(ExprSetComp {
                elt, generators, ..
            })
            | Expr::Generator(ExprGenerator {
                elt, generators, ..
            }) => self.comprehension_reads(generators, [Some(&**elt)], bound),
            Expr::DictComp(ExprDictComp {
                key,
                value,
                generators,
                ..
            }) => self.comprehension_reads(generators, [key.as_deref(), Some(&**value)], bound),
            _ => x.recurse(&mut |x| self.nested_scope_reads(x, bound)),
        }
    }

    /// Collect the names that a comprehension with `generators` and `elts` reads from this scope,
    /// as for `nested_scope_reads`. Its first iterator is evaluated where the comprehension is,
    /// and the rest of it after its targets are bound.
    fn comprehension_reads<'a>(
        &mut self,
        generators: &[Comprehension],
        elts: impl IntoIterator<Item = Option<&'a Expr>>,
        bound: &SmallSet<Name>,
    ) {
        let mut inner = bound.clone();
        for (i, generator) in generators.iter().enumerate() {
            self.nested_scope_reads(&generator.iter, if i == 0 { bound } else { &inner });
            Ast::expr_lvalue(&generator.target, &mut |name: &ExprName| {
                inner.insert(name.id.clone());
            });
            for test in &generator.ifs {
                self.nested_scope_reads(test, &inner);
            }
        }
        for elt in elts.into_iter().flatten() {
            self.nested_scope_reads(elt, &inner);
        }
    }
}

/// The default values of parameters, which are evaluated where the function or the lambda is.
fn parameter_defaults(parameters: &Parameters) -> impl Iterator<Item = &Expr> {
    parameters
        .iter_non_variadic_params()
        .filter_map(|param| param.default.as_deref())
}

/// The default values of a lambda's parameters.
fn lambda_defaults(lambda: &ExprLambda) -> impl Iterator<Item = &Expr> {
    lambda.parameters.iter().flat_map(|p| parameter_defaults(p))
}

#[cfg(test)]
mod tests {
    use pyrefly_util::prelude::SliceExt;
    use ruff_python_ast::PySourceType;

    use super::*;

    #[test]
    fn test_implicitly_imported_submodule() {
        assert_eq!(
            implicitly_imported_submodule(
                ModuleName::from_str("foo"),
                ModuleName::from_str("foo.bar.baz")
            ),
            Some(Name::new_static("bar"))
        );

        assert_eq!(
            implicitly_imported_submodule(ModuleName::from_str("foo"), ModuleName::from_str("foo")),
            None
        );

        assert_eq!(
            implicitly_imported_submodule(
                ModuleName::from_str("foo.bar"),
                ModuleName::from_str("foo.bar.baz.qux")
            ),
            Some(Name::new_static("baz"))
        );

        assert_eq!(
            implicitly_imported_submodule(
                ModuleName::from_str("foo.bar"),
                ModuleName::from_str("baz.qux")
            ),
            None
        );
    }

    fn unrange(x: &mut DunderAllEntry) {
        match x {
            DunderAllEntry::Name(range, _, content_range)
            | DunderAllEntry::Remove(range, _, content_range) => {
                *range = TextRange::default();
                *content_range = None;
            }
            DunderAllEntry::Module(range, _) => {
                *range = TextRange::default();
            }
        }
    }

    fn calculate_unranged_definitions(
        contents: &str,
        module_name: ModuleName,
        is_init: bool,
    ) -> Definitions {
        let mut res = Definitions::new(
            &Ast::parse(contents, PySourceType::Python).0.body,
            module_name,
            is_init,
            true,
            SysInfo::default(),
        );
        res.dunder_all.entries.iter_mut().for_each(unrange);
        res
    }

    fn calculate_unranged_definitions_with_defaults(contents: &str) -> Definitions {
        calculate_unranged_definitions(contents, ModuleName::from_str("main"), false)
    }

    fn assert_import_all(defs: &Definitions, expected_import_all: &[&str]) {
        assert_eq!(
            expected_import_all,
            defs.import_all
                .keys()
                .map(|x| x.as_str())
                .collect::<Vec<_>>()
        );
    }

    fn assert_implicitly_imported_submodules(defs: &Definitions, expected: &[&str]) {
        assert_eq!(
            expected,
            defs.implicitly_imported_submodules
                .iter()
                .map(|x| x.as_str())
                .collect::<Vec<_>>()
        );
    }

    fn assert_definition_names(defs: &Definitions, expected_names: &[&str]) {
        assert_eq!(
            expected_names,
            defs.definitions
                .keys()
                .map(|x| x.as_str())
                .collect::<Vec<_>>()
        );
    }

    fn function_body(contents: &str) -> Definitions {
        Definitions::new_function_body(
            &Ast::parse(contents, PySourceType::Python).0.body,
            ModuleName::from_str("main"),
            false,
            true,
            SysInfo::default(),
        )
    }

    #[test]
    fn test_read_collection_is_independent_of_unreachable_locals() {
        let (module, _, _) = Ast::parse(
            r#"
result = obj.method(seq[index] + other, kw=lambda p=default: p + free)
if False:
    hidden = unused
    global declared
"#,
            PySourceType::Python,
        );
        for executable in [false, true] {
            let defs = Definitions::new_function_body(
                &module.body,
                ModuleName::from_str("main"),
                false,
                executable,
                SysInfo::default(),
            );
            assert_eq!(
                defs.name_reads.iter().map(Name::as_str).collect::<Vec<_>>(),
                ["obj", "seq", "index", "other", "default", "free"]
            );
            assert_definition_names(&defs, &["result", "declared"]);
            assert_eq!(defs.ruled_out.is_some(), executable);
        }
    }

    #[test]
    fn test_name_reads_keep_first_read_order() {
        let defs = function_body(
            r#"
local = b + a
if flag:
    other = local + a
else:
    other = c
result = lambda x: x + b + other + d
"#,
        );
        assert_eq!(
            defs.name_reads.iter().map(Name::as_str).collect::<Vec<_>>(),
            ["b", "a", "flag", "local", "c", "other", "d"],
        );
    }

    #[test]
    fn test_conditional_name_reads_and_definitions() {
        let defs = function_body(
            r#"
if (flag := obj.a.b()):
    value = obj.a.b(arg, kw=other.x)
if not TYPE_CHECKING:
    hidden = unused
    nonlocal outer
if False:
    local = skipped
if True:
    result = lambda: other + value + tail
"#,
        );
        assert_definition_names(&defs, &["flag", "value", "outer", "result"]);
        assert_eq!(
            defs.name_reads.iter().map(Name::as_str).collect::<Vec<_>>(),
            [
                "flag",
                "obj",
                "arg",
                "other",
                "TYPE_CHECKING",
                "value",
                "tail"
            ]
        );
        let ruled_out = defs.ruled_out.unwrap();
        assert!(ruled_out.runtime_names.contains_key("hidden"));
        assert!(ruled_out.unreachable_names.contains_key("local"));
    }

    #[test]
    fn test_name_reads_in_nested_scopes() {
        let defs = function_body(
            r#"
f = lambda: a
[b for x in xs]
{c for x in xs}
{x: d for x in xs}
list(e for x in xs)
try:
    pass
except g:
    pass
h = lambda a2, k=default: a2
[x for x in ys if x]
[(lambda y: y) for z in zs]
"#,
        );
        let mut reads = defs
            .name_reads
            .iter()
            .map(|x| x.as_str())
            .collect::<Vec<_>>();
        reads.sort_unstable();
        assert_eq!(
            reads,
            [
                "a", "b", "c", "d", "default", "e", "g", "list", "xs", "ys", "zs"
            ]
        );
    }

    #[test]
    fn test_definitions() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
from foo import *
from bar import baz as qux
from bar import moo
import mod.ule
import mod.lue

def x():
    y = 1

for z, w in []:
    pass

no.thing = 8

n = True

r[p] = 1

type X = int
type Y[T] = list[T]

match x():
    case case0: pass
    case moo.Moo(case1): pass
"#,
        );
        assert_import_all(&defs, &["foo"]);
        assert_definition_names(
            &defs,
            &[
                "qux", "moo", "mod", "x", "z", "w", "n", "X", "Y", "case0", "case1",
            ],
        );
        // No explicit __all__, so it should be inferred
        assert_eq!(defs.dunder_all.kind, DunderAllKind::Inferred);
    }

    #[test]
    fn test_walrus() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
# Most named expressions should appear in definitions.
y: int = (x0 := 42)
y = (x1 := 42)
y += (x2 := 42)
(x3 := 42)
with (x4 := 42) as y: pass
for y in (x5 := 42): pass
while (x6 := True): pass
match (x7 := 42):
    case int(): pass
(x8 := 42)[y] = 42
assert (x9 := 42), (x10 := "oops")
@decorator(x12 := 42)
def foo(): pass
@decorator(x13 := 42)
class Foo: pass
if y: pass
elif (x14 := 42): pass
match y:
    case int() if (x15 := 42): pass
y[(x16 := 42)] += 1
w: (x17 := int) = 1
lambda a=(x18 := 42), b=(lambda c=(x19 := 42): c): a
def bar(a=(x20 := 42), *, b=(x21 := 42)): pass
class Baz((x22 := object), metaclass=(x23 := type)): pass
# Named expressions inside type aliases and lambdas should not appear in definitions, nor ones
# in a function's annotations or in the header of a class with type parameters.
type y = (x11 := int)
lambda x: (z2 := 42)
def qux(a: (z3 := int)) -> (z4 := int): pass
class Quux[T]((z5 := object)): pass
# PEP 572: Named expressions inside comprehensions DO assign to the enclosing scope.
{z := "str" for _ in [1]}
{(z := "str"):1 for _ in [1]}
[z for x in [1, 2, 3] if z := x > 2]
(z := "str" for _ in [1])
"#,
        );
        assert_definition_names(
            &defs,
            &[
                "x0", "y", "x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8", "x9", "x10", "x12",
                "foo", "x13", "Foo", "x14", "x15", "x16", "x17", "w", "x18", "x19", "x20", "x21",
                "bar", "x22", "x23", "Baz", "qux", "Quux", "z",
            ],
        );
    }

    #[test]
    fn test_walrus_in_test_after_one_always_true() {
        // No clause after a test that is always true runs, so its test is never evaluated.
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
import sys
if (x0 := sys.platform) == "linux": pass
elif sys.version_info >= (3, 0): pass
elif (x1 := 42): pass
"#,
        );
        assert_definition_names(&defs, &["sys", "x0"]);
    }

    #[test]
    fn test_overload() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
from typing import overload

@overload
def foo(x: int) -> int: ...
@overload
def foo(x: str) -> str: ...
def foo(x: str | int) -> str | int:
    return x

def bar(x: int) -> int: ...
def bar(x: str) -> str: ...
            "#,
        );
        assert_import_all(&defs, &[]);
        assert_definition_names(&defs, &["overload", "foo", "bar"]);
        // No explicit __all__, so it should be inferred
        assert_eq!(defs.dunder_all.kind, DunderAllKind::Inferred);

        let foo = defs.definitions.get(&Name::new_static("foo")).unwrap();
        assert_eq!(
            foo.style,
            DefinitionStyle::Unannotated(SymbolKind::Function)
        );
        assert!(foo.needs_anywhere);

        let bar = defs.definitions.get(&Name::new_static("bar")).unwrap();
        assert_eq!(
            bar.style,
            DefinitionStyle::Unannotated(SymbolKind::Function)
        );
        assert!(bar.needs_anywhere);
    }

    #[test]
    fn test_all_content_ranges() {
        let source = "__all__ = [r'foo', \"\"\"bar\"\"\", 'ba' 'z']\n__all__.remove('foo')\n";
        let defs = Definitions::new(
            &Ast::parse(source, PySourceType::Python).0.body,
            ModuleName::from_str("main"),
            false,
            true,
            SysInfo::default(),
        );
        let entries = defs
            .dunder_all
            .entries
            .iter()
            .map(|entry| match entry {
                DunderAllEntry::Name(range, name, content_range)
                | DunderAllEntry::Remove(range, name, content_range) => (
                    &source[*range],
                    name.as_str(),
                    content_range.map(|range| &source[range]),
                ),
                DunderAllEntry::Module(..) => {
                    unreachable!("The fixture contains only string entries")
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(
            entries,
            vec![
                ("r'foo'", "foo", Some("foo")),
                ("\"\"\"bar\"\"\"", "bar", Some("bar")),
                ("'ba' 'z'", "baz", None),
                ("'foo'", "foo", Some("foo")),
            ],
        );
    }

    #[test]
    fn test_all() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
from foo import *
a = 1
b = 1

# Follow the spec at https://typing.readthedocs.io/en/latest/spec/distributing.html#library-interface-public-and-private-symbols
__all__ = ("a", "b")
__all__ += ["a", "b"]
__all__ += foo.__all__
__all__.extend(['a', 'b'])
__all__.extend(foo.__all__)
__all__.append('a')
__all__.remove('r')
        "#,
        );
        assert_import_all(&defs, &["foo"]);
        assert_definition_names(&defs, &["a", "b", "__all__"]);
        assert_eq!(defs.dunder_all.kind, DunderAllKind::Specified);

        let loc = TextRange::default();
        let a = &DunderAllEntry::Name(loc, Name::new_static("a"), None);
        let b = &DunderAllEntry::Name(loc, Name::new_static("b"), None);
        let foo = &DunderAllEntry::Module(loc, ModuleName::from_str("foo"));
        let r = &DunderAllEntry::Remove(loc, Name::new_static("r"), None);
        assert_eq!(
            defs.dunder_all.entries.map(|x| x),
            vec![a, b, a, b, foo, a, b, foo, a, r]
        );
    }

    #[test]
    fn test_all_unresolvable_is_sticky_across_mutations() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
__all__ = []
for name in ["a"]:
    __all__.append(name)
__all__.append("a")
__all__.extend(["b"])
__all__.remove("a")
        "#,
        );
        assert!(matches!(
            defs.dunder_all.kind,
            DunderAllKind::Unresolvable(_)
        ));
    }

    #[test]
    fn test_all_annotated() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
from foo import *
a = 1
b = 1
__all__: list[str] = ["a", "b"]
        "#,
        );
        assert_definition_names(&defs, &["a", "b", "__all__"]);
        assert_eq!(defs.dunder_all.kind, DunderAllKind::Specified);
        let loc = TextRange::default();
        let a = &DunderAllEntry::Name(loc, Name::new_static("a"), None);
        let b = &DunderAllEntry::Name(loc, Name::new_static("b"), None);
        assert_eq!(defs.dunder_all.entries.map(|x| x), vec![a, b]);
    }

    #[test]
    fn test_all_reexport() {
        // Not in the spec, but see collections.abc which does this.
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
from _collections_abc import *
from _collections_abc import __all__ as __all__
"#,
        );
        assert_import_all(&defs, &["_collections_abc"]);
        assert_definition_names(&defs, &["__all__"]);
        assert_eq!(defs.dunder_all.kind, DunderAllKind::Specified);

        assert_eq!(
            defs.dunder_all.entries,
            vec![DunderAllEntry::Module(
                TextRange::default(),
                ModuleName::from_str("_collections_abc")
            )]
        );
    }

    #[test]
    fn test_all_binop_add_two_lists() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
a = 1
b = 2
__all__ = ["a"] + ["b"]
"#,
        );
        assert_eq!(defs.dunder_all.kind, DunderAllKind::Specified);
        let loc = TextRange::default();
        let a = &DunderAllEntry::Name(loc, Name::new_static("a"), None);
        let b = &DunderAllEntry::Name(loc, Name::new_static("b"), None);
        assert_eq!(defs.dunder_all.entries.map(|x| x), vec![a, b]);
    }

    #[test]
    fn test_all_binop_add_with_module() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
a = 1
__all__ = ["a"] + foo.__all__
"#,
        );
        assert_eq!(defs.dunder_all.kind, DunderAllKind::Specified);
        let loc = TextRange::default();
        let a = &DunderAllEntry::Name(loc, Name::new_static("a"), None);
        let foo = &DunderAllEntry::Module(loc, ModuleName::from_str("foo"));
        assert_eq!(defs.dunder_all.entries.map(|x| x), vec![a, foo]);
    }

    #[test]
    fn test_all_starred_in_list() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
a = 1
__all__ = [*foo.__all__, "a"]
"#,
        );
        assert_eq!(defs.dunder_all.kind, DunderAllKind::Specified);
        let loc = TextRange::default();
        let foo = &DunderAllEntry::Module(loc, ModuleName::from_str("foo"));
        let a = &DunderAllEntry::Name(loc, Name::new_static("a"), None);
        assert_eq!(defs.dunder_all.entries.map(|x| x), vec![foo, a]);
    }

    #[test]
    fn test_implicitly_imported_submodule_from_import_stmt() {
        let defs = calculate_unranged_definitions(
            r#"
from . import a
from .a import x
from .b.c import y
from ..derp.d import z
"#,
            ModuleName::from_str("derp"),
            true,
        );
        assert_implicitly_imported_submodules(&defs, &["a", "b", "d"]);
    }

    #[test]
    fn test_implicitly_imported_submodule_import_stmt() {
        let defs = calculate_unranged_definitions(
            r#"
import a
import derp.b
import derp.c.d
"#,
            ModuleName::from_str("derp"),
            true,
        );
        assert_implicitly_imported_submodules(&defs, &["b", "c"]);
    }

    #[test]
    fn test_named_in_del() {
        let defs = calculate_unranged_definitions(
            r#"
del (y := {"x": 42})["x"]
"#,
            ModuleName::from_str("derp"),
            true,
        );
        assert_definition_names(&defs, &["y"]);
    }

    #[test]
    fn test_unused_mutable_captures() {
        // The statements are in a function body, where `global` and `nonlocal` capture names
        // from enclosing scopes.
        let defs = Definitions::new(
            &Ast::parse("global x\nnonlocal y\nx = 5\n", PySourceType::Python)
                .0
                .body,
            ModuleName::from_str("derp"),
            true,
            false,
            SysInfo::default(),
        );
        assert_definition_names(&defs, &["x", "y"]);
        let x = defs.definitions.get(&Name::new_static("x")).unwrap();
        assert!(!x.needs_anywhere);
    }

    #[test]
    fn test_global_at_module_scope() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
global x, y
def x(): ...
"#,
        );
        assert_definition_names(&defs, &["x"]);
        let x = defs.definitions.get(&Name::new_static("x")).unwrap();
        assert_eq!(x.style, DefinitionStyle::Unannotated(SymbolKind::Function));
    }

    #[test]
    fn test_unused_del() {
        // These are illegal at the top-level, but they can occur in functions
        // and the definitions extraction works the same way.
        let defs = calculate_unranged_definitions(
            r#"
del x
del x
"#,
            ModuleName::from_str("derp"),
            true,
        );
        assert_definition_names(&defs, &["x"]);
        let x = defs.definitions.get(&Name::new_static("x")).unwrap();
        assert!(!x.needs_anywhere);
    }

    #[test]
    fn test_all_unresolvable_function_call() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
def generate_all():
    return ["x"]
x = 1
__all__ = generate_all()
"#,
        );
        assert!(
            matches!(defs.dunder_all.kind, DunderAllKind::Unresolvable(_)),
            "A function call RHS should produce Unresolvable"
        );
    }

    #[test]
    fn test_all_unresolvable_variable() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
x = 1
some_var = ["x"]
__all__ = some_var
"#,
        );
        assert!(
            matches!(defs.dunder_all.kind, DunderAllKind::Unresolvable(_)),
            "A bare variable RHS should produce Unresolvable"
        );
    }

    #[test]
    fn test_all_empty_list_is_specified() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
x = 1
__all__ = []
"#,
        );
        assert_eq!(
            defs.dunder_all.kind,
            DunderAllKind::Specified,
            "An empty list literal should produce Specified, not Unresolvable"
        );
        assert!(defs.dunder_all.entries.is_empty());
    }

    #[test]
    fn test_all_empty_tuple_is_specified() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
x = 1
__all__ = ()
"#,
        );
        assert_eq!(
            defs.dunder_all.kind,
            DunderAllKind::Specified,
            "An empty tuple literal should produce Specified, not Unresolvable"
        );
        assert!(defs.dunder_all.entries.is_empty());
    }

    #[test]
    fn test_all_unresolvable_list_comprehension() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
x = 1
__all__ = [name for name in dir() if not name.startswith("_")]
"#,
        );
        assert!(
            matches!(defs.dunder_all.kind, DunderAllKind::Unresolvable(_)),
            "A list comprehension RHS should produce Unresolvable"
        );
    }

    #[test]
    fn test_all_unresolvable_annotated() {
        let defs = calculate_unranged_definitions_with_defaults(
            r#"
x = 1
some_var = ["x"]
__all__: list[str] = some_var
"#,
        );
        assert!(
            matches!(defs.dunder_all.kind, DunderAllKind::Unresolvable(_)),
            "An annotated assignment with unresolvable RHS should produce Unresolvable"
        );
    }
}
