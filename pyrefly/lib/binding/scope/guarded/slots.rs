/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! State shared by paths through a scope. An index belongs to the same entry on
//! every path. Forking copies a pointer, a write copies at most the path to one
//! entry, and an intersection skips shared subtrees. An entry can itself be a set
//! of slots, which one write then drops or replaces whole.

use std::sync::Arc;

#[derive(Debug, Clone)]
pub(super) struct Slots<T>(Option<Arc<Node<T>>>);

/// Split on the low bit first. Consecutive indices spread evenly, and each
/// descent consumes a bit, so recursion is bounded by the width of an index.
/// A single entry needs just one node regardless of how large its index is.
#[derive(Debug, Clone)]
enum Node<T> {
    Leaf(usize, T),
    Branch([Slots<T>; 2]),
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Clone> Slots<T> {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub(super) fn get(&self, id: usize) -> Option<&T> {
        match self.0.as_deref()? {
            Node::Leaf(i, entry) => (*i == id).then_some(entry),
            Node::Branch(children) => children[id % 2].get(id / 2),
        }
    }

    /// Write access to a present entry, copying only the nodes that another path shares.
    fn get_mut(&mut self, id: usize) -> Option<&mut T> {
        match Arc::make_mut(self.0.as_mut()?) {
            Node::Leaf(i, entry) => (*i == id).then_some(entry),
            Node::Branch(children) => children[id % 2].get_mut(id / 2),
        }
    }

    pub(super) fn set(&mut self, id: usize, entry: Option<T>) {
        let Some(root) = &mut self.0 else {
            self.0 = entry.map(|v| Arc::new(Node::Leaf(id, v)));
            return;
        };
        match Arc::make_mut(root) {
            Node::Leaf(i, old) if *i == id => {
                if let Some(value) = entry {
                    *old = value;
                } else {
                    self.0 = None;
                }
            }
            Node::Leaf(i, old) => {
                if let Some(value) = entry {
                    let mut children = [Self::default(), Self::default()];
                    children[*i % 2].set(*i / 2, Some(old.clone()));
                    children[id % 2].set(id / 2, Some(value));
                    self.0 = Some(Arc::new(Node::Branch(children)));
                }
            }
            Node::Branch(children) => {
                children[id % 2].set(id / 2, entry);
                if children.iter().all(Self::is_empty) {
                    self.0 = None;
                }
            }
        }
    }

    /// Whether both have the same storage, or none, and so the same entries.
    pub(super) fn is_shared_with(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    /// One of the entries, if there are any.
    pub(super) fn any(&self) -> Option<&T> {
        match self.0.as_deref()? {
            Node::Leaf(_, entry) => Some(entry),
            Node::Branch(children) => children.iter().find_map(Self::any),
        }
    }

    pub(super) fn visit(&self, f: &mut impl FnMut(&T)) {
        match self.0.as_deref() {
            Some(Node::Leaf(_, entry)) => f(entry),
            Some(Node::Branch(children)) => {
                for child in children {
                    child.visit(f);
                }
            }
            None => {}
        }
    }

    /// Keep common keys. `combine` updates the left value and returns whether
    /// to keep it (an intersection of two buckets may itself be empty).
    /// Combining a value with itself must leave it unchanged, since shared nodes are skipped.
    pub(super) fn intersect(&mut self, other: &Self, combine: fn(&mut T, &T) -> bool) {
        let Some(right) = &other.0 else {
            self.0 = None;
            return;
        };
        let Some(left) = &mut self.0 else { return };
        if Arc::ptr_eq(left, right) {
            return;
        }
        match (Arc::make_mut(left), right.as_ref()) {
            (Node::Leaf(i, a), _) => {
                if !other.get(*i).is_some_and(|b| combine(a, b)) {
                    self.0 = None;
                }
            }
            (Node::Branch(children), Node::Leaf(i, b)) => {
                self.0 = children[*i % 2]
                    .get(*i / 2)
                    .cloned()
                    .and_then(|mut a| combine(&mut a, b).then(|| Arc::new(Node::Leaf(*i, a))));
            }
            (Node::Branch(a), Node::Branch(b)) => {
                for (child, rhs) in a.iter_mut().zip(b) {
                    child.intersect(rhs, combine);
                }
                if a.iter().all(Self::is_empty) {
                    self.0 = None;
                }
            }
        }
    }
}

impl<T: Clone> Slots<Slots<T>> {
    /// Change the entries at `id` with `f`. An entry with no entries of its own is absent.
    pub(super) fn change(&mut self, id: usize, f: impl FnOnce(&mut Slots<T>)) {
        if let Some(entries) = self.get_mut(id) {
            f(entries);
            if entries.is_empty() {
                self.set(id, None);
            }
        } else {
            let mut entries = Slots::default();
            f(&mut entries);
            if !entries.is_empty() {
                self.set(id, Some(entries));
            }
        }
    }

    /// Replace the entries of the keys that both have with what `f` returns for them. This visits
    /// only the subtrees that both have, and shares those that stay the same.
    pub(super) fn change_common<U: Clone>(
        &self,
        other: &Slots<U>,
        f: &mut impl FnMut(&Slots<T>, &U) -> Slots<T>,
    ) -> Self {
        let (Some(node), Some(other_node)) = (self.0.as_deref(), other.0.as_deref()) else {
            return self.clone();
        };
        let id = match (node, other_node) {
            (Node::Branch(children), Node::Branch(others)) => {
                let changed = [0, 1].map(|i| children[i].change_common(&others[i], f));
                return if changed.iter().all(Self::is_empty) {
                    Self(None)
                } else if changed
                    .iter()
                    .zip(children)
                    .all(|(a, b)| a.is_shared_with(b))
                {
                    self.clone()
                } else {
                    Self(Some(Arc::new(Node::Branch(changed))))
                };
            }
            (Node::Leaf(id, _), _) | (_, Node::Leaf(id, _)) => *id,
        };
        let mut result = self.clone();
        if let Some(entries) = self.get(id)
            && let Some(other) = other.get(id)
        {
            let changed = f(entries, other);
            if !changed.is_shared_with(entries) {
                result.set(id, (!changed.is_empty()).then_some(changed));
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::binding::scope::guarded::slots::Node;
    use crate::binding::scope::guarded::slots::Slots;

    #[test]
    fn snapshots_share_unchanged_slots() {
        let mut base = Slots::default();
        for id in 0..1024 {
            base.set(id, Some(id));
        }
        let mut branch = base.clone();
        branch.set(3, None);
        branch.set(5, Some(50));
        assert_eq!(base.get(3), Some(&3));
        assert_eq!(base.get(5), Some(&5));
        assert_eq!(branch.get(3), None);

        // Only the odd slots changed. Even slots shouldn't be copied or visited at the join.
        let even = |slots: &Slots<usize>| match slots.0.as_deref().unwrap() {
            Node::Branch(children) => Arc::as_ptr(children[0].0.as_ref().unwrap()),
            Node::Leaf(..) => panic!("expected more than one slot"),
        };
        assert_eq!(even(&branch), even(&base));
        branch.intersect(&base, |a, b| {
            assert_eq!((*b) % 2, 1);
            if a != b {
                *a += *b;
            }
            true
        });
        assert_eq!(branch.get(3), None);
        assert_eq!(branch.get(5), Some(&55));
        assert_eq!(even(&branch), even(&base));
    }

    #[test]
    fn intersection_matches_independently_built_paths() {
        // The two paths can have the same entries with different trees after deletion.
        let mut one = Slots::default();
        let mut many = Slots::default();
        one.set(1, Some(2));
        many.set(1, Some(3));
        many.set(1 + (1 << 20), Some(4));
        many.set(1 + (1 << 20), None);
        for (mut left, right, expected) in [(one.clone(), &many, 23), (many.clone(), &one, 32)] {
            left.intersect(right, |a, b| {
                if a != b {
                    *a = *a * 10 + *b;
                }
                true
            });
            let mut seen = Vec::new();
            left.visit(&mut |value| seen.push(*value));
            assert_eq!(seen, [expected]);
            left.intersect(right, |a, b| a == b);
            assert!(left.is_empty());
        }
    }
    #[test]
    fn changing_common_entries_shares_the_others() {
        let build = |ids: &[usize]| {
            let mut slots = Slots::default();
            for id in ids {
                slots.change(*id, |entries| entries.set(0, Some(*id)));
            }
            slots
        };
        let all: Vec<_> = (0..64).collect();
        let slots = build(&all);
        for ids in [vec![], vec![5], vec![5, 100], vec![1, 9, 33, 64], all] {
            let other = build(&ids);
            let mut visited = Vec::new();
            let same = slots.change_common(&other, &mut |entries, _| {
                visited.push(*entries.any().unwrap());
                entries.clone()
            });
            visited.sort_unstable();
            assert!(visited.iter().eq(ids.iter().filter(|id| **id < 64)));
            assert!(same.is_shared_with(&slots));

            let removed = slots.change_common(&other, &mut |_, _| Slots::default());
            let mut left = Vec::new();
            removed.visit(&mut |entries| left.push(*entries.any().unwrap()));
            left.sort_unstable();
            assert!(left.into_iter().eq((0..64).filter(|id| !ids.contains(id))));
            assert!(
                removed.get(5).is_none()
                    || removed
                        .get(5)
                        .is_some_and(|entries| { entries.is_shared_with(slots.get(5).unwrap()) })
            );
        }
    }
}
