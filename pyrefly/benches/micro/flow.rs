/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Microbenchmarks of control flow: the joins after branches, `with` statements and `try`
//! statements, and the initialization and narrowing facts that flow through them.

use std::fmt::Write as _;
use std::iter;
use std::sync::Arc;

use criterion::Criterion;
use criterion::criterion_group;
use dupe::Dupe;
use pyrefly::library::library::library::library::FileContents;

use crate::BENCH_FILE;
use crate::check_module;
use crate::checked;
use crate::joined;
use crate::measure;

#[derive(Clone, Copy)]
enum AttributeInitializationShape {
    Branches,
    Loops,
    Returns,
}

impl AttributeInitializationShape {
    fn name(self) -> &'static str {
        match self {
            Self::Branches => "branches",
            Self::Loops => "loops",
            Self::Returns => "returns",
        }
    }
}

/// Attribute initialization must track branches without constructing unused type joins.
fn attribute_initialization(c: &mut Criterion) {
    let mut group = c.benchmark_group("attribute_initialization");
    for (attributes, joins) in [(16, 16), (64, 16), (16, 64), (64, 64)] {
        for shape in [
            AttributeInitializationShape::Branches,
            AttributeInitializationShape::Loops,
            AttributeInitializationShape::Returns,
        ] {
            let mut source = String::from(
                "class C:\n    def __init__(self, flag: bool, values: list[int]) -> None:\n",
            );
            for i in 0..attributes {
                let _ = writeln!(source, "        self.attribute_{i}: int = 0");
            }
            for i in 0..joins {
                let attribute = i % attributes;
                match shape {
                    AttributeInitializationShape::Branches => {
                        let _ = writeln!(
                            source,
                            "        if flag:\n            self.attribute_{attribute} = {i}\n        else:\n            self.attribute_{attribute} = -{i}"
                        );
                    }
                    AttributeInitializationShape::Loops => {
                        let _ = writeln!(
                            source,
                            "        for value in values:\n            self.attribute_{attribute} = value"
                        );
                    }
                    AttributeInitializationShape::Returns => {
                        let _ = writeln!(source, "        if flag:\n            return");
                    }
                }
            }
            let name = format!("{}_{attributes}_attributes_{joins}_joins", shape.name());
            let code = Arc::new(FileContents::from_source(source));
            group.bench_function(
                &name,
                checked(
                    || assert_eq!(check_module(code.dupe(), "bench", BENCH_FILE), 0, "{name}"),
                    || check_module(code.dupe(), "bench", BENCH_FILE),
                ),
            );
        }
    }
    group.finish();
}

/// Unresolved names exercise binding errors. Keep their number fixed: a suggestion search
/// per branch would itself scan a growing set of names at every step.
fn guarded_error(i: usize, count: usize, errors: bool) -> &'static str {
    if errors && [0, count / 2, count - 1].contains(&i) {
        " + missing"
    } else {
        ""
    }
}

/// Each local is written ten times. The number of live names grows with the number of merges.
pub(super) fn guarded_overwrites(count: usize, errors: bool) -> String {
    let names = count / 10;
    long_function(
        names,
        (0..count).map(|i| {
            format!(
                "    if c == {i}:\n        v{} = v{} + 1{}\n",
                i % names,
                (i * 7) % names,
                guarded_error(i, count, errors),
            )
        }),
    )
}

/// Each branch adds a fact for a new name that later merges carry.
pub(super) fn guarded_initializations(count: usize, errors: bool) -> String {
    let writes = joined(count, "\n", |i| {
        format!(
            "    if mode == {i}:\n        w{i} = {i}{}",
            guarded_error(i, count, errors)
        )
    });
    format!("def handle(mode: int) -> None:\n{writes}\n")
}

/// One statement whose clauses each run `write`, after `count` facts that `fact` states. Every
/// clause starts from the same facts, so forgetting them one at a time takes quadratic time.
fn guarded_invalidations(
    count: usize,
    errors: bool,
    fact: fn(usize, &str) -> String,
    write: &str,
) -> String {
    let facts = joined(count, "\n", |i| fact(i, guarded_error(i, count, errors)));
    let clauses = joined(count, "\n", |i| {
        let keyword = if i == 0 { "if" } else { "elif" };
        format!("    {keyword} other == {i}:\n        {write}")
    });
    format!("def handle(mode: int, other: int) -> None:\n    w = 0\n{facts}\n{clauses}\n")
}

/// Each clause gives the guard of every fact a new value.
pub(super) fn guarded_guard_writes(count: usize, errors: bool) -> String {
    let fact = |i, error: &str| format!("    if mode == {i}:\n        w{i} = {i}{error}");
    guarded_invalidations(count, errors, fact, "mode = 0")
}

/// As above, but the test of each fact has passed, so all of them outlive every write.
pub(super) fn guarded_active_guard_writes(count: usize, errors: bool) -> String {
    let fact = |i, error: &str| {
        format!(
            "    if mode == {i}:\n        w{i} = {i}{error}\n    assert mode == {i}\n    mode = int()"
        )
    };
    guarded_invalidations(count, errors, fact, "mode = 0")
}

/// Each clause deletes the name that every fact is about.
pub(super) fn guarded_deletes(count: usize, errors: bool) -> String {
    let fact = |i, error: &str| format!("    if mode == {i}:\n        w = {i}{error}");
    guarded_invalidations(count, errors, fact, "del w")
}

/// Each name is deleted while it has facts about one guard, then gains a fact about another guard,
/// which a write removes. No fact is left, so the test at the end of each step finds none.
pub(super) fn guarded_deleted_names(count: usize, errors: bool) -> String {
    let steps = joined(count, "\n", |i| {
        format!(
            "    if a:\n        w{i} = {i}{}\n    else:\n        w{i} = 0\n    del w{i}\n    if b:\n        w{i} = 1\n    b = c\n    if a:\n        pass",
            guarded_error(i, count, errors)
        )
    });
    format!("def handle(a: bool, b: bool, c: bool) -> None:\n{steps}\n")
}

/// The facts prove that each name is initialized under the same test.
fn guarded_initializations_with_reads(count: usize) -> String {
    let mut source = guarded_initializations(count, false);
    source.push_str(&joined(count, "\n", |i| {
        format!("    if mode == {i}:\n        print(w{i})")
    }));
    source
}

/// A function that initializes `count` names in one branch under a single test of one guard,
/// as in `if n is not None: w3 = 3`. The merge after the branch adds a fact for every name.
fn assignments_under_one_guard(count: usize) -> String {
    let writes = joined(count, "\n", |i| format!("        w{i} = {i}"));
    format!("def handle(n: int | None) -> None:\n    if n is not None:\n{writes}\n")
}

/// Merges must not get slower as a function accumulates guarded initializations.
fn guarded_initialization(c: &mut Criterion) {
    let mut group = c.benchmark_group("guarded_initialization");
    for (name, source) in [
        ("writes_750", guarded_initializations(750, false)),
        (
            "writes_and_reads_460",
            guarded_initializations_with_reads(460),
        ),
        (
            "assignments_under_one_guard_5k",
            assignments_under_one_guard(5000),
        ),
    ] {
        let code = Arc::new(FileContents::from_source(source));
        group.bench_function(
            name,
            checked(
                || assert_eq!(check_module(code.dupe(), "bench", BENCH_FILE), 0, "{name}"),
                || check_module(code.dupe(), "bench", BENCH_FILE),
            ),
        );
    }
    group.finish();
}

/// Each `with` joins two assignments of the same condition. Following both paths back to
/// `b0` at each link would make the final test exponential in the length of the chain. The
/// erroring cases call `g` wrongly at the first or middle link, or misuse the narrowed value at
/// the end.
fn stored_condition_chain(c: &mut Criterion) {
    for depth in [8, 16, 24, 64] {
        for (case, bad_call, ty) in [
            ("ok", None, "int"),
            ("error_inner", Some(0), "int"),
            ("error_middle", Some(depth / 2), "int"),
            ("error_outer", None, "str"),
        ] {
            let body = joined(depth, "\n", |i| {
                let assign = format!("b{} = not b{i}", i + 1);
                let call = if bad_call == Some(i) { "g(1)" } else { "g()" };
                format!("    {assign}\n    with Lock():\n        {call}\n        {assign}")
            });
            let source = format!(
                r#"class Lock:
    def __enter__(self) -> None: ...
    def __exit__(self, *args: object) -> None: ...

def g() -> None: ...

def f(x: int | None) -> None:
    b0 = x is not None
{body}
    if b{depth}:
        y: {ty} = x
"#
            );
            measure(
                c,
                &format!("stored_condition_chain/{case}_{depth}"),
                source,
                usize::from(case != "ok"),
            );
        }
    }
}

/// `depth` nested `with` statements, each of whose bodies assigns a new literal to one name and calls
/// `g`, and the innermost of which ends in a `return`, so that each statement's body may end dead.
/// The erroring cases call `g` wrongly at the innermost, middle or outermost statement.
fn nested_with_dead_end(c: &mut Criterion) {
    for suppress in [true, false] {
        for depth in [25, 100] {
            for (case, bad_call) in [
                ("ok", None),
                ("error_inner", Some(depth - 1)),
                ("error_middle", Some(depth / 2)),
                ("error_outer", Some(0)),
            ] {
                let body = joined(depth, "\n", |i| {
                    let indent = "    ".repeat(i + 2);
                    let call = if bad_call == Some(i) { "g(1)" } else { "g()" };
                    format!(
                        "{}with c:\n{indent}x = {}\n{indent}{call}",
                        "    ".repeat(i + 1),
                        i + 1
                    )
                });
                let exit = if suppress { "bool" } else { "None" };
                let source = format!(
                    r#"class C:
    def __enter__(self) -> None: ...
    def __exit__(self, *args: object) -> {exit}: ...

def g() -> None: ...

def f(c: C) -> None:
    x = 0
{body}
{}return
    print(x)
"#,
                    "    ".repeat(depth + 1)
                );
                let manager = if suppress {
                    "suppressing"
                } else {
                    "not_suppressing"
                };
                measure(
                    c,
                    &format!("nested_with_dead_end/{manager}_{case}_{depth}"),
                    source,
                    usize::from(bad_call.is_some()),
                );
            }
        }
    }
}

/// A class body whose `with` statement, under a manager that may suppress, writes `fields` fields,
/// each before a call that may raise, so that the join of the states where its body raises keeps
/// the end's value of every field at every call. The erroring cases call `g` wrongly at the first,
/// middle or last field.
fn class_fields_in_with(c: &mut Criterion) {
    for fields in [1200, 4800] {
        for (case, bad_call) in [
            ("ok", None),
            ("error_first", Some(0)),
            ("error_middle", Some(fields / 2)),
            ("error_last", Some(fields - 1)),
        ] {
            let body = joined(fields, "\n", |i| {
                let call = if bad_call == Some(i) { "g(1)" } else { "g()" };
                format!("        a{i} = {i}\n        {call}")
            });
            let source = format!(
                r#"from contextlib import suppress

def g() -> None: ...

class C:
    with suppress(Exception):
{body}
        end = 0
"#
            );
            measure(
                c,
                &format!("class_fields_in_with/{case}_{fields}"),
                source,
                usize::from(bad_call.is_some()),
            );
        }
    }
}

/// A function whose `try` body reads an attribute, which may raise, and then makes `writes`
/// assignments, each followed by a call, with an `except` clause or a `finally` body that reads the
/// last name. With `errors`, every call passes an argument of the wrong type.
fn try_with_attribute_read(writes: usize, finally: bool, errors: bool) -> String {
    let argument = if errors { "\"\"" } else { "" };
    let body = joined(writes, "\n", |i| {
        format!("        a{i} = {i}\n        g({argument})")
    });
    let clause = if finally {
        "finally:"
    } else {
        "except Exception:"
    };
    let last = writes - 1;
    format!(
        "class Box:\n    value: int\n\ndef g(x: int = 0) -> None: ...\ndef use(x: int) -> None: ...\n\n\
         def f(box: Box) -> None:\n    try:\n        box.value\n{body}\n    {clause}\n        use(a{last})\n"
    )
}

/// Joining the states where a `try` statement may raise must take time linear in its raise points
/// when one of them may raise only if an attribute is missing.
fn try_join(c: &mut Criterion) {
    let mut group = c.benchmark_group("try_join");
    for writes in [1200, 2400, 4800] {
        for finally in [false, true] {
            for errors in [false, true] {
                let name = format!(
                    "{}_{writes}{}",
                    if finally { "finally" } else { "except" },
                    if errors { "_erroring" } else { "" }
                );
                // The clause's read of the last name, which the body may not have bound yet, and
                // each erroring call.
                let expected = 1 + if errors { writes } else { 0 };
                let code = Arc::new(FileContents::from_source(try_with_attribute_read(
                    writes, finally, errors,
                )));
                group.bench_function(
                    &name,
                    checked(
                        || {
                            assert_eq!(
                                check_module(code.dupe(), "bench", BENCH_FILE),
                                expected,
                                "{name}"
                            )
                        },
                        || check_module(code.dupe(), "bench", BENCH_FILE),
                    ),
                );
            }
        }
    }
    group.finish();
}

/// The statements that `overwrites_with_calls` puts the writes in.
#[derive(Clone, Copy)]
enum RaisingStatement {
    TryExcept,
    TryFinally,
    With,
}

impl RaisingStatement {
    fn name(self) -> &'static str {
        match self {
            Self::TryExcept => "except",
            Self::TryFinally => "finally",
            Self::With => "with",
        }
    }
}

/// A function whose `try` body, or whose `with` body under a manager that does not suppress, binds
/// `writes` names and then assigns one name `writes` times, each followed by a call, with an
/// `except` clause or a `finally` body that reads that name, or a read of it after the `with`
/// statement. With `errors`, every call passes an argument of the wrong type.
fn overwrites_with_calls(writes: usize, statement: RaisingStatement, errors: bool) -> String {
    let argument = if errors { "\"\"" } else { "" };
    let names = joined(writes, "\n", |i| format!("        a{i} = {i}"));
    let overwrites = joined(writes, "\n", |i| {
        format!("        x = {i}\n        g({argument})")
    });
    let (header, after) = match statement {
        RaisingStatement::TryExcept => ("try:", "    except Exception:\n        use(x)"),
        RaisingStatement::TryFinally => ("try:", "    finally:\n        use(x)"),
        RaisingStatement::With => ("with Plain():", "    use(x)"),
    };
    format!(
        "class Plain:\n    def __enter__(self) -> None: ...\n    def __exit__(self, *args: object) -> None: ...\n\n\
         def g(x: int = 0) -> None: ...\ndef use(x: int) -> None: ...\n\n\
         def f() -> None:\n    {header}\n{names}\n{overwrites}\n{after}\n"
    )
}

/// Joining the states where a `try` or `with` statement may raise must take time linear in its
/// raise points when a name has a value of its own at each of them.
fn repeated_overwrites(c: &mut Criterion) {
    let mut group = c.benchmark_group("repeated_overwrites");
    group.sample_size(10);
    for writes in [1200, 4800, 19200] {
        for statement in [
            RaisingStatement::TryExcept,
            RaisingStatement::TryFinally,
            RaisingStatement::With,
        ] {
            for errors in [false, true] {
                let name = format!(
                    "{}_{writes}{}",
                    statement.name(),
                    if errors { "_erroring" } else { "" }
                );
                // Each erroring call.
                let expected = if errors { writes } else { 0 };
                let code = Arc::new(FileContents::from_source(overwrites_with_calls(
                    writes, statement, errors,
                )));
                group.bench_function(
                    &name,
                    checked(
                        || {
                            assert_eq!(
                                check_module(code.dupe(), "bench", BENCH_FILE),
                                expected,
                                "{name}"
                            )
                        },
                        || check_module(code.dupe(), "bench", BENCH_FILE),
                    ),
                );
            }
        }
    }
    group.finish();
}

/// A function with `names` locals and a long body of the given statements, for the cost of
/// following names through merges.
fn long_function(names: usize, body: impl Iterator<Item = String>) -> String {
    let mut source = String::from("def f(c: int, n: int) -> int:\n");
    for i in 0..names {
        let _ = writeln!(source, "    v{i} = {i}");
    }
    for statement in body {
        source.push_str(&statement);
    }
    source.push_str("    return v0\n");
    source
}

/// A function whose body is one `try` statement, with the body `body` and the clauses `clauses`.
fn try_function(body: impl Iterator<Item = String>, clauses: &str) -> String {
    let mut source = String::from(
        "def g() -> None: ...\n\ndef h() -> bool: ...\n\ndef f() -> None:\n    try:\n",
    );
    for statement in body {
        source.push_str(&statement);
    }
    source.push_str(clauses);
    source
}

/// A function whose body is one `with` statement over `items` context managers that cannot
/// suppress an exception, with the body `body`.
fn with_function(items: usize, body: impl Iterator<Item = String>) -> String {
    let mut source = format!(
        "class Lock:\n    def __enter__(self) -> None: ...\n    def __exit__(self, *args: object) -> None: ...\n\nclass Box:\n    value: int\n\ndef g() -> None: ...\n\ndef f(box: Box) -> None:\n    with {}:\n",
        joined(items, ", ", |k| format!("Lock() as t{k}"))
    );
    for statement in body {
        source.push_str(&statement);
    }
    source
}

fn flow_merges(c: &mut Criterion) {
    let cases = [
        ("many_branches_2k", guarded_overwrites(2000, false)),
        (
            "many_loops_2k",
            long_function(
                100,
                (0..2000).map(|k| {
                    format!(
                        "    for i in range(n):\n        v{} = v{} + 1\n",
                        k % 100,
                        (k * 3) % 100
                    )
                }),
            ),
        ),
        (
            "new_names_in_branches_2k",
            long_function(
                1,
                (0..2000).map(|k| format!("    if c - {k}:\n        w{k} = {k}\n")),
            ),
        ),
        // A branch that a test of a value guards, assigning many names.
        (
            "value_guarded_branch_5k",
            long_function(
                1,
                iter::once("    if n is not None:\n".to_owned())
                    .chain((0..5000).map(|k| format!("        w{k} = {k}\n"))),
            ),
        ),
        // Early exits from a `try` statement, each of which its `finally` body runs on.
        (
            "returns_through_finally_1k",
            long_function(
                200,
                iter::once("    try:\n".to_owned())
                    .chain((0..1000).map(|k| {
                        format!("        if c == {k}:\n            return v{}\n", k % 200)
                    }))
                    .chain(iter::once("    finally:\n        v0 = 0\n".to_owned())),
            ),
        ),
        (
            "nested_branches_and_loops_100",
            long_function(50, {
                let mut indent = String::from("    ");
                (0..100).map(move |k| {
                    let header = if k % 2 == 0 {
                        "if c:".to_owned()
                    } else {
                        format!("for i{k} in range(n):")
                    };
                    let statement = format!("{indent}{header}\n{indent}    v{} = {k}\n", k % 50);
                    indent.push_str("    ");
                    statement
                })
            }),
        ),
        // The body of a `with` statement that may raise after each of many writes, whose join
        // sees the states there: many names written before many writes of one name, and many
        // names each written before one, after a point that may or may not raise.
        (
            "with_body_writes_then_raise_points_1k",
            with_function(
                1,
                (0..1000)
                    .map(|k| format!("        a{k} = {k}\n"))
                    .chain((0..1000).map(|k| format!("        x = {k}\n        g()\n"))),
            ),
        ),
        (
            "with_body_raise_points_after_writes_3k",
            with_function(
                1,
                iter::once("        box.value\n".to_owned())
                    .chain((0..3000).map(|k| format!("        x{k} = {k}\n        g()\n"))),
            ),
        ),
        // A `with` statement over many context managers, each of which may suppress what the
        // later ones raise.
        (
            "with_many_items_200",
            with_function(200, iter::once("        pass\n".to_owned())),
        ),
        (
            "many_loops_in_one_loop_10k",
            long_function(
                100,
                iter::once("    for j in range(n):\n".to_owned()).chain(
                    (0..10000).map(|_| "        for i in range(n):\n            pass\n".to_owned()),
                ),
            ),
        ),
    ];
    let mut group = c.benchmark_group("flow_merges");
    for (name, source) in cases {
        let code = Arc::new(FileContents::from_source(source));
        group.bench_function(
            name,
            checked(
                || {
                    assert_eq!(
                        check_module(code.dupe(), "bench", BENCH_FILE),
                        0,
                        "benchmark `flow_merges/{name}` produced errors"
                    )
                },
                || check_module(code.dupe(), "bench", BENCH_FILE),
            ),
        );
    }
    // The body of a `try` statement that writes many names and then many values of one name, with
    // a call after each that may raise, and that errors where the call has an argument; under a
    // `finally` body, also with a `return` after each.
    let except = "    except ValueError:\n        pass\n";
    let finally = "    finally:\n        pass\n";
    let returning = "\n        if h():\n            return";
    for (name, call, clauses, expected_errors) in [
        ("try_body_writes_then_raise_points_2k", "g()", except, 0),
        (
            "try_body_writes_then_erroring_raise_points_2k",
            "g(1)",
            except,
            2000,
        ),
        ("try_finally_writes_then_raise_points_2k", "g()", finally, 0),
        (
            "try_finally_writes_then_returns_2k",
            &format!("g(){returning}"),
            finally,
            0,
        ),
        (
            "try_finally_writes_then_erroring_returns_2k",
            &format!("g(1){returning}"),
            finally,
            2000,
        ),
    ] {
        let code = Arc::new(FileContents::from_source(try_function(
            (0..2000)
                .map(|k| format!("        a{k} = {k}\n"))
                .chain((0..2000).map(|k| format!("        x = {k}\n        {call}\n"))),
            clauses,
        )));
        group.bench_function(
            name,
            checked(
                || {
                    assert_eq!(
                        check_module(code.dupe(), "bench", BENCH_FILE),
                        expected_errors,
                        "benchmark `flow_merges/{name}`"
                    )
                },
                || check_module(code.dupe(), "bench", BENCH_FILE),
            ),
        );
    }
    group.finish();
}

criterion_group!(
    benches,
    attribute_initialization,
    guarded_initialization,
    stored_condition_chain,
    class_fields_in_with,
    nested_with_dead_end,
    try_join,
    repeated_overwrites,
    flow_merges,
);
