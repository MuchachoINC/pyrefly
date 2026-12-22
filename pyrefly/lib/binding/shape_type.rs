/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use std::sync::Arc;

use pyrefly_config::error_kind::ErrorKind;
use pyrefly_graph::index::Idx;
use pyrefly_python::ast::Ast;
use pyrefly_python::keywords::is_valid_identifier;
use pyrefly_types::quantified::AnchorIndex;
use pyrefly_types::quantified::Quantified;
use pyrefly_types::quantified::QuantifiedAnchor;
use pyrefly_types::quantified::QuantifiedIdentity;
use pyrefly_types::quantified::QuantifiedKind;
use pyrefly_types::quantified::QuantifiedOrigin;
use pyrefly_types::type_level_dsl::ParsedTypeShapeDslFunction;
use pyrefly_types::type_var::PreInferenceVariance;
use pyrefly_types::type_var::RestrictionKind;
use ruff_python_ast::Decorator;
use ruff_python_ast::Expr;
use ruff_python_ast::ExprCall;
use ruff_python_ast::ExprTuple;
use ruff_python_ast::Identifier;
use ruff_python_ast::StmtFunctionDef;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;
use ruff_text_size::TextRange;
use ruff_text_size::TextSize;
use starlark_map::small_map::SmallMap;

use crate::binding::binding::KeyClass;
use crate::binding::binding::LambdaKind;
use crate::binding::bindings::BindingsBuilder;
use crate::binding::expr::Usage;
use crate::binding::scope::FlowIdx;
use crate::binding::shape_comments::ShapeCommentAnnotation;
use crate::binding::shape_comments::ShapeCommentTarget;
use crate::binding::shape_comments::TypeComponentStep;
use crate::export::special::SpecialExport;

#[derive(Clone, Debug)]
pub(crate) enum TypeParameterBound {
    Ordinary(Expr),
    ShapeFlag {
        domain: Option<Expr>,
        range: TextRange,
    },
    ShapeIndex,
    ShapeNamedInts,
}

impl TypeParameterBound {
    /// Selects value-expression inference while syntax is being bound. The resolved restriction
    /// exposes the same policy later, after the bound has become a semantic `Restriction`.
    pub(crate) fn infer_default_as_value(&self) -> bool {
        matches!(self, Self::ShapeFlag { .. } | Self::ShapeIndex)
    }

    /// The kind of restriction that this bound evaluates to.
    pub(crate) fn restriction_kind(&self) -> RestrictionKind {
        match self {
            Self::Ordinary(_) => RestrictionKind::Ordinary,
            Self::ShapeFlag { .. } => RestrictionKind::Flag,
            Self::ShapeIndex => RestrictionKind::Index,
            Self::ShapeNamedInts => RestrictionKind::NamedInts,
        }
    }
}

/// Which decorator declared a scope.
///
/// Each kind of shape string resolves only against declarations of its own kind.
/// A jaxtyping shape string is entirely closed -- every bare token is a
/// dimension -- while in a `Shaped` string, names that `@shape_vars` does not
/// declare resolve through ordinary scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShapeDeclarationKind {
    Jaxtyping,
    ShapeVars,
}

impl ShapeDeclarationKind {
    /// The decorator's spelling, for diagnostics.
    pub(crate) fn decorator(self) -> &'static str {
        match self {
            Self::Jaxtyping => "@static_jaxtyping",
            Self::ShapeVars => "@shape_vars",
        }
    }

    /// An example declaration, for diagnostics.
    fn example(self) -> &'static str {
        match self {
            Self::Jaxtyping => "@static_jaxtyping(\"batch channels\")",
            Self::ShapeVars => "@shape_vars(\"batch, channels\")",
        }
    }

    /// `@static_jaxtyping("a b")` versus `@shape_vars("a, b")`.
    fn split(self, declaration: &str) -> impl Iterator<Item = &str> {
        declaration
            .split(move |c: char| match self {
                Self::Jaxtyping => c.is_whitespace(),
                Self::ShapeVars => c == ',',
            })
            .map(str::trim)
            .filter(|token| !token.is_empty())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShapeDeclarationOwner {
    Function(Option<Idx<KeyClass>>),
    Class(Idx<KeyClass>),
}

/// The names a definition declares with `@static_jaxtyping` or `@shape_vars`.
///
/// Recording the declaration at binding time is what lets shape strings be
/// resolved by lookup rather than discovery: every name a shape string may
/// mention is known before any annotation is solved.
#[derive(Clone, Debug)]
pub(crate) struct ShapeDeclaration {
    kind: ShapeDeclarationKind,
    dims: Box<[Quantified]>,
    /// Range of the name carrying the declaration. Definitions that inherit a
    /// scope use this to distinguish it from their own declaration.
    declared_at: TextRange,
    owner: ShapeDeclarationOwner,
}

impl ShapeDeclaration {
    pub(crate) fn kind(&self) -> ShapeDeclarationKind {
        self.kind
    }

    pub(crate) fn dims(&self) -> &[Quantified] {
        &self.dims
    }

    fn dim(&self, name: &Name) -> Option<&Quantified> {
        self.dims.iter().find(|dim| dim.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShapeCommentMode {
    Append,
    Replace,
}

/// A bound comment transformation, keyed by the written type it applies to.
#[derive(Clone, Debug)]
pub(crate) struct BoundShapeComment {
    pub(crate) payload: Expr,
    pub(crate) range: TextRange,
    pub(crate) mode: ShapeCommentMode,
}

/// Shape declarations and class boundaries, used to resolve shape expressions.
#[derive(Clone, Debug, Default)]
pub(crate) struct ShapeDeclarations {
    scopes: Vec<(TextRange, Arc<ShapeDeclaration>)>,
    pub(crate) comment_targets: SmallMap<TextRange, BoundShapeComment>,
    /// The range of each bound comment, with the range of the annotation that it belongs to,
    /// sorted by start. Comments never overlap.
    comment_annotations: Vec<(TextRange, TextRange)>,
    /// A diagnostic range for each commented base, avoiding scans of unrelated annotations.
    pub(crate) commented_bases: SmallMap<TextRange, TextRange>,
    /// Binding replaces shape strings with parsed syntax, so keep their original
    /// metadata for aliases that must represent the runtime `Annotated` value.
    shaped_annotations: SmallMap<TextRange, Box<str>>,
}

impl ShapeDeclarations {
    pub(crate) fn finish(mut self) -> Self {
        self.comment_annotations
            .sort_by_key(|(comment, _)| comment.start());
        self
    }

    /// The range of the annotation that a shape comment containing `range` belongs to, or
    /// `range` itself outside any comment. A comment payload is part of its annotation, so a
    /// name read there is in the annotation's scope, although the comment can lie past the end
    /// of the signature or body that the annotation is in.
    pub(crate) fn annotation_range(&self, range: TextRange) -> TextRange {
        let comments = &self.comment_annotations;
        match comments[..comments.partition_point(|(comment, _)| comment.start() <= range.start())]
            .last()
        {
            Some((comment, annotation)) if comment.contains_range(range) => *annotation,
            _ => range,
        }
    }

    fn push_scope(&mut self, range: TextRange, scope: ShapeDeclaration) {
        self.scopes.push((range, Arc::new(scope)));
    }

    /// The declarations in scope at `range`, innermost first. `enclosing_class` finds the innermost
    /// class whose statement contains `range`, unlike `Bindings::body_scopes`, because annotations
    /// in bases and type parameters are evaluated in the enclosing scope but may refer to the
    /// class's own declaration.
    fn enclosing(
        &self,
        range: TextRange,
        enclosing_class: impl FnOnce() -> Option<Idx<KeyClass>>,
    ) -> impl Iterator<Item = &ShapeDeclaration> {
        let enclosing_class = if self.scopes.is_empty() {
            None
        } else {
            enclosing_class()
        };
        self.scopes
            .iter()
            .rev()
            .filter_map(move |(scope_range, scope)| {
                let owner_class = match scope.owner {
                    ShapeDeclarationOwner::Function(owner) => owner,
                    ShapeDeclarationOwner::Class(owner) => Some(owner),
                };
                (scope_range.contains_range(range) && owner_class == enclosing_class)
                    .then_some(scope.as_ref())
            })
    }

    pub(crate) fn contains(
        &self,
        range: TextRange,
        kind: ShapeDeclarationKind,
        enclosing_class: impl FnOnce() -> Option<Idx<KeyClass>>,
    ) -> bool {
        self.enclosing(range, enclosing_class)
            .any(|scope| scope.kind == kind)
    }

    pub(crate) fn resolve(
        &self,
        range: TextRange,
        kind: ShapeDeclarationKind,
        name: &Name,
        enclosing_class: impl FnOnce() -> Option<Idx<KeyClass>>,
    ) -> Option<&Quantified> {
        self.enclosing(range, enclosing_class)
            .filter(|scope| scope.kind == kind)
            .find_map(|scope| scope.dim(name))
    }

    /// The declaration carried by the definition whose name is at `range`.
    ///
    /// A dimension inherited from an enclosing definition is bound there, and
    /// binding it again here would produce a second variable of the same name
    /// that no longer substitutes against the first.
    pub(crate) fn declared_by(&self, range: TextRange) -> Option<&ShapeDeclaration> {
        self.scopes
            .iter()
            .find(|(_, scope)| scope.declared_at == range)
            .map(|(_, scope)| scope.as_ref())
    }

    pub(crate) fn is_shaped_annotation(&self, range: TextRange) -> bool {
        self.shaped_annotations.contains_key(&range)
    }

    pub(crate) fn shaped_annotation_metadata(&self, range: TextRange) -> Option<&str> {
        self.shaped_annotations.get(&range).map(Box::as_ref)
    }
}

impl BindingsBuilder<'_> {
    /// Bind each comment in an annotation after its forward references have been parsed.
    pub(crate) fn bind_shape_comment(
        &mut self,
        annotation: &Expr,
        written_range: TextRange,
        usage: &mut Usage,
    ) {
        let Some(comments) = self.shape_comments.annotations.shift_remove(&written_range) else {
            return;
        };
        let targets: Vec<_> = comments
            .into_iter()
            .filter_map(|comment| {
                self.shape_comment_target(annotation, &comment)
                    .map(|(range, mode)| (range, mode, comment))
            })
            .collect();
        let mut overlapping = vec![false; targets.len()];
        for (index, (range, _, comment)) in targets.iter().enumerate() {
            for (previous, (other, _, _)) in targets[..index].iter().enumerate() {
                if range.contains_range(*other) || other.contains_range(*range) {
                    overlapping[index] = true;
                    overlapping[previous] = true;
                    self.error(
                        comment.range,
                        ErrorKind::InvalidAnnotation,
                        "Shape comments in one annotation must target disjoint type components"
                            .to_owned(),
                    );
                }
            }
        }
        for ((range, mode, mut comment), overlaps) in targets.into_iter().zip(overlapping) {
            if overlaps {
                continue;
            }
            // Payload nodes keep their comment positions, but names resolve through
            // the enclosing annotation, including comments beyond a one-line stub body.
            let outer = self.shape_string_annotation.replace(annotation.range());
            self.ensure_type_impl(&mut comment.payload, true, &mut usage.as_postponed(), false);
            self.shape_string_annotation = outer;
            self.shape_declarations
                .comment_annotations
                .push((comment.range, annotation.range()));
            self.shape_declarations.comment_targets.insert(
                range,
                BoundShapeComment {
                    payload: comment.payload,
                    range: comment.range,
                    mode,
                },
            );
        }
    }

    /// Resolve the component path and then any explicit selector relative to that component.
    fn shape_comment_target(
        &self,
        annotation: &Expr,
        comment: &ShapeCommentAnnotation,
    ) -> Option<(TextRange, ShapeCommentMode)> {
        let mut target = annotation;
        let (mode, explicit) = match &comment.target {
            ShapeCommentTarget::Append => (ShapeCommentMode::Append, &[][..]),
            ShapeCommentTarget::Replace(path) => (ShapeCommentMode::Replace, path.as_ref()),
        };
        for step in comment
            .component
            .iter()
            .copied()
            .chain(explicit.iter().copied().map(TypeComponentStep::Argument))
        {
            match step {
                TypeComponentStep::Argument(index) => {
                    let Expr::Subscript(subscript) = target else {
                        self.error(
                            comment.range,
                            ErrorKind::InvalidAnnotation,
                            "A shape comment `.args` selector requires a written subscript"
                                .to_owned(),
                        );
                        return None;
                    };
                    let special = self.as_special_export(&subscript.value);
                    if special == Some(SpecialExport::Literal)
                        || (index != 0 && special == Some(SpecialExport::Annotated))
                    {
                        self.error(
                            comment.range,
                            ErrorKind::InvalidAnnotation,
                            "A shape comment cannot select literal values or annotation metadata"
                                .to_owned(),
                        );
                        return None;
                    }
                    if special == Some(SpecialExport::Shaped) {
                        self.error(
                            comment.range,
                            ErrorKind::InvalidAnnotation,
                            "A shape comment cannot select inside an existing `Shaped` annotation"
                                .to_owned(),
                        );
                        return None;
                    }
                    let Some(argument) = Ast::unpack_slice(&subscript.slice).get(index) else {
                        self.error(
                            comment.range,
                            ErrorKind::InvalidAnnotation,
                            format!("Shape comment type argument index {index} is out of range"),
                        );
                        return None;
                    };
                    target = argument;
                }
                TypeComponentStep::UnionLeft | TypeComponentStep::UnionRight => {
                    let Expr::BinOp(binary) = target else {
                        self.error(
                            comment.range,
                            ErrorKind::InvalidAnnotation,
                            "A shape comment union component requires a written union".to_owned(),
                        );
                        return None;
                    };
                    target = match step {
                        TypeComponentStep::UnionLeft => &binary.left,
                        TypeComponentStep::UnionRight => &binary.right,
                        TypeComponentStep::Argument(_) => unreachable!("matched a union step"),
                    };
                }
            }
        }
        if matches!(target, Expr::Starred(_)) {
            self.error(
                comment.range,
                ErrorKind::InvalidAnnotation,
                "A shape comment cannot target a starred type component".to_owned(),
            );
            return None;
        }
        if matches!(target, Expr::List(_) | Expr::EllipsisLiteral(_)) {
            self.error(
                comment.range,
                ErrorKind::InvalidAnnotation,
                "A shape comment cannot select a list-valued or ellipsis type argument".to_owned(),
            );
            return None;
        }
        if let Expr::Subscript(subscript) = target
            && self.as_special_export(&subscript.value) == Some(SpecialExport::Shaped)
        {
            self.error(
                comment.range,
                ErrorKind::InvalidAnnotation,
                "A shape comment cannot target an existing `Shaped` annotation".to_owned(),
            );
            return None;
        }
        Some((target.range(), mode))
    }

    /// Binds the arguments of the experimental `shape_extensions.MapIntTuples` operation.
    ///
    /// The first argument's lambda parameter denotes a type rather than a runtime value. Record
    /// that shape-specific meaning while import provenance is still available; all other
    /// arguments follow ordinary type-expression binding.
    pub(crate) fn bind_map_int_tuples_arguments(
        &mut self,
        slice: &mut Expr,
        in_shape_string: bool,
        usage: &mut Usage,
    ) {
        let arguments = match slice {
            Expr::Tuple(tuple) => tuple.elts.as_mut_slice(),
            single => std::slice::from_mut(single),
        };
        for (index, argument) in arguments.iter_mut().enumerate() {
            if index == 0 && argument.is_lambda_expr() {
                let lambda = argument
                    .as_lambda_expr_mut()
                    .expect("is_lambda_expr established that this is a lambda");
                self.bind_lambda(lambda, usage, LambdaKind::TypeLevel);
            } else {
                self.ensure_type_impl(argument, in_shape_string, usage, false);
            }
        }
    }

    /// Binds the metadata of `Shaped[T, "<shape>"]`, whose `Shaped` and `T` are
    /// already bound, when the annotation is inside a `@shape_vars` scope.
    ///
    /// The shape string is parsed and bound in its place, with its bare names
    /// resolving against the `@shape_vars` declarations before ordinary scopes.
    /// Returns `false` outside a `@shape_vars` scope, or after reporting a
    /// malformed annotation; the caller then binds `Shaped` as `Annotated`.
    pub(crate) fn bind_shape_string(
        &mut self,
        annotation: TextRange,
        arguments: &mut ExprTuple,
        usage: &mut Usage,
    ) -> bool {
        if !self
            .shape_declarations
            .contains(annotation, ShapeDeclarationKind::ShapeVars, || {
                self.scopes.enclosing_class_statement(annotation)
            })
        {
            return false;
        }
        let shape = match arguments.elts.as_slice() {
            [_, Expr::StringLiteral(shape)] => shape,
            _ => {
                self.error(
                    arguments.range(),
                    ErrorKind::InvalidAnnotation,
                    "`Shaped` takes a type and a shape string, as in `Shaped[ndarray, \"[M, N]\"]`"
                        .to_owned(),
                );
                return false;
            }
        };
        // A shape string made of several parts would put errors inside it at the
        // wrong position, so, as with forward references, only one part is allowed.
        let Some(shape_literal) = shape.as_single_part_string() else {
            self.error(
                shape.range(),
                ErrorKind::InvalidAnnotation,
                "A `Shaped` shape string must be a single string literal, not several concatenated ones"
                    .to_owned(),
            );
            return false;
        };
        let metadata = Box::<str>::from(shape_literal.as_str());
        let Ok(parsed) = Ast::parse_type_literal(shape, self.module_info.contents()) else {
            self.error(
                shape.range(),
                ErrorKind::InvalidAnnotation,
                "Could not parse `Shaped` shape string".to_owned(),
            );
            return false;
        };
        if !Ast::is_exact_type_literal(shape, self.module_info.contents()) {
            self.inexact_string_ranges.push(shape.range());
        }
        arguments.elts[1] = parsed;
        self.shape_declarations
            .shaped_annotations
            .insert(annotation, metadata);
        let outer = self.shape_string_annotation.replace(annotation);
        self.ensure_type_impl(
            &mut arguments.elts[1],
            true,
            &mut usage.as_postponed(),
            false,
        );
        self.shape_string_annotation = outer;
        true
    }

    /// The `@shape_vars` declaration of `name`, if it is a bare name inside a
    /// `Shaped` shape string.
    pub(crate) fn shape_var(&self, name: &Name) -> Option<Quantified> {
        let annotation = self.shape_string_annotation?;
        self.shape_declarations
            .resolve(annotation, ShapeDeclarationKind::ShapeVars, name, || {
                self.scopes.enclosing_class_statement(annotation)
            })
            .cloned()
    }

    /// Recognizes a shape-extension class through import provenance or in its defining module.
    ///
    /// The local-name case is needed while binding `shape_extensions` itself: its class has no
    /// import provenance, so we additionally require the module-level name to resolve to that
    /// class definition. Consumers use `SpecialExport` provenance, including through aliases and
    /// re-exports, rather than relying on a raw imported name.
    fn is_shape_extensions_class_export_with_provenance(
        &self,
        expr: &Expr,
        special: SpecialExport,
        provenance: Option<SpecialExport>,
    ) -> bool {
        if let Expr::Name(name) = expr
            && SpecialExport::new(&name.id) == Some(special)
            && special.defined_in(self.module_info.name())
        {
            return self.scopes.current_binding_is_module_binding(&name.id)
                && matches!(
                    self.scopes.binding_idx_for_name(&name.id),
                    Some((FlowIdx::Key(idx), _)) if self.binding_is_class_def(idx)
                );
        }
        provenance == Some(special)
    }

    pub(crate) fn is_map_int_tuples(&self, expr: &Expr) -> bool {
        self.is_map_int_tuples_with_provenance(expr, self.as_special_export(expr))
    }

    pub(crate) fn is_map_int_tuples_with_provenance(
        &self,
        expr: &Expr,
        provenance: Option<SpecialExport>,
    ) -> bool {
        self.is_shape_extensions_class_export_with_provenance(
            expr,
            SpecialExport::MapIntTuples,
            provenance,
        )
    }

    /// Parse a shape transform before binding consumes its decorators and body.
    pub(crate) fn parse_type_shape_dsl_function(
        &self,
        function: &StmtFunctionDef,
        is_top_level: bool,
    ) -> Option<Arc<ParsedTypeShapeDslFunction>> {
        match ParsedTypeShapeDslFunction::try_new(function.clone(), is_top_level) {
            Ok(definition) => Some(Arc::new(definition)),
            Err(error) => {
                self.error(
                    error.range,
                    ErrorKind::InvalidArgument,
                    format!("@shape_transform {}", error.message),
                );
                None
            }
        }
    }

    /// Record a shape declaration against the range its names are in scope for,
    /// which runs from the declaring name to `end`.
    ///
    /// Starting at the name leaves the decorators outside, so a declaration
    /// cannot resolve against itself. A class declaration applies to its body
    /// and methods, but scope lookup excludes it from nested classes.
    pub(crate) fn record_shape_declaration(
        &mut self,
        decorators: &[Decorator],
        name: &Identifier,
        end: TextSize,
        owner: ShapeDeclarationOwner,
        anchor: QuantifiedAnchor,
    ) {
        let decorated = self.extract_shape_declaration(decorators, owner, anchor);
        let commented = self.shape_comments.declarations.shift_remove(&name.range());
        let declaration = match commented {
            Some(comment) => {
                if decorated.is_some()
                    || decorators
                        .iter()
                        .any(|decorator| self.is_shape_declaration_decorator(decorator))
                {
                    self.error(name.range(), ErrorKind::InvalidArgument,
                        "A definition cannot combine `# shapes:` with a shape declaration decorator".to_owned());
                    decorated
                } else {
                    let kind = ShapeDeclarationKind::ShapeVars;
                    let required = matches!(owner, ShapeDeclarationOwner::Function(_));
                    Some((
                        kind,
                        self.parse_shape_declaration_names(
                            &comment.text,
                            comment.range,
                            kind,
                            owner,
                            anchor,
                            required,
                        ),
                    ))
                }
            }
            None => decorated,
        };
        let Some((kind, dims)) = declaration else {
            return;
        };
        let mut unshadowed = Vec::new();
        for dim in dims {
            // Either kind of enclosing declaration counts: two same-named
            // variables in one scope would print identically.
            if let Some(outer) = self
                .shape_declarations
                .enclosing(name.range(), || {
                    self.scopes.enclosing_class_statement(name.range())
                })
                .find(|outer| outer.dim(dim.name()).is_some())
            {
                self.error(
                    name.range(),
                    ErrorKind::InvalidTypeVar,
                    format!(
                        "`{}` is declared by `{}` and is already declared by `{}` on an enclosing definition",
                        dim.name(),
                        kind.decorator(),
                        outer.kind.decorator(),
                    ),
                );
            } else {
                unshadowed.push(dim);
            }
        }
        self.shape_declarations.push_scope(
            TextRange::new(name.range().start(), end),
            ShapeDeclaration {
                kind,
                dims: unshadowed.into_boxed_slice(),
                declared_at: name.range(),
                owner,
            },
        );
    }

    /// Extract the names declared by `@static_jaxtyping("batch *rest")` or
    /// `@shape_vars("batch, *rest")`.
    ///
    /// A token either names one dimension or, with a leading `*`, a variadic run
    /// of them. The use-site-only forms -- integer literals, `_`, `...`, broadcast
    /// `#`, and arithmetic -- are rejected here, so a declaration always
    /// introduces exactly one binding whose kind is known from its syntax.
    fn extract_shape_declaration(
        &mut self,
        decorators: &[Decorator],
        owner: ShapeDeclarationOwner,
        anchor: QuantifiedAnchor,
    ) -> Option<(ShapeDeclarationKind, Box<[Quantified]>)> {
        let mut declaration = None;
        let mut seen: Option<ShapeDeclarationKind> = None;
        for decorator in decorators {
            let Some(call) = decorator.expression.as_call_expr() else {
                if let Some(kind) = self.shape_declaration_kind(&decorator.expression) {
                    if self.reject_repeated_declaration(decorator, seen, kind) {
                        continue;
                    }
                    seen = Some(kind);
                    self.error(
                        decorator.range(),
                        ErrorKind::InvalidArgument,
                        format!(
                            "`{}` requires a declaration string, e.g. `{}`",
                            kind.decorator(),
                            kind.example()
                        ),
                    );
                }
                continue;
            };
            let Some(kind) = self.shape_declaration_kind(&call.func) else {
                continue;
            };
            if self.reject_repeated_declaration(decorator, seen, kind) {
                continue;
            }
            seen = Some(kind);
            declaration = self
                .parse_shape_declaration(call, kind, owner, anchor)
                .map(|dims| (kind, dims));
        }
        declaration
    }

    /// Whether a decorator declares shape variables, such as `@shape_vars(...)`.
    pub(crate) fn is_shape_declaration_decorator(&self, decorator: &Decorator) -> bool {
        let expression = decorator
            .expression
            .as_call_expr()
            .map_or(&decorator.expression, |call| call.func.as_ref());
        self.shape_declaration_kind(expression).is_some()
    }

    fn shape_declaration_kind(&self, expression: &Expr) -> Option<ShapeDeclarationKind> {
        match self.as_special_export(expression) {
            Some(SpecialExport::StaticJaxtyping) => Some(ShapeDeclarationKind::Jaxtyping),
            Some(SpecialExport::ShapeVars) => Some(ShapeDeclarationKind::ShapeVars),
            _ => None,
        }
    }

    /// One definition declares its dimensions once, with one decorator. Mixing the
    /// two spellings would leave the resolution rules for the scope ambiguous.
    fn reject_repeated_declaration(
        &mut self,
        decorator: &Decorator,
        seen: Option<ShapeDeclarationKind>,
        kind: ShapeDeclarationKind,
    ) -> bool {
        let Some(seen) = seen else {
            return false;
        };
        let message = if seen == kind {
            format!("Duplicate `{}` decorator", kind.decorator())
        } else {
            format!(
                "`{}` and `{}` cannot both declare one definition",
                seen.decorator(),
                kind.decorator()
            )
        };
        self.error(decorator.range(), ErrorKind::InvalidArgument, message);
        true
    }

    /// The dimensions named by a declaration string.
    fn parse_shape_declaration(
        &mut self,
        call: &ExprCall,
        kind: ShapeDeclarationKind,
        owner: ShapeDeclarationOwner,
        anchor: QuantifiedAnchor,
    ) -> Option<Box<[Quantified]>> {
        // A class's `@shape_vars` dimensions default to gradual ones, so adding the
        // decorator to a published class does not break a downstream `Encoder[T]`.
        // `required=True` lets a library insist on them instead.
        let may_default = matches!(
            (kind, owner),
            (
                ShapeDeclarationKind::ShapeVars,
                ShapeDeclarationOwner::Class(_)
            )
        );
        let mut required = !may_default;
        for keyword in &call.arguments.keywords {
            match (&keyword.arg, &keyword.value) {
                (Some(arg), Expr::BooleanLiteral(value)) if arg == "required" && may_default => {
                    required = value.value;
                }
                (Some(arg), _) if arg == "required" => {
                    self.error(
                        keyword.range(),
                        ErrorKind::InvalidArgument,
                        if may_default {
                            "`required` must be a boolean literal (`True` or `False`)"
                        } else {
                            "`required` is supported only on `@shape_vars` classes"
                        }
                        .to_owned(),
                    );
                    return None;
                }
                _ => {
                    self.error(
                        keyword.range(),
                        ErrorKind::InvalidArgument,
                        format!(
                            "`{}` takes its declaration as a positional string",
                            kind.decorator()
                        ),
                    );
                    return None;
                }
            }
        }
        let [argument] = call.arguments.args.as_ref() else {
            self.error(
                call.range(),
                ErrorKind::InvalidArgument,
                format!(
                    "`{}` takes exactly 1 declaration string, got {}",
                    kind.decorator(),
                    call.arguments.args.len()
                ),
            );
            return None;
        };
        let Expr::StringLiteral(declaration) = argument else {
            self.error(
                argument.range(),
                ErrorKind::InvalidArgument,
                format!(
                    "`{}` requires a string literal declaration",
                    kind.decorator()
                ),
            );
            return None;
        };
        Some(self.parse_shape_declaration_names(
            declaration.value.to_str(),
            declaration.range(),
            kind,
            owner,
            anchor,
            required,
        ))
    }

    /// Parse the shared declaration language used by decorators and `# shapes:`.
    fn parse_shape_declaration_names(
        &mut self,
        declaration: &str,
        range: TextRange,
        kind: ShapeDeclarationKind,
        owner: ShapeDeclarationOwner,
        anchor: QuantifiedAnchor,
        required: bool,
    ) -> Box<[Quantified]> {
        // A declaration may introduce any number of variadic shapes: each lowers to
        // its own `IntTuple`-bound quantified, so two of them are independent unless
        // they meet inside one shape string. That case is rejected at the use site.
        let mut dims: Vec<Quantified> = Vec::new();
        for (index, token) in kind.split(declaration).enumerate() {
            // A variadic shape is bounded by `IntTuple`. The origin determines its bound and its
            // gradual default.
            let (quantified_kind, name) = match token.strip_prefix('*') {
                Some(name) => (QuantifiedKind::TypeVar, name),
                None => (QuantifiedKind::IntVar, token),
            };
            if kind == ShapeDeclarationKind::ShapeVars && name.contains(char::is_whitespace) {
                self.error(
                    range,
                    ErrorKind::InvalidArgument,
                    format!(
                        "`{token}` cannot be declared. Separate the names in a \
                         `@shape_vars` declaration with commas"
                    ),
                );
                continue;
            }
            if name == "_" || !is_valid_identifier(name) {
                self.error(
                    range,
                    ErrorKind::InvalidArgument,
                    format!(
                        "`{token}` cannot be declared. A `{}` declaration holds only \
                         dimension names such as `batch` and variadic shapes such as `*rest`",
                        kind.decorator()
                    ),
                );
                continue;
            }
            let name = Name::new(name);
            if dims.iter().any(|dim| dim.name() == &name) {
                self.error(
                    range,
                    ErrorKind::InvalidArgument,
                    format!("`{name}` is declared more than once"),
                );
                continue;
            }
            let variance = match owner {
                ShapeDeclarationOwner::Function(_) => PreInferenceVariance::Invariant,
                ShapeDeclarationOwner::Class(_) => PreInferenceVariance::Undefined,
            };
            dims.push(Quantified::new(
                QuantifiedIdentity::new(
                    self.module_info.key(),
                    AnchorIndex::new(anchor, index as u32),
                    QuantifiedOrigin::ShapeDeclaration { required },
                ),
                name,
                quantified_kind,
                variance,
            ));
        }

        dims.into_boxed_slice()
    }

    /// Record binding dependencies for a type parameter bound, including the
    /// shape-specific handling required by `shape_extensions.Flag` and
    /// `shape_extensions.Index`.
    pub(crate) fn record_type_parameter_bound(
        &mut self,
        bound_expr: &mut Expr,
        usage: &mut Usage,
    ) -> TypeParameterBound {
        if let Expr::Subscript(subscript) = bound_expr
            && self.shape_extension_type_parameter_bound_marker(&subscript.value)
                == Some(SpecialExport::Flag)
        {
            self.ensure_expr(&mut subscript.value, &mut usage.as_static_value());
            self.ensure_type_with_usage(&mut subscript.slice, usage);
            return TypeParameterBound::ShapeFlag {
                domain: Some((*subscript.slice).clone()),
                range: subscript.range,
            };
        }

        match self.shape_extension_type_parameter_bound_marker(bound_expr) {
            Some(SpecialExport::Flag) => {
                let range = bound_expr.range();
                self.ensure_expr(bound_expr, &mut usage.as_static_value());
                TypeParameterBound::ShapeFlag {
                    domain: None,
                    range,
                }
            }
            Some(SpecialExport::Index) => {
                self.ensure_expr(bound_expr, &mut usage.as_static_value());
                TypeParameterBound::ShapeIndex
            }
            Some(SpecialExport::NamedInts) => {
                self.ensure_expr(bound_expr, &mut usage.as_static_value());
                TypeParameterBound::ShapeNamedInts
            }
            _ => {
                self.ensure_type_with_usage(bound_expr, usage);
                TypeParameterBound::Ordinary(bound_expr.clone())
            }
        }
    }

    fn shape_extension_type_parameter_bound_marker(&self, expr: &Expr) -> Option<SpecialExport> {
        let provenance = self.as_special_export(expr);
        [
            SpecialExport::Flag,
            SpecialExport::Index,
            SpecialExport::NamedInts,
        ]
        .into_iter()
        .find(|special| {
            self.is_shape_extensions_class_export_with_provenance(expr, *special, provenance)
        })
    }
}
