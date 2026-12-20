/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use std::fmt::Debug;
use std::marker::PhantomData;

use crate::index::Idx;

/// A mapping from `Idx<K>` to `V`.
/// All the `Idx` values must be obtained from the same `Index`.
#[derive(Debug, Clone)]
pub struct IndexMap<K, V> {
    items: Vec<Option<V>>,
    phantom: PhantomData<K>,
}

impl<K, V> Default for IndexMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> IndexMap<K, V> {
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            items: Vec::with_capacity(capacity),
            phantom: PhantomData,
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, key: Idx<K>) -> Option<&V> {
        match self.items.get(key.idx()) {
            Some(Some(v)) => Some(v),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, key: Idx<K>) -> Option<&mut V> {
        match self.items.get_mut(key.idx()) {
            Some(Some(v)) => Some(v),
            _ => None,
        }
    }

    pub fn get_exists(&self, key: Idx<K>) -> &V {
        self.get(key).unwrap()
    }

    #[inline]
    pub fn insert(&mut self, key: Idx<K>, value: V) -> Option<V> {
        let i = key.idx();
        if i < self.items.len() {
            return self.items[i].replace(value);
        }
        // Most keys are filled in order. Only initialize holes for forward references.
        if i > self.items.len() {
            self.items.reserve(i + 1 - self.items.len());
            self.items.resize_with(i, || None);
        }
        self.items.push(Some(value));
        None
    }

    pub fn insert_if_missing(&mut self, key: Idx<K>, f: impl Fn() -> V) -> &mut V {
        if self.items.len() <= key.idx() {
            self.items.resize_with(key.idx() + 1, || None);
        }
        match &mut self.items[key.idx()] {
            Some(v) => v,
            v => {
                *v = Some(f());
                v.as_mut().unwrap()
            }
        }
    }

    #[expect(dead_code)] // Logically part of the API
    fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.items.iter_mut().filter_map(|v| v.as_mut())
    }

    pub fn iter(&self) -> impl Iterator<Item = (Idx<K>, &V)> {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.as_ref().map(|v| (Idx::new(i), v)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_and_fill_forward_references() {
        let mut map = IndexMap::<(), _>::with_capacity(2);
        assert_eq!(map.insert(Idx::new(0), 1), None);
        assert_eq!(map.insert(Idx::new(8), 2), None);
        assert_eq!(map.len(), 9);
        assert_eq!(map.get(Idx::new(4)), None);
        assert_eq!(map.insert(Idx::new(4), 3), None);
        assert_eq!(map.insert(Idx::new(8), 4), Some(2));
        assert_eq!(map.insert(Idx::new(9), 5), None);
        assert!(
            map.iter()
                .map(|(i, v)| (i.idx(), *v))
                .eq([(0, 1), (4, 3), (8, 4), (9, 5)])
        );
    }
}
