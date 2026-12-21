/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Which operations may raise, decided from syntax alone, for the `except` clauses and `finally`
//! bodies that see the state where they do (see `RaisePoint`).
//!
//! `raise_flags` states the choice for every kind of expression, and `Op::records` for every
//! operation, so that each choice is one arm.

use ruff_python_ast::CmpOp;
use ruff_python_ast::Expr;
use ruff_python_ast::ExprContext;
use ruff_python_ast::ExprList;
use ruff_python_ast::ExprTuple;
use ruff_python_ast::Pattern;
use ruff_python_ast::UnaryOp;
use ruff_python_ast::visitor::Visitor;
use ruff_python_ast::visitor::walk_expr;

/// How an operation may raise once its operands are evaluated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Raise {
    /// It cannot raise.
    Never,
    /// It may raise.
    Certain,
    /// It reads or deletes an attribute, which raises only when the attribute is missing (see
    /// `RaiseKind::Assumed`).
    Assumed,
}

/// What evaluating an expression may raise.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RaiseFlags {
    /// How the expression's own operation may raise once its operands are evaluated. A construct
    /// that tests the truth of an operand records that test where it runs instead (see
    /// `truth_tested_operands`).
    pub(crate) operation: Raise,
    /// Whether testing the truth of the expression's value may raise, by calling `__bool__` or
    /// `__len__`.
    pub(crate) truth_test: bool,
}

impl RaiseFlags {
    /// A constant, whose truth is known.
    const CONSTANT: Self = Self {
        operation: Raise::Never,
        truth_test: false,
    };

    /// A value whose truth test may raise.
    fn value(operation: Raise) -> Self {
        Self {
            operation,
            truth_test: true,
        }
    }

    /// A store or a deletion, whose value is not tested.
    fn store(may_raise: bool) -> Self {
        Self {
            operation: if may_raise {
                Raise::Certain
            } else {
                Raise::Never
            },
            truth_test: false,
        }
    }
}

/// What evaluating `e` may raise. A target (`ExprContext::Store`) stands for its store, and a
/// deleted target (`ExprContext::Del`) for its deletion.
pub(crate) fn raise_flags(e: &Expr) -> RaiseFlags {
    match e {
        // Loading a constant cannot raise.
        Expr::NumberLiteral(_)
        | Expr::StringLiteral(_)
        | Expr::BytesLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::NoneLiteral(_)
        | Expr::EllipsisLiteral(_) => RaiseFlags::CONSTANT,
        // A sign on a number is part of the constant.
        Expr::UnaryOp(x)
            if matches!(x.op, UnaryOp::USub | UnaryOp::UAdd)
                && x.operand.is_number_literal_expr() =>
        {
            RaiseFlags::CONSTANT
        }
        // `not` tests the truth of its operand, so it raises when that test does. Its value is
        // considered to raise when its operand's does, since the test of a `not` in a condition
        // is the test of its operand (see `BindingsBuilder::bind_test`).
        Expr::UnaryOp(x) if x.op == UnaryOp::Not => {
            let operand = raise_flags(&x.operand).truth_test;
            RaiseFlags {
                operation: if operand {
                    Raise::Certain
                } else {
                    Raise::Never
                },
                truth_test: operand,
            }
        }
        // Any other unary operator calls a method of its operand.
        Expr::UnaryOp(_) => RaiseFlags::value(Raise::Certain),
        // An identity comparison calls nothing, and gives a `bool`.
        Expr::Compare(x)
            if x.ops
                .iter()
                .all(|op| matches!(op, CmpOp::Is | CmpOp::IsNot)) =>
        {
            RaiseFlags::CONSTANT
        }
        // Any other comparison calls a comparison method, which may return any value.
        Expr::Compare(_) => RaiseFlags::value(Raise::Certain),
        // `and` and `or` give one of their operands, and test the truth of the others where each
        // is evaluated (see `truth_tested_operands`).
        Expr::BoolOp(x) => RaiseFlags {
            operation: Raise::Never,
            truth_test: x.values.iter().any(|value| raise_flags(value).truth_test),
        },
        // A walrus binds a name and gives its value.
        Expr::Named(x) => RaiseFlags {
            operation: Raise::Never,
            truth_test: raise_flags(&x.value).truth_test,
        },
        // A conditional expression tests its condition where it is evaluated (see
        // `truth_tested_operands`), and gives either branch. Its value's truth test is considered
        // to raise.
        Expr::If(_) => RaiseFlags::value(Raise::Never),
        // A call, an operator, `await` and `yield` run code that may raise, and unpacking an
        // iterable into a call or a display iterates it.
        Expr::Call(_) | Expr::BinOp(_) | Expr::Await(_) | Expr::Yield(_) | Expr::YieldFrom(_) => {
            RaiseFlags::value(Raise::Certain)
        }
        Expr::Starred(x) => match x.ctx {
            // A starred target's items are counted where its unpacking is (see `Op::Unpacking`).
            ExprContext::Store => RaiseFlags::store(false),
            ExprContext::Load | ExprContext::Del | ExprContext::Invalid => {
                RaiseFlags::value(Raise::Certain)
            }
        },
        // Formatting an interpolated value calls `__format__`.
        Expr::FString(x) => RaiseFlags::value(
            if x.value.elements().any(|element| element.is_interpolation()) {
                Raise::Certain
            } else {
                Raise::Never
            },
        ),
        // A template string calls the functions that make its parts.
        Expr::TString(_) => RaiseFlags::value(Raise::Certain),
        // Hashing an item that is not a literal calls its `__hash__`.
        Expr::Set(x) => RaiseFlags::value(if x.elts.iter().all(is_literal) {
            Raise::Never
        } else {
            Raise::Certain
        }),
        // Hashing a key that is not a literal calls its `__hash__`, and `**` unpacks a mapping.
        Expr::Dict(x) => RaiseFlags::value(
            if x.items
                .iter()
                .all(|item| item.key.as_ref().is_some_and(is_literal))
            {
                Raise::Never
            } else {
                Raise::Certain
            },
        ),
        Expr::List(ExprList {
            ctx: ExprContext::Store,
            ..
        })
        | Expr::Tuple(ExprTuple {
            ctx: ExprContext::Store,
            ..
        }) => RaiseFlags::store(Op::Unpacking.records()),
        // Building a display, a slice, a function or a comprehension calls nothing. A
        // comprehension's fetches of items are raise points of their own (see
        // `BindingsBuilder::bind_comprehensions`).
        Expr::List(_)
        | Expr::Tuple(_)
        | Expr::Slice(_)
        | Expr::Lambda(_)
        | Expr::ListComp(_)
        | Expr::SetComp(_)
        | Expr::DictComp(_)
        | Expr::Generator(_) => RaiseFlags::value(Raise::Never),
        Expr::Attribute(x) => match x.ctx {
            ExprContext::Store => RaiseFlags::store(Op::AttributeStore.records()),
            // Reading or deleting an attribute raises when it is missing.
            ExprContext::Load | ExprContext::Del | ExprContext::Invalid => {
                RaiseFlags::value(Raise::Assumed)
            }
        },
        Expr::Subscript(x) => match x.ctx {
            ExprContext::Store => RaiseFlags::store(Op::ItemStore.records()),
            // Reading or deleting an item calls `__getitem__` or `__delitem__`.
            ExprContext::Load | ExprContext::Del | ExprContext::Invalid => {
                RaiseFlags::value(Raise::Certain)
            }
        },
        Expr::Name(x) => match x.ctx {
            // Diagnose unbound names at the use. For flow, assume the operation succeeds:
            // an unbound name does not send a path to a handler or cut off later operations.
            ExprContext::Load => RaiseFlags::value(Raise::Never),
            ExprContext::Del => RaiseFlags::CONSTANT,
            // Storing a name in a function or a module cannot raise. A class body stores a name in
            // its namespace (see `Op::ClassNamespaceStore`).
            ExprContext::Store | ExprContext::Invalid => RaiseFlags::CONSTANT,
        },
        // An IPython escape command is not evaluated.
        Expr::IpyEscapeCommand(_) => RaiseFlags::CONSTANT,
    }
}

/// The operands of `e` whose truth it tests before it gives a value: every operand of `and` and
/// `or` but the last, and the condition of a conditional expression. Each is tested where it is
/// evaluated.
pub(crate) fn truth_tested_operands(e: &Expr) -> &[Expr] {
    match e {
        Expr::BoolOp(x) => x.values.split_last().map_or(&[], |(_, rest)| rest),
        Expr::If(x) => std::slice::from_ref(&x.test),
        _ => &[],
    }
}

/// Whether evaluating `e` or testing its truth can raise on a loop's back edge.
pub(crate) fn condition_raises(e: &Expr) -> bool {
    struct Walk(bool);
    impl<'a> Visitor<'a> for Walk {
        fn visit_expr(&mut self, e: &'a Expr) {
            self.0 |= raise_flags(e).operation != Raise::Never
                || truth_tested_operands(e)
                    .iter()
                    .any(|operand| raise_flags(operand).truth_test);
            if !self.0 {
                walk_expr(self, e);
            }
        }
    }
    let mut walk = Walk(raise_flags(e).truth_test);
    walk.visit_expr(e);
    walk.0
}

/// Whether `e` loads a constant: a literal, or a number with a sign.
pub(crate) fn is_literal(e: &Expr) -> bool {
    match e {
        Expr::NumberLiteral(_)
        | Expr::StringLiteral(_)
        | Expr::BytesLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::NoneLiteral(_)
        | Expr::EllipsisLiteral(_) => true,
        Expr::UnaryOp(x) => {
            matches!(x.op, UnaryOp::USub | UnaryOp::UAdd) && x.operand.is_number_literal_expr()
        }
        _ => false,
    }
}

/// Whether iterating `iterable` and fetching its items cannot raise: it is a display of literals,
/// iterated without `async`. Storing an item to a target raises on its own (see `raise_flags`).
pub(crate) fn iteration_cannot_raise(is_async: bool, iterable: &Expr) -> bool {
    !is_async
        && match iterable {
            Expr::Tuple(x) => x.elts.iter().all(is_literal),
            Expr::List(x) => x.elts.iter().all(is_literal),
            _ => false,
        }
}

/// Whether matching this pattern could raise.
///
/// A capture or wildcard binds without inspecting the subject, and a singleton pattern compares
/// with `is`. Every other pattern can run user code — `__eq__` for a value, `isinstance` and
/// attribute reads for a class pattern — and so can raise.
pub(crate) fn pattern_may_raise(x: &Pattern) -> bool {
    match x {
        Pattern::MatchAs(x) => x.pattern.as_deref().is_some_and(pattern_may_raise),
        Pattern::MatchSingleton(_) => false,
        Pattern::MatchOr(x) => x.patterns.iter().any(pattern_may_raise),
        Pattern::MatchValue(_)
        | Pattern::MatchSequence(_)
        | Pattern::MatchMapping(_)
        | Pattern::MatchClass(_)
        | Pattern::MatchStar(_) => true,
    }
}

/// An operation that may raise where it runs, which `Scopes::raise_point` records for the `try`
/// statements whose blocks see the state there. An `except` clause that only operations that do
/// not record a point reach is dead: it does not see the writes before them, and the code after
/// the `try` statement does not see its writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    /// An expression's own operation, once its operands are evaluated (see `raise_flags`, and
    /// `BindingsBuilder::ensure_type_impl` for a type expression).
    Expression(Raise),
    /// Testing the truth of a value whose test may raise (see `RaiseFlags::truth_test`).
    TruthTest,
    /// Fetching the next item of an iterator whose iteration may raise, for a `for` loop's or a
    /// comprehension's target (see `iteration_cannot_raise`).
    Fetch,
    /// Testing a loop's condition again, or fetching its next item, on a path back to its head.
    LoopRetest,
    /// Storing an attribute, which calls `__setattr__` or a descriptor's `__set__`.
    AttributeStore,
    /// Storing an item, which calls `__setitem__`.
    ItemStore,
    /// Unpacking a value into several targets, which raises when it has the wrong number of
    /// items.
    Unpacking,
    /// An augmented assignment's read of an item. Its read of an attribute raises as an
    /// attribute's read does.
    AugmentedRead,
    /// An augmented assignment's operator.
    AugmentedOperator,
    /// Storing a name in a class body, which calls the namespace's `__setitem__`.
    ClassNamespaceStore,
    /// Applying the decorators of a `def` or a `class` statement, which calls them.
    Decorator,
    /// Creating a class, which calls its metaclass.
    MetaclassCall,
    /// Calling a special form whose own binder binds the call.
    SpecialFormCall,
    /// Importing a module.
    Import,
    /// Importing a name of a `from` import, after the names before it are bound.
    FromImportName,
    /// Entering a context manager.
    WithEnter,
    /// Exiting the context managers of a `with` statement, on any way out of its body.
    WithExit,
    /// Matching a pattern that runs code (see `pattern_may_raise`).
    Pattern,
    /// A failing `assert`.
    FailingAssert,
    /// A `raise` statement.
    Raise,
    /// The end of a `finally` body that an exception ran.
    Reraise,
}

impl Op {
    /// Whether the operation records a raise point. Pyrefly ignores a raise only where it is
    /// rare, as measured on real code.
    pub(crate) fn records(self) -> bool {
        match self {
            Op::Expression(raise) => raise != Raise::Never,
            // Testing the truth of a value calls its `__bool__` or `__len__`.
            Op::TruthTest => true,
            // Fetching an item calls the iterator's `__next__`.
            Op::Fetch => true,
            // The loop's condition runs again, or its next item is fetched, on every path back to
            // its head, in the state that path leaves.
            Op::LoopRetest => true,
            // A store calls `__setattr__` or a descriptor's `__set__`, which raise for a read-only
            // property, a frozen class or `__slots__`, and code catches that around the store.
            Op::AttributeStore => true,
            // `__setitem__` raises for an unhashable key or an immutable container, and code
            // catches that around the store.
            Op::ItemStore => true,
            // Unpacking raises when the number of items differs, which code uses to validate its
            // input: `try: key, value = pair except ValueError: ...`.
            Op::Unpacking => true,
            // Reading the item calls `__getitem__`.
            Op::AugmentedRead => true,
            // The operator calls the target's in-place method or the binary operator's.
            Op::AugmentedOperator => true,
            // Intentionally unsound: a class body's namespace is a `dict` unless its metaclass's
            // `__prepare__` returns another mapping, so a store there is assumed not to raise.
            Op::ClassNamespaceStore => false,
            // Applying a decorator calls it.
            Op::Decorator => true,
            // Creating a class calls its metaclass and the bases' `__init_subclass__`.
            Op::MetaclassCall => true,
            // A special form is a call.
            Op::SpecialFormCall => true,
            // Importing a module runs it, and raises `ImportError` when it is missing.
            Op::Import => true,
            // Each name of a `from` import raises `ImportError` after the names before it are
            // bound, as each module of an `import` statement does.
            Op::FromImportName => true,
            // Entering a context manager calls its `__enter__`.
            Op::WithEnter => true,
            // Exiting a context manager calls its `__exit__`.
            Op::WithExit => true,
            // Matching a value or a class pattern calls `__eq__` or `__instancecheck__`, and a
            // sequence or a mapping pattern calls the subject's methods.
            Op::Pattern => true,
            // A failing `assert` raises `AssertionError`.
            Op::FailingAssert => true,
            // A `raise` statement raises.
            Op::Raise => true,
            // The exception that ran a `finally` body raises again from its end.
            Op::Reraise => true,
        }
    }
}
