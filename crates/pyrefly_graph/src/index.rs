/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use std::cmp::Ordering;
use std::fmt::Debug;
use std::hash::Hash;
use std::marker::PhantomData;
use std::num::NonZeroU32;

use dupe::Dupe;
use hashbrown::HashTable;
use hashbrown::hash_table::Entry;
use starlark_map::Hashed;
use starlark_map::StarlarkHashValue;

/// Small tables can search the keys directly without allocating an index.
const LINEAR_LIMIT: usize = 6;

/// Keys in insertion order. Cache the hash next to the index, not the key:
/// growing the hash table need not visit the keys, and an `Idx` lookup only
/// needs the densely packed keys.
#[derive(Clone, Debug)]
pub struct Index<K> {
    keys: Vec<K>,
    index: Option<Box<HashTable<(StarlarkHashValue, Idx<K>)>>>,
}

impl<K> Default for Index<K> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(PartialEq, Eq, Hash, Debug)]
pub struct Idx<K> {
    // We use a NonZero to have an optimized representation for Option<Idx>.
    // We treat it as 0-based, and inc/dec as we store.
    idx: NonZeroU32,
    phantom: PhantomData<K>,
}

impl<K> Clone for Idx<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K> Copy for Idx<K> {}

impl<K> Dupe for Idx<K> {}

impl<K: Eq> Ord for Idx<K> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.idx.cmp(&other.idx)
    }
}

impl<K: Eq> PartialOrd for Idx<K> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<K> Idx<K> {
    /// Should be used cautiously - make sure this is really a valid index first.
    pub fn new(idx: usize) -> Self {
        Idx {
            idx: NonZeroU32::new((idx + 1) as u32).unwrap(),
            phantom: PhantomData,
        }
    }

    pub fn idx(self) -> usize {
        (self.idx.get() - 1) as usize
    }
}

impl<K> Index<K> {
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            keys: Vec::with_capacity(capacity),
            index: (capacity > LINEAR_LIMIT).then(|| Box::new(HashTable::with_capacity(capacity))),
        }
    }

    pub fn items(&self) -> impl ExactSizeIterator<Item = (Idx<K>, &K)> {
        self.keys.iter().enumerate().map(|(i, k)| (Idx::new(i), k))
    }
}

impl<K: Eq + Hash> Index<K> {
    #[cold]
    fn build_index(&mut self) {
        let mut index = HashTable::with_capacity(self.keys.len() * 2);
        for (idx, key) in self.items() {
            let hash = StarlarkHashValue::new(key);
            index.insert_unique(hash.promote(), (hash, idx), |(hash, _)| hash.promote());
        }
        self.index = Some(Box::new(index));
    }

    pub fn insert(&mut self, key: K) -> Idx<K> {
        if let Some(index) = &mut self.index {
            let hash = StarlarkHashValue::new(&key);
            let entry = index.entry(
                hash.promote(),
                |&(h, idx)| h == hash && self.keys[idx.idx()] == key,
                |(h, _)| h.promote(),
            );
            match entry {
                Entry::Occupied(entry) => entry.get().1,
                Entry::Vacant(entry) => {
                    let idx = Idx::new(self.keys.len());
                    self.keys.push(key);
                    entry.insert((hash, idx));
                    idx
                }
            }
        } else {
            if let Some(i) = self.keys.iter().position(|k| *k == key) {
                return Idx::new(i);
            }
            let idx = Idx::new(self.keys.len());
            self.keys.push(key);
            if self.keys.len() > LINEAR_LIMIT {
                self.build_index();
            }
            idx
        }
    }

    pub fn key_to_idx(&self, k: &K) -> Option<Idx<K>> {
        self.key_to_idx_hashed(Hashed::new(k))
    }

    pub fn key_to_idx_hashed(&self, k: Hashed<&K>) -> Option<Idx<K>> {
        let key = *k.key();
        match &self.index {
            None => self.keys.iter().position(|x| x == key).map(Idx::new),
            Some(index) => index
                .find(k.hash().promote(), |&(h, idx)| {
                    h == k.hash() && &self.keys[idx.idx()] == key
                })
                .map(|&(_, idx)| idx),
        }
    }

    pub fn idx_to_key(&self, idx: Idx<K>) -> &K {
        &self.keys[idx.idx()]
    }
}

#[cfg(test)]
mod tests {
    use std::hash::Hasher;

    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    struct Colliding(usize);

    impl Hash for Colliding {
        fn hash<H: Hasher>(&self, state: &mut H) {
            0u32.hash(state);
        }
    }

    #[test]
    fn collisions_preserve_indices_across_growth() {
        for capacity in [0, 32] {
            let mut index = Index::with_capacity(capacity);
            for i in 0..128 {
                assert_eq!(index.key_to_idx(&Colliding(i)), None);
                assert_eq!(index.insert(Colliding(i)), Idx::new(i));
                assert_eq!(index.insert(Colliding(0)), Idx::new(0));
            }
            for i in (0..128).rev() {
                let idx = index.insert(Colliding(i));
                assert_eq!(idx, Idx::new(i));
                assert_eq!(index.idx_to_key(idx), &Colliding(i));
                assert_eq!(
                    index.key_to_idx_hashed(Hashed::new(&Colliding(i))),
                    Some(idx)
                );
            }
            assert!(index.items().map(|(_, k)| k.0).eq(0..128));
        }
    }

    #[test]
    fn test_index_insert_twice() {
        let mut index = Index::new();
        let idx1 = index.insert(1);
        let idx2 = index.insert(3);
        let idx3 = index.insert(1);
        assert_eq!(idx1, idx3);
        assert_ne!(idx1, idx2);
        assert_eq!(
            index.items().collect::<Vec<_>>(),
            vec![(idx1, &1), (idx2, &3)]
        );
    }
}
