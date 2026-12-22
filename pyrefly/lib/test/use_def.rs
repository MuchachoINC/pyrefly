/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Tests of use-def information (`UseDefWalk::reaching_definitions`). Each expectation lists, for
//! every name read in source order, `line:column name: <definitions>`, where a definition is its
//! `line:column` (with its kind when it is not an assignment).

use std::ops::ControlFlow;

use pyrefly_python::short_identifier::ShortIdentifier;
use ruff_text_size::Ranged;

use crate::binding::binding::Key;
use crate::binding::bindings::Bindings;
use crate::binding::bindings::InitializationStatus;
use crate::binding::use_def::UseDefWalk;
use crate::state::require::Require;
use crate::test::util::mk_multi_file_state;

fn use_def(code: &str) -> String {
    let (handles, state) = mk_multi_file_state(&[("main", code)], Require::Exports, false);
    let handle = handles.get("main").unwrap();
    let answers = state.transaction().get_answers(handle).unwrap();
    answers.bindings().debug_use_def()
}

/// For every read that checks whether its name is set, in source order, `line:column name:
/// <status>`, the status the binder gave it, which typing uses. A status that the solver decides
/// lists the termination keys on which it depends.
fn initialization(code: &str) -> String {
    let (handles, state) = mk_multi_file_state(&[("main", code)], Require::Exports, false);
    let handle = handles.get("main").unwrap();
    let answers = state.transaction().get_answers(handle).unwrap();
    let bindings = answers.bindings();
    let mut reads: Vec<_> = bindings.reads().map(|(read, _)| read).collect();
    reads.sort_by_key(|read| read.range().start());
    let module = bindings.module();
    let mut out = String::new();
    for read in reads {
        let Some(status) = bindings.initialization(read) else {
            continue;
        };
        let status = match status {
            InitializationStatus::Initialized => "set".to_owned(),
            InitializationStatus::PossiblyUninitialized => "possibly unset".to_owned(),
            InitializationStatus::Uninitialized => "unset".to_owned(),
            InitializationStatus::Deferred(nodes) => {
                let keys: Vec<String> = nodes
                    .iter()
                    .flat_map(|node| bindings.unset_nodes().get(*node).keys.iter())
                    .map(|key| {
                        module
                            .display_pos(bindings.idx_to_key(*key).range().start())
                            .to_string()
                    })
                    .collect();
                format!("decided by the solver: {}", keys.join(", "))
            }
        };
        out.push_str(&format!(
            "{} {}: {status}\n",
            module.display_pos(read.range().start()),
            module.code_at(read.range())
        ));
    }
    out
}

fn assert_use_def(code: &str, expected: &str) {
    let (handles, state) = mk_multi_file_state(&[("main", code)], Require::Exports, false);
    let handle = handles.get("main").unwrap();
    let answers = state.transaction().get_answers(handle).unwrap();
    let bindings = answers.bindings();
    assert_eq!(bindings.debug_use_def().trim(), expected.trim());
    assert_index_inverts_the_walk(bindings);
}

/// Checks that each key of the module lists among its uses (`DefUseIndex::uses`), in source order,
/// exactly the reads that it reaches (`UseDefWalk::reaching_definitions`).
fn assert_index_inverts_the_walk(bindings: &Bindings) {
    let index = bindings.def_use_index();
    let mut walk = bindings.use_def();
    let mut reached = Vec::new();
    for (read, _) in bindings.reads() {
        let definitions = walk.reaching_definitions(read).unwrap();
        reached.extend(
            definitions
                .iter()
                .map(|idx| (idx.idx(), read.range().start())),
        );
    }
    let mut indexed = Vec::new();
    for idx in bindings.keys::<Key>() {
        let uses = index.uses(idx);
        assert!(uses.is_sorted_by_key(|read| read.range().start()));
        indexed.extend(uses.iter().map(|read| (idx.idx(), read.range().start())));
    }
    reached.sort();
    assert_eq!(indexed, reached);
}

fn assert_def_use_index(code: &str, expected: &str) {
    let (handles, state) = mk_multi_file_state(&[("main", code)], Require::Exports, false);
    let handle = handles.get("main").unwrap();
    let answers = state.transaction().get_answers(handle).unwrap();
    assert_eq!(
        answers.bindings().debug_def_use_index().trim(),
        expected.trim()
    );
}

#[test]
fn test_straight_line_rebinding() {
    assert_use_def(
        r#"
def f():
    x = 1
    print(x)
    x = 2
    print(x)
"#,
        r#"
4:11 x: 3:5
6:11 x: 5:5
"#,
    );
}

#[test]
fn test_if_elif_else() {
    assert_use_def(
        r#"
def f(a: int, b: int):
    if a:
        x = 1
    elif b:
        x = 2
    else:
        x = 3
    return x
"#,
        r#"
3:8 a: parameter 2:7
5:10 b: parameter 2:15
9:12 x: 4:9, 6:9, 8:9
"#,
    );
}

#[test]
fn test_if_without_else() {
    assert_use_def(
        r#"
def f(a: int):
    x = 0
    if a:
        x = 1
    return x
"#,
        r#"
4:8 a: parameter 2:7
6:12 x: 3:5, 5:9
"#,
    );
}

#[test]
fn test_for_loop() {
    assert_use_def(
        r#"
def f(xs: list[int]):
    total = 0
    for x in xs:
        total = total + x
    return total
"#,
        r#"
4:14 xs: parameter 2:7
5:17 total: 3:5, 5:9
5:25 x: 4:9
6:12 total: 3:5, 5:9
"#,
    );
}

#[test]
fn test_for_else_break() {
    assert_use_def(
        r#"
def f(xs: list[int]):
    found = None
    for x in xs:
        if x:
            found = x
            break
    else:
        found = -1
    return found
"#,
        r#"
4:14 xs: parameter 2:7
5:12 x: 4:9
6:21 x: 4:9
10:12 found: 6:13, 9:9
"#,
    );
}

#[test]
fn test_while_continue() {
    assert_use_def(
        r#"
def f(n: int):
    i = 0
    while i < n:
        i = i + 1
        if i == 2:
            continue
        n = n - 1
    return i, n
"#,
        r#"
4:11 i: 3:5, 5:9
4:15 n: parameter 2:7, 8:9
5:13 i: 3:5, 5:9
6:12 i: 5:9
8:13 n: parameter 2:7, 8:9
9:12 i: 3:5, 5:9
9:15 n: parameter 2:7, 8:9
"#,
    );
}

#[test]
fn test_while_true() {
    assert_use_def(
        r#"
def f(cond: bool):
    while True:
        y = 1
        if cond:
            break
        y = 2
    return y
"#,
        r#"
5:12 cond: parameter 2:7
8:12 y: 4:9
"#,
    );
}

// The read of `y` is reported uninitialized; it sees every definition of `y` (`Key::Anywhere`),
// here the one a previous iteration made.
#[test]
fn test_read_before_first_definition_in_loop() {
    assert_use_def(
        r#"
def f(xs: list[int]):
    for x in xs:
        if x:
            print(y)
        y = x
"#,
        r#"
3:14 xs: parameter 2:7
4:12 x: 3:9
5:19 y: 6:9
6:13 x: 3:9
"#,
    );
}

// A handler sees the values from before each statement of the `try` body that may raise, here the
// call, and `finally` also sees the values at the end of the body and of the handler.
#[test]
fn test_try_except_else_finally() {
    assert_use_def(
        r#"
def f():
    x = 0
    try:
        x = 1
        g()
        x = 2
    except ValueError:
        print(x)
        x = 3
    else:
        print(x)
    finally:
        print(x)
    return x

def g() -> None: ...
"#,
        r#"
6:9 g: 17:5
9:15 x: 5:9
12:15 x: 7:9
14:15 x: 5:9, 7:9, 10:9
15:12 x: 7:9, 10:9
"#,
    );
}

#[test]
fn test_except_name() {
    assert_use_def(
        r#"
def f():
    try:
        pass
    except ValueError as e:
        print(e)
"#,
        r#"
6:15 e: 5:26
"#,
    );
}

#[test]
fn test_with_statement() {
    assert_use_def(
        r#"
def f():
    with open("foo") as h:
        x = h.read()
    return x
"#,
        r#"
4:13 h: 3:25
5:12 x: 4:9
"#,
    );
}

#[test]
fn test_finally_assigning_an_attribute() {
    assert_use_def(
        r#"
class C:
    started: bool = False
    waits: int = 0

def f(c: C, flag: bool):
    if flag and not c.started:
        pass
    else:
        try:
            print(flag)
        except KeyboardInterrupt:
            c.waits = 0
            raise
        finally:
            c.started = True
    return c
"#,
        r#"
6:10 C: 2:7
7:8 flag: parameter 6:13
7:21 c: parameter 6:7
11:19 flag: parameter 6:13
13:13 c: parameter 6:7
16:13 c: parameter 6:7
17:12 c: parameter 6:7
"#,
    );
}

// After a `with` statement whose context manager may suppress an exception, a read sees the values
// from before each statement of the body that may raise, here the call, and the value at the end.
#[test]
fn test_suppressing_with() {
    assert_use_def(
        r#"
import contextlib

def f():
    x = 0
    with contextlib.suppress(ValueError):
        x = 1
        g()
        x = 2
    return x

def g() -> None: ...
"#,
        r#"
6:10 contextlib: import 2:8
8:9 g: 12:5
10:12 x: 7:9, 9:9
"#,
    );
}

#[test]
fn test_match_statement() {
    assert_use_def(
        r#"
def f(v: int | str):
    match v:
        case int() as n:
            y = n
        case str():
            y = 0
    return y
"#,
        r#"
3:11 v: parameter 2:7
5:17 n: 4:23
8:12 y: 5:13, 7:13
"#,
    );
}

#[test]
fn test_comprehension() {
    assert_use_def(
        r#"
def f(xs: list[int]):
    x = "outer"
    ys = [x for x in xs if x]
    return ys, x
"#,
        r#"
4:11 x: 4:17
4:22 xs: parameter 2:7
4:28 x: 4:17
5:12 ys: 4:5
5:16 x: 3:5
"#,
    );
}

#[test]
fn test_closure_sees_every_definition() {
    assert_use_def(
        r#"
def f():
    x = 1
    def g():
        return x
    x = 2
    return g
"#,
        r#"
5:16 x: 3:5, 6:5
7:12 g: 4:9
"#,
    );
}

#[test]
fn test_closure_single_definition() {
    assert_use_def(
        r#"
def f():
    x = 1
    def g():
        return x
    return g
"#,
        r#"
5:16 x: 3:5
6:12 g: 4:9
"#,
    );
}

// bug: a read through `global` or `nonlocal` sees the definitions of the scope that binds the name,
// not the assignments that other calls make through the declaration. Typing leaves those writes
// out too, a known unsoundness.
#[test]
fn test_global_and_nonlocal() {
    assert_use_def(
        r#"
counter = 0

def bump():
    global counter
    counter = counter + 1

def outer():
    y = 0
    def inner():
        nonlocal y
        y = y + 1
        return y
    return inner
"#,
        r#"
6:15 counter: 2:1
12:13 y: 9:5
13:16 y: 12:9
14:12 inner: 10:9
"#,
    );
}

#[test]
fn test_class_body() {
    assert_use_def(
        r#"
x = 1

class Foo:
    x = 2
    y = x
    def method(self):
        return x
"#,
        r#"
6:9 x: 5:5
8:16 x: 2:1
"#,
    );
}

#[test]
fn test_walrus() {
    assert_use_def(
        r#"
def f(xs: list[int]):
    if (n := len(xs)) > 1:
        return n
    return n
"#,
        r#"
3:18 xs: parameter 2:7
4:16 n: 3:9
5:12 n: 3:9
"#,
    );
}

// The read after `del` is reported uninitialized; its binding recovers from the error with every
// definition of the name.
#[test]
fn test_del_statement() {
    assert_use_def(
        r#"
def f():
    x = 1
    del x
    print(x)
"#,
        r#"
4:9 x: 3:5
5:11 x: 3:5
"#,
    );
}

#[test]
fn test_isinstance_narrow() {
    assert_use_def(
        r#"
def f(x: int | str):
    if isinstance(x, int):
        return x
    return x
"#,
        r#"
3:19 x: parameter 2:7
4:16 x: parameter 2:7
5:12 x: parameter 2:7
"#,
    );
}

#[test]
fn test_is_none_narrow() {
    assert_use_def(
        r#"
def f(x: int | None):
    if x is None:
        x = 0
    return x
"#,
        r#"
3:8 x: parameter 2:7
5:12 x: parameter 2:7, 4:9
"#,
    );
}

#[test]
fn test_unreachable_code() {
    assert_use_def(
        r#"
def f():
    x = 1
    return x
    print(x)
"#,
        r#"
4:12 x: 3:5
5:11 x: 3:5
"#,
    );
}

#[test]
fn test_name_not_found() {
    assert_use_def(
        r#"
def f():
    return missing
"#,
        r#"
3:12 missing: no definition
"#,
    );
}

// A `global` declaration of a name that the module never binds gives the name no definition.
#[test]
fn test_global_declaration_of_name_found_nowhere() {
    assert_use_def(
        r#"
def f():
    global missing
    return missing
"#,
        r#"
4:12 missing: no definition
"#,
    );
}

#[test]
fn test_imports() {
    assert_use_def(
        r#"
import os
from os import path as p

def f():
    return os, p
"#,
        r#"
6:12 os: import 2:8
6:16 p: import 3:24
"#,
    );
}

// A read of a lambda parameter reaches the parameter's definition.
#[test]
fn test_lambda_parameter() {
    assert_use_def(
        r#"
def f():
    g = lambda a: a
    return g
"#,
        r#"
3:19 a: lambda parameter
4:12 g: 3:5
"#,
    );
}

// A loop that only narrows a name leaves it the value entering the loop.
#[test]
fn test_loop_that_only_narrows() {
    assert_use_def(
        r#"
def f(xs: list[int], y: int | None) -> None:
    for x in xs:
        if y is not None:
            pass
        print(y)
    print(y)
"#,
        r#"
3:14 xs: parameter 2:7
4:12 y: parameter 2:22
6:15 y: parameter 2:22
7:11 y: parameter 2:22
"#,
    );
}

// A `break` out of a nested loop carries the nested loop's value of a name it reads.
#[test]
fn test_break_out_of_nested_loop() {
    assert_use_def(
        r#"
def f(xs: list[int], y: int) -> None:
    for x in xs:
        for z in xs:
            print(y)
            break
        print(y)
    print(y)
"#,
        r#"
3:14 xs: parameter 2:7
4:18 xs: parameter 2:7
5:19 y: parameter 2:22
7:15 y: parameter 2:22
8:11 y: parameter 2:22
"#,
    );
}

// The body of a `with` statement whose context manager may suppress an exception cannot raise
// before its assignment of a literal, so a read after the statement sees only that assignment.
#[test]
fn test_suppressing_with_join() {
    assert_use_def(
        r#"
from contextlib import suppress
def f() -> None:
    x = 1
    with suppress(Exception):
        x = 2
    print(x)
"#,
        r#"
5:10 suppress: import 2:24
7:11 x: 6:9
"#,
    );
}

// A function captures the value a name has in the enclosing function where it is defined.
#[test]
fn test_capture_of_merged_value() {
    assert_use_def(
        r#"
def f(x: int | None) -> None:
    if x is None:
        x = 0
    def g() -> int:
        return x
"#,
        r#"
3:8 x: parameter 2:7
6:16 x: parameter 2:7, 4:9
"#,
    );
}

// An assignment to an item of a name narrows the name's value; it does not define the name.
#[test]
fn test_item_assignment_is_not_a_definition() {
    assert_use_def(
        r#"
def f() -> None:
    d: dict[str, int] = {}
    d["a"] = 1
    print(d)
"#,
        r#"
4:5 d: 3:5
5:11 d: 3:5
"#,
    );
}

// Reads of names that may be unset, with what reaches each and the status typing gives it.
#[test]
fn test_possibly_unset_names() {
    let code = r#"
import sys
def f(c: bool, items: list[int]) -> None:
    if c:
        x = 1
    print(x)
    if c:
        y = 1
    else:
        sys.exit(1)
    print(y)
    z: int
    print(z)
    w = 1
    del w
    print(w)
    for v in items:
        pass
    print(v)
    for u in [1, 2]:
        pass
    print(u)
    if c and (t := 1):
        pass
    print(t)
    while c:
        s = 1
    print(s)
"#;
    assert_use_def(
        code,
        r#"
4:8 c: parameter 3:7
6:11 x: 5:9
7:8 c: parameter 3:7
10:9 sys: import 2:8
11:11 y: 8:9
13:11 z: 12:5
15:9 w: 14:5
16:11 w: 14:5
17:14 items: parameter 3:16
19:11 v: 17:9
22:11 u: 20:9
23:8 c: parameter 3:7
25:11 t: 23:15
26:11 c: parameter 3:7
28:11 s: 27:9
"#,
    );
    assert_eq!(
        initialization(code),
        r#"
4:8 c: set
6:5 print: set
6:11 x: decided by the solver: 4:5
7:8 c: set
10:9 sys: set
11:5 print: set
11:11 y: set
13:5 print: set
13:11 z: unset
15:9 w: set
16:5 print: set
16:11 w: unset
17:14 items: set
19:5 print: set
19:11 v: set
22:5 print: set
22:11 u: set
23:8 c: set
25:5 print: set
25:11 t: decided by the solver: 23:5
26:11 c: set
28:5 print: set
28:11 s: possibly unset
"#[1..]
    );
}

// A reference to a type parameter of an outer class reaches the type parameter.
#[test]
fn test_outer_class_type_parameter() {
    assert_use_def(
        r#"
class A[T]:
    class B[U]:
        x: T
        y: U
"#,
        r#"
4:12 T: 2:9
5:12 U: 3:13
"#,
    );
}

// A reference to a class in its own decorators reaches the class's definition.
#[test]
fn test_class_in_its_own_decorator() {
    assert_use_def(
        r#"
from typing import Callable, cast

@cast("Callable[[type[D]], int]", lambda cls: 1)
class D: ...
"#,
        r#"
4:2 cast: import 2:30
4:8 Callable: import 2:20
4:23 D: 5:7
"#,
    );
}

// A reference to a type alias in another alias, or in its own value, reaches the alias's definition.
#[test]
fn test_type_alias_reference() {
    assert_use_def(
        r#"
type A = int
type B = list[A]
type C = int | list[C]
"#,
        r#"
3:15 A: 2:6
4:21 C: 4:6
"#,
    );
}

// A possible legacy type parameter reaches the definition of the type variable.
#[test]
fn test_possible_legacy_type_parameter() {
    assert_use_def(
        r#"
from typing import TypeVar
T = TypeVar("T")
def f(x: T) -> T:
    return x
L = list[T]
"#,
        r#"
3:5 TypeVar: import 2:20
4:10 T: 3:1
4:16 T: 3:1
5:12 x: parameter 4:7
6:10 T: 3:1
"#,
    );
}

// A deletion of an attribute narrows the name it deletes from; it does not define the name.
#[test]
fn test_deleted_attribute_is_not_a_definition() {
    assert_use_def(
        r#"
class C:
    a: int = 0
def f() -> None:
    c = C()
    del c.a
    print(c)
"#,
        r#"
5:9 C: 2:7
6:9 c: 5:5
7:11 c: 5:5
"#,
    );
}

// A read in a loop of a name that only the loop sets sees the values that the loop's back edges
// carry, as does a read after the loop; the path that enters the loop with the name unset adds no
// definition.
#[test]
fn test_name_set_only_in_loop() {
    assert_use_def(
        r#"
def f(xs: list[int]) -> None:
    for x in xs:
        if x:
            y = x
        print(y)
    print(y)
"#,
        r#"
3:14 xs: parameter 2:7
4:12 x: 3:9
5:17 x: 3:9
6:15 y: 5:13
7:11 y: 5:13
"#,
    );
}

// In a class body's loop, a read of a name that the path entering the loop leaves unset sees what
// the earlier passes of the loop left.
#[test]
fn test_class_body_loop() {
    assert_use_def(
        r#"
def check() -> bool: ...
class Accumulate:
    while check():
        if check():
            y = 1
        print(y)
        y = 5
"#,
        r#"
4:11 check: 2:5
5:12 check: 2:5
7:15 y: 6:13, 8:9
"#,
    );
}

// Every read after one of many `if` statements that narrow a name shares the chain of their joins,
// which the walks of later reads stop short of once an earlier walk recorded it.
#[test]
fn test_long_chain_of_narrows() {
    let narrows = "    if x is not None:\n        pass\n    print(x)\n".repeat(50);
    let listing = use_def(&format!(
        "def f(c: bool, x: int | None):\n    if c:\n        x = 1\n{narrows}"
    ));
    let reads: Vec<&str> = listing.lines().collect();
    assert_eq!(
        reads.len(),
        101,
        "a read of `c`, and two reads of `x` for each `if`"
    );
    assert_eq!(reads[0], "2:8 c: parameter 1:7");
    for read in &reads[1..] {
        assert!(read.ends_with(" x: parameter 1:16, 3:9"), "{read}");
    }
}

// Navigation can stop at one definition, but the same walk must also find both branches
// when the chain leading back to their join spans several checkpoints.
#[test]
fn test_definitions_before_checkpoints() {
    let code = format!(
        "def f(c: bool):\n    if c:\n        x = 1\n    else:\n        x = 2\n{}    return x\n",
        "    assert x is not None\n".repeat(250),
    );
    with_bindings(&code, |bindings| {
        let read = read_at(bindings, "256:12");
        let mut walk = bindings.use_def();
        let first = first_end(&mut walk, bindings, read);
        assert_eq!(definitions_of(&mut walk, bindings, read), ["3:9", "5:9"]);
        assert_eq!(first_end(&mut walk, bindings, read), first);
    });
}

/// The bindings of `code` as a module `main`, for `check`.
fn with_bindings(code: &str, check: impl FnOnce(&Bindings)) {
    let (handles, state) = mk_multi_file_state(&[("main", code)], Require::Exports, false);
    let answers = state
        .transaction()
        .get_answers(handles.get("main").unwrap())
        .unwrap();
    check(answers.bindings());
}

/// The name read at `line:column`.
fn read_at(bindings: &Bindings, at: &str) -> ShortIdentifier {
    let module = bindings.module();
    bindings
        .reads()
        .map(|(read, _)| read)
        .find(|read| module.display_pos(read.range().start()).to_string() == at)
        .expect("a name read at the position")
}

/// The `line:column` of each definition that `walk` finds for `read`, in source order.
fn definitions_of(
    walk: &mut UseDefWalk,
    bindings: &Bindings,
    read: ShortIdentifier,
) -> Vec<String> {
    walk.reaching_definitions(read)
        .expect("a read of the module")
        .iter()
        .map(|idx| {
            bindings
                .module()
                .display_pos(bindings.idx_to_key(*idx).range().start())
                .to_string()
        })
        .collect()
}

/// The `line:column` of the first definition that `walk` finds for `read`, stopping there.
fn first_end(walk: &mut UseDefWalk, bindings: &Bindings, read: ShortIdentifier) -> String {
    let mut first = None;
    let _ = walk.walk(bindings.read_target(read).unwrap(), |idx| {
        first = Some(idx);
        ControlFlow::Break(())
    });
    let first = first.expect("an end of the walk");
    bindings
        .module()
        .display_pos(bindings.idx_to_key(first).range().start())
        .to_string()
}

// The module assignment comes first in source order, but a class body looks in the class first.
// Narrowing the read and writing a facet in a loop both preserve the two possible definitions.
#[test]
fn test_class_fallback() {
    with_bindings(
        r#"
def check() -> bool: ...
x = [0]
class C:
    if check():
        x = [1]
    if x:
        print(x)
    print(x)
    while check():
        x[0] = 2
    print(x)
"#,
        |bindings| {
            let mut walk = bindings.use_def();
            for at in ["7:8", "8:15", "9:11", "11:9", "12:11"] {
                let read = read_at(bindings, at);
                assert_eq!(first_end(&mut walk, bindings, read), "6:9", "{at}");
                assert_eq!(
                    definitions_of(&mut walk, bindings, read),
                    ["3:1", "6:9"],
                    "{at}"
                );
            }
        },
    );
}

#[test]
fn test_class_delete_never_reaches_a_global_without_a_slot() {
    assert_use_def("x = 1\nclass C:\n    del x\n", "3:9 x: no definition");
}

// A deletion checks the class slot alone, even where a read would find the module binding.
#[test]
fn test_class_deletion_does_not_fall_back() {
    assert_use_def(
        r#"
def check() -> bool: ...
x = 0
class C:
    if check():
        x = 1
    del x
"#,
        r#"
5:8 check: 2:5
7:9 x: 6:9
"#,
    );
}

// A read can resolve through the module, but deleting the name checks just the class slot.
// Deleting an item reads its receiver normally.
#[test]
fn test_class_fallback_before_deletion() {
    with_bindings(
        r#"
def flag() -> bool: ...
def val() -> list[int] | None: ...
x = [0]
class C:
    if flag():
        x = val()
        assert x is not None
    print(x)
    del x[0]
    del x
"#,
        |bindings| {
            let mut walk = bindings.use_def();
            for at in ["9:11", "10:9"] {
                let read = read_at(bindings, at);
                assert_eq!(first_end(&mut walk, bindings, read), "7:9", "{at}");
                assert_eq!(definitions_of(&mut walk, bindings, read), ["4:1", "7:9"]);
            }
            let deletion = read_at(bindings, "11:9");
            assert_eq!(definitions_of(&mut walk, bindings, deletion), ["7:9"]);
        },
    );
}

// A slot deleted on its only assignment path can reach a later deletion through a loop
// head, but the module definition that a read in the loop sees cannot.
#[test]
fn test_class_deletion_after_deleted_slot_in_loop() {
    for (assignment, at) in [
        ("if flag():\n        x = 1\n        del x", "6:9"),
        (
            "try:\n        flag()\n    except ValueError as x: pass",
            "7:26",
        ),
    ] {
        let code = format!(
            "def flag() -> bool: ...\nitems: list[int] = []\nif flag(): x = 0\nclass C:\n    {assignment}\n    for _ in items:\n        print(x)\n        if flag(): del x\n"
        );
        with_bindings(&code, |bindings| {
            let mut walk = bindings.use_def();
            let definitions = definitions_of(&mut walk, bindings, read_at(bindings, "10:24"));
            assert_eq!(definitions, [at]);
        });
    }
}

// A walk that stops at the first end it finds gets, for a read in a loop, the value from before the
// loop rather than the one that the loop's back edge carries.
#[test]
fn test_first_end_of_a_read_in_a_loop() {
    with_bindings(
        "def check() -> bool: ...\nh = 0\nwhile check():\n    print(h)\n    h += 1\n",
        |bindings| {
            let read = read_at(bindings, "4:11");
            assert_eq!(first_end(&mut bindings.use_def(), bindings, read), "2:1");
        },
    );
}

/// A function whose `x` is set before an `if`, set again in its body, and narrowed by `n` and then
/// `m` more `if` statements, with a read after each group (at `5 + 2n:11` and `6 + 2n + 2m:11`).
fn narrowed_join(n: usize, m: usize) -> String {
    let narrows = |count: usize| "    if x is not None:\n        pass\n".repeat(count);
    format!(
        "def f(c: bool, x: int | None) -> None:\n    x = 0\n    if c:\n        x = 1\n{}    print(x)\n{}    print(x)\n",
        narrows(n),
        narrows(m)
    )
}

// A walk that stops at its first end finds the same end with a `UseDefWalk` that recorded the chain
// above a join as with a fresh one, although the join's first branch is not its first definition
// in source order.
#[test]
fn test_first_end_past_a_recorded_chain() {
    with_bindings(&narrowed_join(12, 3), |bindings| {
        let (first, second) = (read_at(bindings, "29:11"), read_at(bindings, "36:11"));
        let fresh = first_end(&mut bindings.use_def(), bindings, second);
        assert_eq!(
            fresh, "4:9",
            "the join's first branch is the assignment in the `if`"
        );
        let mut walk = bindings.use_def();
        assert_eq!(definitions_of(&mut walk, bindings, first), ["2:5", "4:9"]);
        assert_eq!(first_end(&mut walk, bindings, second), fresh);
    });
}

// A later walk along the chain that a walk stopped early by its callback passed finds every
// definition.
#[test]
fn test_full_walk_after_an_early_stop() {
    with_bindings(&narrowed_join(12, 3), |bindings| {
        let (first, second) = (read_at(bindings, "29:11"), read_at(bindings, "36:11"));
        let mut walk = bindings.use_def();
        assert_eq!(first_end(&mut walk, bindings, first), "4:9");
        assert_eq!(definitions_of(&mut walk, bindings, second), ["2:5", "4:9"]);
    });
}

// A walk records where every long chain of single steps that it passes ends, not only its first,
// so that later walks skip chains below a join as well as above it.
#[test]
fn test_chains_above_and_below_a_join() {
    let narrows = "    if x is not None:\n        pass\n".repeat(12);
    let code = format!(
        "def f(c: bool, x: int | None) -> None:\n    x = 0\n{narrows}    if c:\n        x = 1\n{narrows}    print(x)\n    print(x)\n"
    );
    with_bindings(&code, |bindings| {
        let (first, second) = (read_at(bindings, "53:11"), read_at(bindings, "54:11"));
        let mut walk = bindings.use_def();
        assert_eq!(definitions_of(&mut walk, bindings, first), ["2:5", "28:9"]);
        assert_eq!(
            walk.recorded_chain_keys(),
            10,
            "the 5 keys past 8 steps of each of the two chains"
        );
        assert_eq!(definitions_of(&mut walk, bindings, second), ["2:5", "28:9"]);
        assert_eq!(walk.recorded_chain_keys(), 10);
    });
}

// The records of the walks of every read of a module hold at most one key for each key of its
// chains of single steps, although the definitions that reach a read here grow with the number of
// `if` statements before it.
#[test]
fn test_recorded_chains_stay_linear() {
    let n = 200;
    let group = |i: usize| {
        format!(
            "    if c:\n        x = {i}\n{}    print(x)\n",
            "    if x is not None:\n        pass\n".repeat(8)
        )
    };
    let code = format!(
        "def f(c: bool, x: int | None) -> None:\n{}",
        (0..n).map(group).collect::<String>()
    );
    with_bindings(&code, |bindings| {
        let mut reads: Vec<ShortIdentifier> = bindings.reads().map(|(read, _)| read).collect();
        reads.sort_by_key(|read| read.range().start());
        let mut walk = bindings.use_def();
        for read in reads {
            walk.reaching_definitions(read);
        }
        assert!(
            walk.recorded_chain_keys() <= 8 * n,
            "{} recorded keys for {n} `if` statements",
            walk.recorded_chain_keys()
        );
    });
}

// A deletion of an item of a name changes no value of the name, so the reads after it see the
// value before it.
#[test]
fn test_item_deletion() {
    assert_use_def(
        r#"
xs = [1]
del xs[0]
print(xs)
"#,
        r#"
3:5 xs: 2:1
4:7 xs: 2:1
"#,
    );
}

// `import a.b` binds `a` to the module that `import a` bound it to, which also has the submodules
// that the earlier import gave it, so both imports reach a read of `a` after them, the nearer first.
#[test]
fn test_import_of_a_submodule() {
    assert_use_def(
        r#"
import a
import a.b
print(a)
import a.c
a.c.f()
"#,
        r#"
4:7 a: import 2:8, import 3:8
6:1 a: import 2:8, import 3:8, import 5:8
"#,
    );
}

// The same through a module alias, and through an `import ... as` after a plain import.
#[test]
fn test_import_of_a_submodule_with_an_alias() {
    assert_use_def(
        r#"
import a as b
import a.c
print(b)
import a.d
import a as e
print(e)
"#,
        r#"
4:7 b: import 2:13, import 3:8
7:7 e: import 3:8, import 5:8, import 6:13
"#,
    );
}

// A name that was not an import has no earlier import for `import a.b` to extend.
#[test]
fn test_import_of_a_submodule_after_an_assignment() {
    assert_use_def(
        r#"
a = 1
import a.b
print(a)
"#,
        r#"
4:7 a: import 3:8
"#,
    );
}

// The earlier import of a module can be a join: of the imports of the same submodule on the
// branches of an `if`, or of the import entering a loop and the one in the loop. Imports of other
// submodules on the branches join as no import, which `import p.s` cannot extend.
#[test]
fn test_import_of_a_submodule_after_a_join() {
    assert_use_def(
        r#"
if c:
    import a.b
else:
    import a.b
import a.d
print(a)
if c:
    import p.q
else:
    import p.r
import p.s
print(p)
import x.y
for v in vs:
    import x.z
print(x)
"#,
        r#"
2:4 c: no definition
7:7 a: import 3:12, import 5:12, import 6:8
8:4 c: no definition
13:7 p: import 12:8
15:10 vs: no definition
17:7 x: import 14:8, import 16:12
"#,
    );
}

// `import a as t` after `import a` binds `t` to the module, which has the submodules that the
// imports of `a` loaded. A plain `import a` loads none, so only the imports of submodules reach `t`,
// through a plain import too.
#[test]
fn test_import_under_another_name() {
    assert_use_def(
        r#"
import a
import a as t
t.f()
import b.c
import b as x
x.c.f()
import d.e
import d
import d as y
y.e
"#,
        r#"
4:1 t: import 3:13
7:1 x: import 5:8, import 6:13
11:1 y: import 8:8, import 10:13
"#,
    );
}

// The index lists, for each definition, every read that it reaches: reads in nested functions,
// lambdas and comprehensions, which see the definition after their scope is entered, reads in
// strings that typing parses as annotations, the read of an augmented assignment's target and of a
// `del` target, and a read of a name found nowhere, for its value computed in place of a definition.
#[test]
fn test_index_of_every_kind_of_read() {
    assert_def_use_index(
        r#"
from typing import cast, TypeVar
def f() -> None:
    x = 1
    def g() -> int:
        return x
    h = lambda: x
    ys = [x for _ in range(3)]
    y: "Foo" = cast("Foo", None)
    T = TypeVar("T", bound="Foo")
    z: list["Foo"] = []
    x += 1
    del x
class Foo: ...
print(bar)
"#,
        r#"
import 2:20 cast: 9:16
import 2:26 TypeVar: 10:9
4:5 x: 6:16, 7:17, 8:11, 12:5
12:5 x: 6:16, 13:9
14:7 Foo: 9:9, 9:22, 10:29, 11:14
no definition bar: 15:7
"#,
    );
}

// An import of a module that an earlier import already bound the name to adds nothing, so a read
// after it reaches it alone, not the earlier import: for `import os`, `import a.b` and `import e as
// x` twice, and past several of them to an import of another module, whose submodule the read sees.
// The earlier import still reaches a read on a path that skips the later one, as after an `if`, and
// a function's read, which sees every definition of the name.
#[test]
fn test_import_of_the_same_module_again() {
    assert_use_def(
        r#"
import os
import os
os.getcwd()
import a.b
import a.b
a.b
import c.d
import c
import c
c.d
import e as x
import e as x
x
import f
if bool():
    import f
f
import g
def h():
    return g
import g
"#,
        r#"
4:1 os: import 3:8
7:1 a: import 6:8
11:1 c: import 8:8, import 10:8
14:1 x: import 13:13
18:1 f: import 15:8, import 17:12
21:12 g: import 19:8, import 22:8
"#,
    );
}

// An import in a `TYPE_CHECKING` suite does not pass by the same import outside it, which is the
// one in use at runtime, though the binder takes the suite as running: a read after both reaches
// both.
#[test]
fn test_import_of_the_same_module_again_for_type_checking() {
    assert_use_def(
        r#"
from typing import TYPE_CHECKING
import os
if TYPE_CHECKING:
    import os
os.getcwd()
"#,
        r#"
4:4 TYPE_CHECKING: import 2:20
6:1 os: import 3:8, import 5:12
"#,
    );
}
