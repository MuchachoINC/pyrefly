/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Correlations between tests and the names initialized or assigned under them.
//!
//! A scope interns its facts, so paths that establish the same fact agree on its id. Each path
//! records the facts it holds in trees that it shares with the paths it forked from until one of
//! them changes (see `Slots`).
//!
//! The facts of a path form groups. A group has the facts about one name under one test, one for
//! each value of the guard that the path still knows about. A path indexes its groups twice. The
//! index by guard has only the facts that still hold, so narrows, merges and deletions never visit
//! any others. The index by name is for finding the groups of a deleted name. It may also have
//! facts that no longer hold, so that writing a guard can drop all of the guard's groups at once.

mod slots;

use std::hash::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;

use ruff_python_ast::name::Name;
use starlark_map::Hashed;
use starlark_map::small_set::SmallSet;

use crate::binding::narrow::AtomicNarrowOp;
use crate::binding::narrow::NarrowOp;
use crate::binding::narrow::NarrowOps;
use crate::binding::scope::FlowIdx;
use crate::binding::scope::GuardedValue;
use crate::binding::scope::Scope;
use crate::binding::scope::StaticStyle;
use crate::binding::scope::flow::NameId;
use crate::binding::scope::guarded::slots::Slots;

/// A value test of a name (see `AtomicNarrowOp::value_test_key`).
#[derive(Debug, Clone)]
struct GuardTest {
    guard: NameId,
    op: AtomicNarrowOp,
}

impl PartialEq for GuardTest {
    fn eq(&self, other: &Self) -> bool {
        self.guard == other.guard && self.op.is_same_value_test(&other.op)
    }
}

impl Eq for GuardTest {}

impl Hash for GuardTest {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.guard.hash(state);
        // A set hashes to the low bits of its keys, which are zero in every float with a whole
        // value, so mix the bits first.
        let mut mixed = DefaultHasher::new();
        self.op.value_test_key().hash(&mut mixed);
        mixed.finish().hash(state);
    }
}

/// `name` is initialized whenever `test` holds for `guard`, as long as `guard` still has
/// the value `guard_value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GuardedInitialization {
    guard: NameId,
    /// The index of the test in `FactTable::tests`.
    test: usize,
    guard_value: FlowIdx,
    name: NameId,
}

/// Every test and fact that some path of a scope has established, by id.
#[derive(Debug, Clone, Default)]
pub(super) struct FactTable {
    tests: SmallSet<GuardTest>,
    facts: SmallSet<GuardedInitialization>,
}

impl FactTable {
    fn fact(&self, id: usize) -> GuardedInitialization {
        *self
            .facts
            .get_index(id)
            .expect("a path only holds the scope's facts")
    }

    /// Add to `tests` those tests of `guard` that `op` contains and may imply.
    fn add_tests(&self, guard: NameId, op: &NarrowOp, tests: &mut Vec<usize>) {
        match op {
            NarrowOp::Atomic(None, op) => {
                if op.value_test_key().is_some() {
                    let op = op.clone();
                    tests.extend(self.tests.get_index_of(&GuardTest { guard, op }));
                }
            }
            NarrowOp::And(ops) => {
                for op in ops {
                    self.add_tests(guard, op, tests);
                }
            }
            // A test implied by every alternative is implied by the first one.
            NarrowOp::Or(ops) => {
                if let Some(op) = ops.first() {
                    self.add_tests(guard, op, tests);
                }
            }
            NarrowOp::JoinBranch(_) | NarrowOp::Atomic(Some(_), _) => {}
        }
    }

    /// The tests of `guard` that `op` guarantees, each once.
    fn implied_tests(&self, guard: NameId, op: &NarrowOp) -> Vec<usize> {
        let mut tests = Vec::new();
        self.add_tests(guard, op, &mut tests);
        tests.sort_unstable();
        tests.dedup();
        tests.retain(|test| {
            let test = self
                .tests
                .get_index(*test)
                .expect("the test was just found");
            op.implies(&test.op)
        });
        tests
    }
}

/// A fact that a path holds.
#[derive(Debug, Clone, Copy)]
struct HeldFact {
    /// The fact's index in `FactTable::facts`.
    id: usize,
    /// The branch value, if the fact also justifies type narrowing.
    value: Option<GuardedValue>,
}

/// The facts about one name under one test, by id. Never empty.
type Group = Slots<HeldFact>;

/// Keep the facts that both paths have, each with its value if the paths agree on it.
fn intersect_groups(groups: &mut Slots<Group>, other: &Slots<Group>) -> bool {
    groups.intersect(other, |group, other| {
        group.intersect(other, |held, other| {
            if held.value != other.value {
                held.value = None;
            }
            true
        });
        !group.is_empty()
    });
    !groups.is_empty()
}

/// A set of facts.
#[derive(Debug, Clone, Default)]
struct FactSet {
    /// The facts of the set, by guard, test and name.
    by_guard: Slots<Slots<Slots<Group>>>,
    /// The same facts by name, guard and test. `GuardedFacts::live` may also have some here that
    /// writes to their guards or merges removed.
    by_name: Slots<Slots<Slots<Group>>>,
}

impl FactSet {
    /// The group that `fact` belongs to, whether or not it has `fact`.
    fn group(&self, fact: GuardedInitialization) -> Option<&Group> {
        self.by_guard
            .get(fact.guard.index())?
            .get(fact.test)?
            .get(fact.name.index())
    }

    fn set_group(&mut self, fact: GuardedInitialization, group: Group) {
        let (guard, name) = (fact.guard.index(), fact.name.index());
        self.by_guard.change(guard, |tests| {
            tests.change(fact.test, |names| names.set(name, Some(group.clone())))
        });
        self.by_name.change(name, |guards| {
            guards.change(guard, |tests| tests.set(fact.test, Some(group)))
        });
    }

    fn insert(&mut self, fact: GuardedInitialization, held: HeldFact) {
        let mut group = self.group(fact).cloned().unwrap_or_default();
        group.set(held.id, Some(held));
        self.set_group(fact, group);
    }

    /// Remove the facts about `name`. However many facts about it `by_name` has that no longer
    /// hold, this takes no longer than a visit of those that do.
    fn delete(&mut self, name: NameId) {
        let name = name.index();
        if let Some(guards) = self.by_name.get(name).cloned() {
            self.by_name.set(name, None);
            self.by_guard = self.by_guard.change_common(&guards, &mut |tests, old| {
                tests.change_common(old, &mut |names, _| {
                    let mut names = names.clone();
                    if names.get(name).is_some() {
                        names.set(name, None);
                    }
                    names
                })
            });
        }
    }
}

/// The guarded facts of a path.
#[derive(Debug, Clone, Default)]
pub(super) struct GuardedFacts {
    live: FactSet,
    /// The facts of `live`, with the same values, whose test a narrow has guaranteed on every path
    /// to this point. Their names are initialized here, so they outlive the value of their guard.
    /// A group here lacks the facts that the one in `live` gained since the narrow.
    active: FactSet,
}

impl GuardedFacts {
    fn insert(&mut self, id: usize, fact: GuardedInitialization, value: Option<GuardedValue>) {
        let held = HeldFact { id, value };
        if let Some(group) = self.live.group(fact)
            && let Some(old) = group.get(id)
        {
            // A branch that only reads a name keeps the value an earlier branch assigned.
            if value.is_none() || value == old.value {
                return;
            }
            if let Some(active) = self.active.group(fact)
                && active.get(id).is_some()
            {
                self.active.insert(fact, held);
            }
        }
        self.live.insert(fact, held);
    }

    /// Keep the facts that both paths have, active only if they are active on both.
    pub(super) fn intersect(&mut self, other: &Self) {
        // `live.by_name` already has every fact that is left, since this path had them all. The
        // facts in it that no longer hold would make the paths' indexes slow to compare.
        for (index, other) in [
            (&mut self.live.by_guard, &other.live.by_guard),
            (&mut self.active.by_guard, &other.active.by_guard),
            (&mut self.active.by_name, &other.active.by_name),
        ] {
            index.intersect(other, |groups, other| {
                groups.intersect(other, intersect_groups);
                !groups.is_empty()
            });
        }
    }

    /// Forget the facts that depend on the previous value of `guard`: all but the active ones.
    pub(super) fn write_guard(&mut self, guard: NameId) {
        let guard = guard.index();
        if self.live.by_guard.get(guard).is_some() {
            let active = self.active.by_guard.get(guard).cloned();
            self.live.by_guard.set(guard, active);
        }
    }

    /// Forget the facts that depend on `name`, which the path deletes.
    pub(super) fn delete(&mut self, name: NameId) {
        self.write_guard(name);
        self.live.delete(name);
        self.active.delete(name);
    }

    /// The groups under a test of `guard`, each with one of its facts.
    fn groups(
        &self,
        table: &FactTable,
        guard: NameId,
        test: usize,
    ) -> Vec<(GuardedInitialization, Group)> {
        let mut groups = Vec::new();
        if let Some(tests) = self.live.by_guard.get(guard.index())
            && let Some(names) = tests.get(test)
        {
            names.visit(&mut |group| {
                let held = group.any().expect("a group is not empty");
                groups.push((table.fact(held.id), group.clone()));
            });
        }
        groups
    }

    /// Record that a narrow has guaranteed the test of a group of `live`, which has `fact`.
    fn activate(&mut self, fact: GuardedInitialization, group: &Group) {
        let active = self.active.group(fact);
        if !active.is_some_and(|active| active.is_shared_with(group)) {
            self.active.set_group(fact, group.clone());
        }
    }

    pub(super) fn has_active(&self) -> bool {
        !self.active.by_name.is_empty()
    }

    /// Whether an active fact shows that `name` is initialized.
    pub(super) fn is_active(&self, name: NameId) -> bool {
        self.active.by_name.get(name.index()).is_some()
    }
}

impl Scope {
    /// Record that each of `names` is initialized whenever `op`, a value test, holds for `guard`,
    /// while `guard` has the value `guard_value`. A name comes with its branch value, if the fact
    /// also justifies type narrowing.
    pub(super) fn add_guarded_initializations(
        &mut self,
        guard: &Name,
        op: AtomicNarrowOp,
        guard_value: FlowIdx,
        names: impl IntoIterator<Item = (Name, Option<GuardedValue>)>,
    ) {
        let flow = &mut self.flow;
        let guard = flow.intern(Hashed::new(guard));
        let test = GuardTest { guard, op };
        let tests = &mut flow.fact_table.tests;
        let test = tests.get_index_of(&test).unwrap_or_else(|| {
            tests.insert(test);
            tests.len() - 1
        });
        for (name, value) in names {
            let fact = GuardedInitialization {
                guard,
                test,
                guard_value,
                name: flow.intern(Hashed::new(&name)),
            };
            let facts = &mut flow.fact_table.facts;
            let id = facts.get_index_of(&fact).unwrap_or_else(|| {
                facts.insert(fact);
                facts.len() - 1
            });
            flow.facts.guarded_initializations.insert(id, fact, value);
        }
    }

    /// Activate initialization facts and narrow unchanged assignments to their branch values.
    pub(super) fn apply_guarded_initializations(&mut self, narrow_ops: &NarrowOps) -> NarrowOps {
        let mut implied = NarrowOps::new();
        let facts = &self.flow.facts.guarded_initializations;
        if facts.live.by_guard.is_empty() {
            return implied;
        }
        let mut values = Vec::new();
        for (guard, (op, range)) in &narrow_ops.0 {
            // Calls can replace captured names without changing their flow bindings.
            if self.captured_writes.contains(guard) {
                continue;
            }
            let Some(guard_id) = self.flow.id(Hashed::new(guard)) else {
                continue;
            };
            let facts = &self.flow.facts.guarded_initializations;
            if facts.live.by_guard.get(guard_id.index()).is_none() {
                continue;
            }
            for test in self.flow.fact_table.implied_tests(guard_id, op) {
                let facts = &self.flow.facts.guarded_initializations;
                for (fact, group) in facts.groups(&self.flow.fact_table, guard_id, test) {
                    let name = self.flow.name(fact.name);
                    if self.captured_writes.contains(name) {
                        continue;
                    }
                    // Read-only captures can establish initialization.
                    // Type narrows require local values.
                    if [guard, name].into_iter().all(|name| {
                        self.stat.0.get(name).is_some_and(|info| {
                            !matches!(info.style, StaticStyle::MutableCapture(_))
                        })
                    }) && let Some(current) = self.flow_value(Hashed::new(name))
                    {
                        group.visit(&mut |held| {
                            if let Some(value) = held.value
                                && value.merged_value == current.idx
                            {
                                values.push((held.id, value, *range));
                            }
                        });
                    }
                    let facts = &mut self.flow.facts.guarded_initializations;
                    facts.activate(fact, &group);
                }
            }
        }
        values.sort_unstable_by_key(|(id, _, _)| *id);
        for (id, value, range) in values {
            let name = self.flow.name(self.flow.fact_table.fact(id).name);
            implied.and(
                name.clone(),
                NarrowOp::Atomic(
                    None,
                    AtomicNarrowOp::GuardedValue {
                        guard: value.guard,
                        value: value.value,
                    },
                ),
                range,
            );
        }
        implied
    }
}

#[cfg(test)]
mod tests {
    use pyrefly_graph::index::Idx;
    use ruff_python_ast::name::Name;
    use starlark_map::Hashed;

    use crate::binding::narrow::AtomicNarrowOp;
    use crate::binding::scope::FlowIdx;
    use crate::binding::scope::GuardedValue;
    use crate::binding::scope::flow::NameId;
    use crate::binding::scope::flow::ScopeFlow;
    use crate::binding::scope::guarded::FactSet;
    use crate::binding::scope::guarded::FactTable;
    use crate::binding::scope::guarded::GuardTest;
    use crate::binding::scope::guarded::GuardedFacts;
    use crate::binding::scope::guarded::GuardedInitialization;

    fn name_ids(count: usize) -> Vec<NameId> {
        let mut flow = ScopeFlow::default();
        (0..count)
            .map(|i| flow.intern(Hashed::new(&Name::new(format!("x{i}")))))
            .collect()
    }

    /// Intern a fact, and return its id.
    fn intern(
        table: &mut FactTable,
        guard: NameId,
        op: AtomicNarrowOp,
        guard_value: usize,
        name: NameId,
    ) -> usize {
        let test = GuardTest { guard, op };
        table.tests.insert(test.clone());
        let fact = GuardedInitialization {
            guard,
            test: table.tests.get_index_of(&test).unwrap(),
            guard_value: FlowIdx::Key(Idx::new(guard_value)),
            name,
        };
        table.facts.insert(fact);
        table.facts.get_index_of(&fact).unwrap()
    }

    #[test]
    fn deletion_removes_every_group_of_a_name() {
        let ids = name_ids(200);
        let (guard, other, deleted, kept) = (ids[0], ids[1], ids[2], ids[3]);
        let mut table = FactTable::default();
        let mut facts = GuardedFacts::default();
        // The name has facts under many guards, and old ones that writes to a guard removed.
        for (i, id) in ids[4..].iter().enumerate() {
            for (guard, name) in [(*id, deleted), (other, deleted), (guard, *id)] {
                let id = intern(&mut table, guard, AtomicNarrowOp::IsTruthy, i, name);
                facts.insert(id, table.fact(id), None);
                for (fact, group) in facts.groups(&table, guard, table.fact(id).test) {
                    if i % 2 == 0 {
                        facts.activate(fact, &group);
                    }
                }
                facts.write_guard(other);
            }
        }
        let id = intern(&mut table, ids[4], AtomicNarrowOp::IsTruthy, 0, kept);
        facts.insert(id, table.fact(id), None);
        facts.delete(deleted);
        for set in [&facts.live, &facts.active] {
            let mut names = Vec::new();
            set.by_guard.visit(&mut |tests| {
                tests.visit(&mut |groups| {
                    groups.visit(&mut |group| {
                        names.push(table.fact(group.any().unwrap().id).name);
                    })
                })
            });
            assert!(!names.is_empty() && !names.contains(&deleted));
        }
        assert!(facts.live.group(table.fact(id)).is_some());
        assert!(!facts.is_active(deleted));
    }

    /// Compare a few paths with lists of their facts, which every operation scans.
    #[test]
    fn paths_match_lists_of_facts() {
        type Listed = (usize, Option<GuardedValue>, bool);
        let names = name_ids(3);
        let mut table = FactTable::default();
        for guard in &names {
            for op in [AtomicNarrowOp::IsTruthy, AtomicNarrowOp::IsFalsy] {
                for guard_value in 0..2 {
                    for name in &names {
                        intern(&mut table, *guard, op.clone(), guard_value, *name);
                    }
                }
            }
        }
        let mut seed = 1u64;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as usize % n
        };
        let mut paths: [(GuardedFacts, Vec<Listed>); 3] = Default::default();
        for _ in 0..50_000 {
            let i = random(paths.len());
            let other = paths[random(paths.len())].clone();
            let (facts, list) = &mut paths[i];
            let name = names[random(names.len())];
            match random(12) {
                0..5 => {
                    let id = random(table.facts.len());
                    let value = [None, Some(0), Some(1)][random(3)].map(|value| GuardedValue {
                        guard: Idx::new(0),
                        value: Idx::new(value),
                        merged_value: FlowIdx::Key(Idx::new(0)),
                    });
                    facts.insert(id, table.fact(id), value);
                    match list.iter_mut().find(|listed| listed.0 == id) {
                        Some(listed) => listed.1 = value.or(listed.1),
                        None => list.push((id, value, false)),
                    }
                }
                5..7 => {
                    let test = random(table.tests.len());
                    let guard = table.tests.get_index(test).unwrap().guard;
                    for (fact, group) in facts.groups(&table, guard, test) {
                        facts.activate(fact, &group);
                    }
                    for (id, _, active) in list {
                        *active |= table.fact(*id).test == test;
                    }
                }
                7..9 => {
                    facts.write_guard(name);
                    list.retain(|(id, _, active)| *active || table.fact(*id).guard != name);
                }
                9 => {
                    facts.delete(name);
                    list.retain(|(id, _, active)| {
                        let fact = table.fact(*id);
                        fact.name != name && (*active || fact.guard != name)
                    });
                }
                10 => {
                    facts.intersect(&other.0);
                    list.retain_mut(|(id, value, active)| {
                        let Some(other) = other.1.iter().find(|other| other.0 == *id) else {
                            return false;
                        };
                        if *value != other.1 {
                            *value = None;
                        }
                        *active &= other.2;
                        true
                    });
                }
                _ => paths[i] = other,
            }

            let (facts, list) = &paths[i];
            for (id, fact) in table.facts.iter().enumerate() {
                let held = |set: &FactSet| Some(set.group(*fact)?.get(id)?.value);
                let listed = list.iter().find(|listed| listed.0 == id);
                assert_eq!(held(&facts.live), listed.map(|x| x.1));
                assert_eq!(
                    held(&facts.active),
                    listed.filter(|listed| listed.2).map(|x| x.1)
                );
            }
            for name in &names {
                assert_eq!(
                    facts.is_active(*name),
                    list.iter().any(|x| x.2 && table.fact(x.0).name == *name)
                );
            }
            for (test, key) in table.tests.iter().enumerate() {
                let mut found = Vec::new();
                for (_, group) in facts.groups(&table, key.guard, test) {
                    group.visit(&mut |held| found.push(held.id));
                }
                let mut expected: Vec<_> = list
                    .iter()
                    .map(|listed| listed.0)
                    .filter(|id| table.fact(*id).test == test)
                    .collect();
                found.sort_unstable();
                expected.sort_unstable();
                assert_eq!(found, expected);
            }
        }
    }
}
