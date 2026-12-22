/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! A scope's flow state: every name's entry on the path being walked, in a dense array, and an
//! undo log of the entries that writes replaced while a fork, a loop or a checkpoint is open.
//!
//! Python's control flow is structured. A branch, a loop body or a `with` body ends before the
//! region around it, and `break`, `continue`, `return` and `raise` only leave regions that are
//! still open. So every flow a merge needs is the flow at an open mark on the current path plus
//! what changed since, and both can be recovered from the array and the log: the entry a name had
//! at a mark is the one its first write after the mark replaced. Marks are released in the order
//! opposite to the one they were taken in, and a rollback only returns to the innermost open mark.

use std::mem;
use std::ops::Range;

use pyrefly_graph::index::Idx;
use ruff_python_ast::name::Name;
use starlark_map::Hashed;
use starlark_map::small_map::SmallMap;
use starlark_map::small_set::SmallSet;

use crate::binding::binding::Key;
use crate::binding::bindings::InitializationStatus;
use crate::binding::narrow::ExcludedNonePairs;
use crate::binding::scope::FactTable;
use crate::binding::scope::FlowInfo;
use crate::binding::scope::GuardedFacts;
use crate::binding::scope::MergePath;

/// A name's index in its scope's flow state, assigned when the scope first writes the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct NameId(u32);

impl Mark {
    pub(super) fn time(self) -> u32 {
        self.time
    }
}

impl NameId {
    pub(super) fn index(self) -> usize {
        self.0 as usize
    }
}

/// A name's entry on the current path.
#[derive(Debug, Clone, Default)]
struct Slot {
    info: Option<FlowInfo>,
    /// The time of the write that made the entry.
    stamp: u32,
}

/// The entry a write replaced.
#[derive(Debug, Clone)]
struct Undo {
    id: NameId,
    /// The time of the write.
    time: u32,
    old: Slot,
}

/// A point on the current path that a region returns to or compares against: the start of a fork,
/// of a loop, or a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Mark {
    log: usize,
    time: u32,
    /// The latest raise point on the path at the mark, which a rollback returns to.
    last_raise: Option<u32>,
}

/// A point where an exception may be raised inside a `try` statement, kept for the `except` and
/// `finally` blocks that see the state there. A point records only what changed since the
/// previous one on its path, so a long `try` body costs no more than its writes.
#[derive(Debug, Clone)]
pub(super) struct RaisePoint {
    /// The previous raise point on the path, if one was recorded since the outermost open `try`
    /// statement with raise points started.
    pub(super) parent: Option<u32>,
    /// The length of the undo log when the point was recorded.
    log: usize,
    /// The entries of the names written since `parent`, or since the outermost statement started.
    pub(super) delta: Vec<(NameId, Option<FlowInfo>)>,
    /// The open statements the exception reaches, by depth: from the outermost one, since it
    /// passes a statement with a `finally` body only through that body, up to those that a jump
    /// left before the exception was raised.
    pub(super) reach: Range<u32>,
    pub(super) kind: RaiseKind,
}

/// How an exception may be raised at a raise point, for the `except` clauses and the `finally`
/// bodies that see the state there. The kinds form a join semilattice, ordered by what they claim:
///
/// ```text
///          Certain
///             |
///      RaiseAndAssumed
///        /         \
///    Assumed      Raise
/// ```
///
/// A point that stands for several raises in the same state has the join of their kinds (see
/// `ScopeFlow::record_raise_point`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RaiseKind {
    /// An operation that may raise.
    Certain,
    /// Reading an attribute, or a name from outside the scope's flow that may be missing. Typing
    /// sees the state there, but a join counts a name as unset there only if no certain path into
    /// it sets the name.
    Assumed,
    /// A `raise` statement, which only `except` clauses see: it reaches a `finally` body as a
    /// flow that leaves the statement early instead.
    Raise,
    /// A `raise` statement in the state of an assumed raise: `except` clauses see a certain raise
    /// there, and a `finally` body an assumed one.
    RaiseAndAssumed,
}

impl RaiseKind {
    /// The kind of a point that stands for a raise of each kind in the same state.
    pub(super) fn join(self, other: Self) -> Self {
        match (self, other) {
            (RaiseKind::Certain, _) | (_, RaiseKind::Certain) => RaiseKind::Certain,
            (RaiseKind::Assumed, RaiseKind::Assumed) => RaiseKind::Assumed,
            (RaiseKind::Raise, RaiseKind::Raise) => RaiseKind::Raise,
            (
                RaiseKind::Assumed | RaiseKind::Raise | RaiseKind::RaiseAndAssumed,
                RaiseKind::Assumed | RaiseKind::Raise | RaiseKind::RaiseAndAssumed,
            ) => RaiseKind::RaiseAndAssumed,
        }
    }

    /// Whether `except` clauses see a certain raise at the point.
    pub(super) fn is_certain(self) -> bool {
        match self {
            RaiseKind::Certain | RaiseKind::Raise | RaiseKind::RaiseAndAssumed => true,
            RaiseKind::Assumed => false,
        }
    }

    /// The kind a `finally` body sees the point as, if the point reaches it: a `raise` statement
    /// reaches it as a flow that leaves the statement early instead.
    pub(super) fn reaches_finally(self) -> Option<Self> {
        match self {
            RaiseKind::Certain | RaiseKind::Assumed => Some(self),
            RaiseKind::Raise => None,
            RaiseKind::RaiseAndAssumed => Some(RaiseKind::Assumed),
        }
    }
}

/// The facts about a path that are not about a name.
#[derive(Debug, Clone, Default)]
pub(super) struct PathFacts {
    /// Pairs for which the path excludes both values being `None`.
    pub(super) excluded_none_pairs: ExcludedNonePairs,
    /// Attribute initialization has no type to merge and needs no Phi bindings.
    /// An absent entry means the attribute is not initialized on this path.
    pub(super) instance_attribute_initialization: SmallMap<Name, InitializationStatus>,
    /// Initialization and value facts guarded by a test of another name.
    pub(super) guarded_initializations: GuardedFacts,
    /// Whether control flow has terminated on this path.
    ///
    /// We continue to analyze the rest of the code after a path terminates, but we don't include
    /// terminated paths when merging after loops and branches.
    pub(super) has_terminated: bool,
    /// Whether any path that terminated this one did so by raising. Only those can be swallowed
    /// by an enclosing `with`. Meaningless unless `has_terminated`.
    pub(super) terminated_by_raise: bool,
    /// Set in a subset of the cases where `has_terminated` is set; it is more conservative so it
    /// can be used for error reporting. Static tests like `sys.version_info` don't exclude
    /// branches at runtime, since the program may execute in different environments, and
    /// `with` blocks may swallow exceptions.
    pub(super) is_definitely_unreachable: bool,
    /// A key that solves to `Never` when control cannot leave this path normally, if any:
    /// usually the last `Binding::StmtExpr`, which may be a `NoReturn` call, or a binding
    /// wrapping it, such as the `Binding::BranchEnd` of an `if` suite that its test makes dead.
    /// Used to check for type-based termination at solve time.
    pub(super) last_stmt_expr: Option<Idx<Key>>,
    /// The name of the function defined by the immediately preceding statement on this path,
    /// and whether it was decorated with `@overload`.
    pub(super) last_func_def: Option<(Name, bool)>,
}

/// What a path changed since a mark: the final entries of the names it wrote, and its facts.
#[derive(Debug, Clone)]
pub(super) struct Delta {
    pub(super) entries: Vec<(NameId, Option<FlowInfo>)>,
    pub(super) facts: PathFacts,
}

/// The flow state of one scope (see the module documentation).
#[derive(Debug, Clone, Default)]
pub(super) struct ScopeFlow {
    names: SmallSet<Name>,
    /// One bit per hash bucket. A clear bit rules out the name without probing
    /// the set. Names keep their ids even when a write is rolled back.
    name_bits: u64,
    slots: Vec<Slot>,
    log: Vec<Undo>,
    /// The number of writes so far. Stamps and marks are times.
    time: u32,
    /// The open marks, innermost last. Writes are logged only while one is open.
    marks: Vec<Mark>,
    /// The time of the innermost open loop's mark, or 0. An entry written at or before it is
    /// read through the heads of the loops it entered.
    loop_floor: u32,
    /// Scratch space for `merge_table`, by name: `u32::MAX` between uses.
    scratch: Vec<u32>,
    /// The raise points of the open `try` statements, in the order they were recorded (see
    /// `RaisePoint`).
    raise_points: Vec<RaisePoint>,
    /// The latest raise point on the current path.
    last_raise: Option<u32>,
    /// The guarded facts that the paths through the scope refer to by id.
    pub(super) fact_table: FactTable,
    pub(super) facts: PathFacts,
}

impl ScopeFlow {
    pub(super) fn reserve_for_scope(&mut self, names: usize) {
        let additional = names.saturating_sub(self.slots.len());
        self.names.reserve(additional);
        self.slots.reserve(additional);
    }

    #[inline]
    pub(super) fn id(&self, name: Hashed<&Name>) -> Option<NameId> {
        if self.name_bits & 1u64.wrapping_shl(name.hash().get()) == 0 {
            return None;
        }
        self.names
            .get_index_of_hashed(name)
            .map(|i| NameId(i as u32))
    }

    /// The id of a name, giving it one if the scope has not written it before.
    pub(super) fn intern(&mut self, name: Hashed<&Name>) -> NameId {
        if let Some(id) = self.id(name) {
            return id;
        }
        self.name_bits |= 1u64.wrapping_shl(name.hash().get());
        self.names.insert_hashed_unique_unchecked(name.cloned());
        self.slots.push(Slot::default());
        NameId((self.names.len() - 1) as u32)
    }

    pub(super) fn name(&self, id: NameId) -> &Name {
        self.names
            .get_index(id.index())
            .expect("a name id indexes its scope's names")
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = NameId> + use<> {
        (0..self.slots.len() as u32).map(NameId)
    }

    /// A name's raw entry on the current path and the time it was written. Inside a loop, an
    /// entry written before the loop started still needs the loop's head applied.
    pub(super) fn get(&self, id: NameId) -> Option<(&FlowInfo, u32)> {
        let slot = &self.slots[id.index()];
        slot.info.as_ref().map(|info| (info, slot.stamp))
    }

    /// Whether an entry written at `stamp` predates the innermost open loop.
    pub(super) fn is_stale(&self, stamp: u32) -> bool {
        stamp <= self.loop_floor
    }

    pub(super) fn set_loop_floor(&mut self, floor: u32) {
        self.loop_floor = floor;
    }

    fn put(&mut self, id: NameId, slot: Slot) -> Slot {
        mem::replace(&mut self.slots[id.index()], slot)
    }

    pub(super) fn write(&mut self, id: NameId, info: Option<FlowInfo>) {
        self.time += 1;
        let time = self.time;
        let old = self.put(id, Slot { info, stamp: time });
        if !self.marks.is_empty() {
            self.log.push(Undo { id, time, old });
        }
    }

    pub(super) fn mark(&mut self) -> Mark {
        let mark = Mark {
            log: self.log.len(),
            time: self.time,
            last_raise: self.last_raise,
        };
        self.marks.push(mark);
        mark
    }

    pub(super) fn release(&mut self, mark: Mark) {
        let released = self.marks.pop();
        debug_assert_eq!(released, Some(mark), "marks are released innermost first");
        if self.marks.is_empty() {
            self.log.clear();
        }
    }

    pub(super) fn has_open_marks(&self) -> bool {
        !self.marks.is_empty()
    }

    /// Undo every write since `mark`, which must be the innermost open mark.
    pub(super) fn roll_back(&mut self, mark: Mark) {
        debug_assert_eq!(
            self.marks.last(),
            Some(&mark),
            "a rollback returns to the innermost open mark"
        );
        while self.log.len() > mark.log {
            let undo = self.log.pop().expect("the log is longer than the mark");
            self.put(undo.id, undo.old);
        }
        self.last_raise = mark.last_raise;
    }

    /// A name's raw entry at `mark`, an open mark, and the time it was written.
    pub(super) fn get_at(&self, mark: Mark, id: NameId) -> Option<(&FlowInfo, u32)> {
        debug_assert!(self.marks.contains(&mark), "the mark is open");
        let current = &self.slots[id.index()];
        let slot = if current.stamp <= mark.time {
            current
        } else {
            // The name was written since the mark, so its first write since then is in the log.
            &self.log[mark.log..]
                .iter()
                .find(|undo| undo.id == id)
                .expect("a name written since an open mark has its first write in the log")
                .old
        };
        slot.info.as_ref().map(|info| (info, slot.stamp))
    }

    /// The names written since `mark`, each once, in the order of their last writes.
    pub(super) fn written_since(&self, mark: Mark) -> impl Iterator<Item = NameId> + '_ {
        debug_assert!(self.marks.contains(&mark), "the mark is open");
        self.written_since_log(mark.log)
    }

    /// The names written since the undo log had length `log`, each once, in the order of their
    /// last writes.
    fn written_since_log(&self, log: usize) -> impl Iterator<Item = NameId> + '_ {
        self.log[log..]
            .iter()
            .filter(|undo| self.slots[undo.id.index()].stamp == undo.time)
            .map(|undo| undo.id)
    }

    /// Start recording the raise points of an outermost `try` statement, which `mark`, an open
    /// mark, starts: writes are logged until it ends.
    pub(super) fn start_raise_points(&mut self, mark: Mark) -> usize {
        debug_assert!(self.marks.contains(&mark), "the mark is open");
        self.last_raise = None;
        mark.log
    }

    /// Stop recording raise points once the outermost `try` statement ends.
    pub(super) fn clear_raise_points(&mut self) {
        self.raise_points.clear();
        self.last_raise = None;
    }

    /// Record a raise point on the current path, where the outermost statement started with the
    /// undo log at length `start` and the innermost one with raise point `first`, and the
    /// exception reaches the open statements in `reach` as `kind` says. A point that would repeat
    /// the latest one on the path, of the same statement, is not recorded: the latest one takes
    /// the join of their kinds.
    ///
    /// The exception of an operation that runs `after_jump` left the statements past `reach`,
    /// whose points on the path may be hidden from the statements it reaches. Its point is a root
    /// (see `RaisePoint::parent`), which has every name its path wrote since the outermost
    /// statement started, and the next point on the path does not descend from it.
    pub(super) fn record_raise_point(
        &mut self,
        start: usize,
        first: u32,
        reach: Range<u32>,
        after_jump: bool,
        kind: RaiseKind,
    ) {
        if after_jump {
            let delta = self
                .written_since_log(start)
                .map(|id| (id, self.slots[id.index()].info.clone()))
                .collect();
            self.raise_points.push(RaisePoint {
                parent: None,
                log: self.log.len(),
                delta,
                reach,
                kind,
            });
            return;
        }
        if let Some(latest) = self.last_raise
            && latest >= first
        {
            // The latest point is on the current path, so a rollback since it went back no
            // further than it, and an unchanged log length means nothing was written since.
            let latest = &mut self.raise_points[latest as usize];
            if latest.log == self.log.len() && latest.reach == reach {
                latest.kind = latest.kind.join(kind);
                return;
            }
        }
        // The point descends from the nearest earlier point on the path that every statement it
        // reaches also sees. An earlier point that the exception reaches from fewer statements,
        // past a `finally` body or an `except` clause that handles every exception, is not one
        // of the points that the statements outside see, so this point's delta has the names
        // written since that earlier point's own parent.
        let mut parent = self.last_raise;
        while let Some(earlier) = parent
            && self.raise_points[earlier as usize].reach.start > reach.start
        {
            parent = self.raise_points[earlier as usize].parent;
        }
        let log = parent.map_or(start, |parent| self.raise_points[parent as usize].log);
        let delta = self
            .written_since_log(log)
            .map(|id| (id, self.slots[id.index()].info.clone()))
            .collect();
        self.raise_points.push(RaisePoint {
            parent,
            log: self.log.len(),
            delta,
            reach,
            kind,
        });
        self.last_raise = Some((self.raise_points.len() - 1) as u32);
    }

    /// The raise points recorded from `start` to `end`.
    pub(super) fn raise_points(&self, start: u32, end: u32) -> &[RaisePoint] {
        &self.raise_points[start as usize..end as usize]
    }

    /// The number of raise points recorded so far.
    pub(super) fn raise_point_count(&self) -> u32 {
        self.raise_points.len() as u32
    }

    /// The raise points recorded from `start` on, for the loop that started then to key its head
    /// values in them.
    pub(super) fn raise_points_from_mut(&mut self, start: u32) -> &mut [RaisePoint] {
        // The points of an outermost statement that started in the loop are gone once it ends.
        self.raise_points
            .get_mut(start as usize..)
            .unwrap_or_default()
    }

    /// The entry each name written since `mark` had at the mark, and when it was written, in the
    /// order of their first writes. A name's first write since the mark is the one that replaced
    /// an entry written no later than the mark.
    pub(super) fn entries_at(&self, mark: Mark) -> Vec<(NameId, Option<(&FlowInfo, u32)>)> {
        debug_assert!(self.marks.contains(&mark), "the mark is open");
        self.log[mark.log..]
            .iter()
            .filter(|undo| undo.old.stamp <= mark.time)
            .map(|undo| {
                (
                    undo.id,
                    undo.old.info.as_ref().map(|info| (info, undo.old.stamp)),
                )
            })
            .collect()
    }

    /// The current entries of the names written since `mark`.
    pub(super) fn snapshot_since(&self, mark: Mark) -> Vec<(NameId, Option<FlowInfo>)> {
        self.written_since(mark)
            .map(|id| (id, self.slots[id.index()].info.clone()))
            .collect()
    }

    /// The current entries of the names written since `mark`, which must be the innermost open
    /// mark, after which the writes are undone.
    pub(super) fn take_since(&mut self, mark: Mark) -> Vec<(NameId, Option<FlowInfo>)> {
        // Taking the entry leaves its stamp intact, so only the last write
        // of each name matches, just as in `written_since_log`.
        let entries = self.log[mark.log..]
            .iter()
            .filter_map(|undo| {
                let slot = &mut self.slots[undo.id.index()];
                (slot.stamp == undo.time).then(|| (undo.id, slot.info.take()))
            })
            .collect();
        self.roll_back(mark);
        entries
    }

    /// The names a merge of `paths` visits, in id order, and each path's entry for each of them
    /// (`None` when the delta lacks the name), row by row: the names the deltas write, `extra`,
    /// and every name with an entry when `all`. Takes the entries from each path.
    pub(super) fn merge_table(
        &mut self,
        paths: &mut [MergePath],
        extra: &[NameId],
        all: bool,
    ) -> (Vec<NameId>, Vec<Option<Option<FlowInfo>>>) {
        self.scratch.resize(self.slots.len(), u32::MAX);
        let mut ids = Vec::new();
        let mut visit = |scratch: &mut Vec<u32>, id: NameId| {
            if scratch[id.index()] == u32::MAX {
                scratch[id.index()] = 0;
                ids.push(id);
            }
        };
        for path in &*paths {
            for (id, _) in &path.delta.entries {
                visit(&mut self.scratch, *id);
            }
        }
        for id in extra {
            visit(&mut self.scratch, *id);
        }
        if all {
            for (i, slot) in self.slots.iter().enumerate() {
                if slot.info.is_some() {
                    visit(&mut self.scratch, NameId(i as u32));
                }
            }
        }
        ids.sort_unstable();
        for (row, id) in ids.iter().enumerate() {
            self.scratch[id.index()] = row as u32;
        }
        let width = paths.len();
        let mut table = vec![None; ids.len() * width];
        for (column, path) in paths.iter_mut().enumerate() {
            for (id, info) in mem::take(&mut path.delta.entries) {
                table[self.scratch[id.index()] as usize * width + column] = Some(info);
            }
        }
        for id in &ids {
            self.scratch[id.index()] = u32::MAX;
        }
        (ids, table)
    }

    /// The entries of the names in this scope at its end, in the order the scope first wrote
    /// them. No loop is open then, so the raw entries are the names' entries.
    pub(super) fn final_entries(&self) -> impl Iterator<Item = (&Name, &FlowInfo)> {
        debug_assert!(
            self.marks.is_empty(),
            "no mark is open at the end of a scope"
        );
        self.names
            .iter()
            .zip(&self.slots)
            .filter_map(|(name, slot)| Some((name, slot.info.as_ref()?)))
    }

    /// A name's raw entry, for a reader that knows no loop is open.
    pub(super) fn final_entry(&self, name: Hashed<&Name>) -> Option<&FlowInfo> {
        self.slots[self.id(name)?.index()].info.as_ref()
    }

    /// Once the scope is complete, field construction can consume a value's style.
    pub(super) fn final_entry_mut(&mut self, name: Hashed<&Name>) -> Option<&mut FlowInfo> {
        let id = self.id(name)?;
        self.slots[id.index()].info.as_mut()
    }

    /// Whether the current path has an entry for the name. Applying loop heads never adds or
    /// removes one.
    pub(super) fn contains(&self, name: Hashed<&Name>) -> bool {
        self.id(name)
            .is_some_and(|id| self.slots[id.index()].info.is_some())
    }
}
