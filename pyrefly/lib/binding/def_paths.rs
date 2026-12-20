/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use fxhash::FxHashMap;
use pyrefly_types::def_path::DefPath;
use ruff_python_ast::Identifier;
use ruff_python_ast::name::Name;
use ruff_text_size::TextRange;

/// The paths of the definitions of a module, as the binder reaches them in source order: the path
/// and index of each definition by the range of its name, and how many definitions with each name
/// the binder has reached so far in each scope.
#[derive(Debug, Default)]
pub(crate) struct DefPaths {
    paths: FxHashMap<TextRange, (DefPath, u32)>,
    counts: FxHashMap<(DefPath, Name), u32>,
}

impl DefPaths {
    /// The path of the next definition named `name` in the scope whose path is `scope`, and which of
    /// the definitions with that name in the scope it is, whatever their kinds.
    pub(crate) fn next(&mut self, scope: DefPath, name: &Identifier) -> (DefPath, u32) {
        let count = self.counts.entry((scope, name.id.clone())).or_insert(0);
        let index = *count;
        *count += 1;
        let path = scope.child(&name.id, index);
        self.paths.insert(name.range, (path, index));
        (path, index)
    }

    /// The path and index of the definition whose name is at `name`.
    pub(crate) fn get(&self, name: TextRange) -> Option<(DefPath, u32)> {
        self.paths.get(&name).copied()
    }
}

#[cfg(test)]
mod tests {
    use ruff_text_size::TextSize;

    use super::*;

    fn identifier(name: &str, start: u32) -> Identifier {
        Identifier::new(name, TextRange::at(TextSize::new(start), TextSize::new(1)))
    }

    #[test]
    fn test_paths_extend_the_paths_of_enclosing_scopes() {
        let mut paths = DefPaths::default();
        let top = DefPath::top_level();
        let a = identifier("A", 0);
        assert_eq!(paths.next(top, &a), (top.child("A", 0), 0));
        let (a_path, _) = paths.get(a.range).unwrap();
        assert_eq!(a_path, top.child("A", 0));
        assert_eq!(
            paths.next(a_path, &identifier("B", 4)),
            (a_path.child("B", 0), 0)
        );
    }

    /// Definitions are counted by scope and name, whatever their kinds, so a definition with
    /// another name or in another scope does not move the index of the next one.
    #[test]
    fn test_definitions_are_counted_by_scope_and_name() {
        let mut paths = DefPaths::default();
        let top = DefPath::top_level();
        let a_path = top.child("A", 0);
        let mut index = |scope, name, start| paths.next(scope, &identifier(name, start)).1;
        assert_eq!(index(top, "A", 0), 0);
        assert_eq!(index(top, "B", 2), 0);
        assert_eq!(index(a_path, "A", 4), 0);
        assert_eq!(index(top, "A", 6), 1);
    }
}
