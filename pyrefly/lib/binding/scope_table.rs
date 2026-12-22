/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! The scopes of a module: one row for every scope that the binder creates, with its kind, the
//! range of the node that creates it, and its parent, the scope its code is evaluated in. Classes
//! keep their rows and class and function bodies the data that solving reads from them (see
//! `BodyScope`).

use std::iter;

use pyrefly_graph::index::Idx;
use ruff_text_size::TextRange;

use crate::binding::binding::KeyClass;
use crate::binding::binding::KeyLegacyTypeParams;

/// The kind of a scope in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopeTableKind {
    Module,
    Class,
    Function,
    Method,
    Lambda,
    Comprehension,
    /// The scope of the type parameters of a generic class, function or method. Definitions
    /// without type parameters have no row for it.
    Annotation,
    /// The scope of the type parameters and value of a `type` statement.
    TypeAlias,
}

impl ScopeTableKind {
    const ALL: [Self; 8] = [
        Self::Module,
        Self::Class,
        Self::Function,
        Self::Method,
        Self::Lambda,
        Self::Comprehension,
        Self::Annotation,
        Self::TypeAlias,
    ];
}

/// A scope in a module's `ScopeRows`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScopeId(u32);

/// The parent of a scope that has none, the module.
const NO_PARENT: u32 = (1 << 24) - 1;

#[derive(Clone, Copy, Debug)]
struct ScopeRow {
    range: TextRange,
    /// The parent's index in the top 24 bits, and the index of the kind in `ScopeTableKind::ALL`
    /// in the low 8.
    parent_and_kind: u32,
}

impl ScopeRow {
    fn new(range: TextRange, kind: ScopeTableKind, parent: Option<u32>) -> Self {
        let parent = parent.unwrap_or(NO_PARENT);
        assert!(parent <= NO_PARENT, "a module has fewer than 2^24 scopes");
        let kind = ScopeTableKind::ALL
            .iter()
            .position(|k| *k == kind)
            .expect("every kind is in `ScopeTableKind::ALL`") as u32;
        Self {
            range,
            parent_and_kind: parent << 8 | kind,
        }
    }

    fn kind(self) -> ScopeTableKind {
        ScopeTableKind::ALL[(self.parent_and_kind & 0xff) as usize]
    }

    fn parent(self) -> Option<u32> {
        let parent = self.parent_and_kind >> 8;
        (parent != NO_PARENT).then_some(parent)
    }

    fn with_parent(self, parent: Option<u32>) -> Self {
        Self::new(self.range, self.kind(), parent)
    }
}

/// The body of a class or function, from its first statement to its last. The decorators,
/// bases, signature and type parameters of the definition lie outside it.
#[derive(Debug)]
pub(crate) struct BodyScope {
    pub(crate) range: TextRange,
    /// The class whose body this is, or `None` for a function body.
    pub(crate) class: Option<Idx<KeyClass>>,
    /// The legacy type parameters of the definition, if it may have any.
    pub(crate) legacy_tparams: Option<Idx<KeyLegacyTypeParams>>,
    /// The index of the innermost body that contains this one.
    parent: Option<u32>,
}

/// The scope rows of a module as the binder creates them, in the order it creates them.
#[derive(Clone, Debug, Default)]
pub(crate) struct ScopeRows {
    rows: Vec<ScopeRow>,
    /// The row of each class, with the class, in source order.
    classes: Vec<(u32, Idx<KeyClass>)>,
    /// The row of the class whose statement has started but whose body scope is not pushed yet.
    reserved_class: Option<u32>,
}

impl ScopeRows {
    /// Record a scope created by the node at `range`, evaluated in `parent`.
    pub(crate) fn push(
        &mut self,
        range: TextRange,
        kind: ScopeTableKind,
        parent: Option<ScopeId>,
    ) -> ScopeId {
        if kind == ScopeTableKind::Class
            && let Some(row) = self.reserved_class.take()
        {
            debug_assert_eq!(self.rows[row as usize].range, range);
            self.rows[row as usize] = ScopeRow::new(range, kind, parent.map(|p| p.0));
            return ScopeId(row);
        }
        let id = ScopeId(self.rows.len() as u32);
        self.rows
            .push(ScopeRow::new(range, kind, parent.map(|p| p.0)));
        id
    }

    /// Record the class whose statement at `range` starts here, before its bases, which may need
    /// to find it, are bound. Its body scope takes the row when it is pushed.
    pub(crate) fn reserve_class(&mut self, range: TextRange, class: Idx<KeyClass>) {
        debug_assert!(
            self.reserved_class.is_none(),
            "class statements do not nest before their bodies"
        );
        let row = self.rows.len() as u32;
        self.rows
            .push(ScopeRow::new(range, ScopeTableKind::Class, None));
        self.classes.push((row, class));
        self.reserved_class = Some(row);
    }

    /// The innermost class whose statement contains `range`, among the classes recorded so far.
    pub(crate) fn enclosing_class_statement(&self, range: TextRange) -> Option<Idx<KeyClass>> {
        enclosing_class_statement(&self.rows, &self.classes, range)
    }
}

/// The innermost of `classes`, in source order, whose statement contains `range`. A class
/// statement includes the class's decorators, bases and type parameters, unlike its body.
fn enclosing_class_statement(
    rows: &[ScopeRow],
    classes: &[(u32, Idx<KeyClass>)],
    range: TextRange,
) -> Option<Idx<KeyClass>> {
    classes
        .iter()
        .rev()
        .find(|(row, _)| rows[*row as usize].range.contains_range(range))
        .map(|(_, class)| *class)
}

/// The bodies of classes and functions as the binder records them, in source order.
#[derive(Debug, Default)]
pub(crate) struct BodyScopes(Vec<BodyScope>);

impl BodyScopes {
    /// Record the body of a class or function that covers `range`.
    pub(crate) fn push(
        &mut self,
        range: TextRange,
        class: Option<Idx<KeyClass>>,
        legacy_tparams: Option<Idx<KeyLegacyTypeParams>>,
    ) {
        let scopes = &self.0;
        debug_assert!(
            scopes
                .last()
                .is_none_or(|scope| scope.range.start() <= range.start()),
            "bodies are recorded in source order"
        );
        let parent = iter::successors(scopes.len().checked_sub(1), |i| {
            scopes[*i].parent.map(|p| p as usize)
        })
        .find(|i| scopes[*i].range.contains_range(range))
        .map(|i| i as u32);
        self.0.push(BodyScope {
            range,
            class,
            legacy_tparams,
            parent,
        });
    }
}

/// Every scope of a module, sorted by the start of the node that creates it. Of the two scopes of a
/// generic definition, whose node is the same, the annotation scope comes first.
#[derive(Debug, Default)]
pub(crate) struct ScopeTable {
    rows: Box<[ScopeRow]>,
    /// The row of each class, with the class, in source order.
    classes: Box<[(u32, Idx<KeyClass>)]>,
    bodies: Box<[BodyScope]>,
}

impl ScopeTable {
    pub(crate) fn new(rows: ScopeRows, bodies: BodyScopes) -> Self {
        let ScopeRows { rows, classes, .. } = rows;
        let mut order: Vec<u32> = (0..rows.len() as u32).collect();
        order.sort_by_key(|i| {
            let row = rows[*i as usize];
            (row.range.start(), row.kind() != ScopeTableKind::Annotation)
        });
        let mut position = vec![0u32; rows.len()];
        for (new, old) in order.iter().enumerate() {
            position[*old as usize] = new as u32;
        }
        let rows = order
            .iter()
            .map(|old| {
                let row = rows[*old as usize];
                row.with_parent(row.parent().map(|p| position[p as usize]))
            })
            .collect();
        let classes = classes
            .into_iter()
            .map(|(row, class)| (position[row as usize], class))
            .collect();
        Self {
            rows,
            classes,
            bodies: bodies.0.into_boxed_slice(),
        }
    }

    /// The innermost class whose statement contains `range`.
    pub(crate) fn enclosing_class_statement(&self, range: TextRange) -> Option<Idx<KeyClass>> {
        enclosing_class_statement(&self.rows, &self.classes, range)
    }

    /// The class and function bodies that contain `range`, innermost first.
    pub(crate) fn body_scopes(&self, range: TextRange) -> impl Iterator<Item = &BodyScope> {
        // Bodies are recorded in source order and nest, so the last one that starts at or before
        // `range` is the innermost body around it, or a body nested in one of those.
        let scopes = &self.bodies;
        let last = scopes
            .partition_point(|scope| scope.range.start() <= range.start())
            .checked_sub(1);
        iter::successors(last, |i| scopes[*i].parent.map(|p| p as usize))
            .map(|i| &scopes[i])
            .filter(move |scope| scope.range.contains_range(range))
    }

    /// Every scope as its kind, the range of its node and its parent's index, for tests.
    #[cfg(test)]
    pub(crate) fn debug_rows(&self) -> Vec<(ScopeTableKind, TextRange, Option<usize>)> {
        self.rows
            .iter()
            .map(|row| (row.kind(), row.range, row.parent().map(|p| p as usize)))
            .collect()
    }
}
