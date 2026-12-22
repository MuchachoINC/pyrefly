/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Microbenchmarks of loops, and of the long chains of narrows, stores and attribute writes
//! that loops and branches build.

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

/// `count` repeated `assert x.a is not None` at module scope: a long chain of narrows of one
/// attribute of one name, each read of which looks for where the name's value starts. No errors.
fn repeated_narrows(count: usize) -> String {
    let asserts = joined(count, "\n", |_| "assert x.a is not None".to_owned());
    format!("class Foo:\n    a: int | None = None\nx = Foo()\n{asserts}")
}

/// A function that stores `count` distinct keys of a dict in turn, a long chain of writes whose
/// facets grow with every store, and returns the first and the last key, demanded by an earlier
/// function before the body is checked. No errors.
fn distinct_stores(count: usize) -> String {
    let stores = joined(count, "\n", |i| format!("    x[\"k{i}\"] = 1"));
    format!(
        "def g(x: dict[str, int | None]):\n    return f(x)\n\
         def f(x: dict[str, int | None]):\n{stores}\n    return x[\"k0\"], x[\"k{}\"]",
        count - 1
    )
}

/// A function whose loop body makes `count` identical writes to one attribute, then writes
/// another, demanded by an earlier function before its body: the entries of the loop body form one
/// strongly connected component. No errors.
fn loop_of_identical_stores(count: usize) -> String {
    let stores = joined(count, "\n", |_| "        x.b = 1".to_owned());
    format!(
        "class Foo:\n    a: int = 0\n    b: int = 0\n\
         def g(x: Foo, flag: bool):\n    return f(x, flag)\n\
         def f(x: Foo, flag: bool):\n    x.a = 7\n    while flag:\n{stores}\n        x.a = 2\n    return x.a"
    )
}

/// A function whose loop body narrows one attribute `count` times, then writes it, demanded by an
/// earlier function before its body: each read in the loop looks for where the name's value starts,
/// at the loop's head. No errors.
fn loop_of_repeated_narrows(count: usize) -> String {
    let asserts = joined(count, "\n", |_| "        assert x.a is not None".to_owned());
    format!(
        "class Foo:\n    a: int | None = None\n\
         def g(x: Foo, items: list[int]):\n    return f(x, items)\n\
         def f(x: Foo, items: list[int]):\n    for _ in items:\n{asserts}\n        x.a = None\n    return x.a"
    )
}

/// A function made of `count` consecutive copies of `statement`, each of which writes one attribute
/// with the value in place of `{value}`, demanded by an earlier function before its body: each copy
/// joins its paths into the name's chain. With `erroring`, each write assigns a value of the wrong
/// type and is reported.
fn joined_writes(count: usize, statement: &str, erroring: bool) -> String {
    let value = if erroring { "\"\"" } else { "1" };
    let statements = joined(count, "\n", |_| statement.replace("{value}", value));
    format!(
        "from contextlib import nullcontext, suppress\n\
         class Foo:\n    a: int = 0\n\
         def g(x: Foo, c: bool):\n    return f(x, c)\n\
         def f(x: Foo, c: bool):\n{statements}\n    return x.a"
    )
}

/// `functions` functions, each with `depth` nested `for` loops around `calls` calls in the
/// innermost loop. With `errors`, every call passes an argument of the wrong type.
fn nested_loops_with_calls(functions: usize, depth: usize, calls: usize, errors: bool) -> String {
    let argument = if errors { "\"\"" } else { "0" };
    let indent = "    ".repeat(depth + 1);
    let body = joined(calls, "\n", |_| format!("{indent}use({argument})"));
    let loops = joined(depth, "\n", |d| {
        format!("{}for _ in items:", "    ".repeat(d + 1))
    });
    let functions = joined(functions, "\n", |f| {
        format!("def f{f}(items: list[int]) -> None:\n{loops}\n{body}\n")
    });
    format!("def use(x: int) -> None: ...\n\n{functions}")
}

/// Finding the names that a loop mentions and binds must not get slower per loop as loops nest.
fn nested_loops(c: &mut Criterion) {
    let mut group = c.benchmark_group("nested_loops");
    for depth in [1, 10, 40] {
        for errors in [false, true] {
            let name = format!("depth_{depth}{}", if errors { "_erroring" } else { "" });
            let expected = if errors { 90 * 140 } else { 0 };
            let code = Arc::new(FileContents::from_source(nested_loops_with_calls(
                90, depth, 140, errors,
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
    group.finish();
}

/// `functions` functions that each write `writes` distinct attributes of one object, or one of
/// two attributes in each branch of a test with `branches`, then read the first and last. With
/// `bad`, each function writes a `str` to that attribute instead.
fn attribute_writes(functions: usize, writes: usize, branches: bool, bad: Option<usize>) -> String {
    let attributes = joined(writes, "\n", |i| format!("    a{i}: int"));
    let body = joined(writes, "\n", |i| {
        let value = if bad == Some(i) {
            "'x'".to_owned()
        } else {
            i.to_string()
        };
        if branches {
            let other = (i + 1) % writes;
            format!("    if flag:\n        o.a{i} = {value}\n    else:\n        o.a{other} = {i}")
        } else {
            format!("    o.a{i} = {value}")
        }
    });
    let last = writes - 1;
    let functions = joined(functions, "\n", |j| {
        format!("def f{j}(o: C, flag: bool) -> None:\n{body}\n    print(o.a0, o.a{last})\n")
    });
    format!("class C:\n{attributes}\n\n{functions}")
}

/// `functions` functions that each write `writes` distinct attributes of one object, with a test
/// after every fourth write whose branches write that attribute again and the next one, then read
/// the first and last. With `bad`, each function writes a `str` to that attribute instead.
fn attribute_writes_with_joins(functions: usize, writes: usize, bad: Option<usize>) -> String {
    let attributes = joined(writes + 1, "\n", |i| format!("    a{i}: int"));
    let body = joined(writes, "\n", |i| {
        let value = if bad == Some(i) {
            "'x'".to_owned()
        } else {
            i.to_string()
        };
        let join = if i % 4 == 3 {
            format!(
                "\n    if flag:\n        o.a{i} = 0\n    else:\n        o.a{} = 0",
                i + 1
            )
        } else {
            String::new()
        };
        format!("    o.a{i} = {value}{join}")
    });
    let last = writes - 1;
    let functions = joined(functions, "\n", |j| {
        format!("def f{j}(o: C, flag: bool) -> None:\n{body}\n    print(o.a0, o.a{last})\n")
    });
    format!("class C:\n{attributes}\n\n{functions}")
}

/// One function that narrows `count` attributes of one object, then deletes each attribute and
/// narrows it again, then reads the first and last. With `bad`, it also writes a `str` to that
/// attribute after narrowing it again.
fn delete_and_narrow_again(count: usize, bad: Option<usize>) -> String {
    let attributes = joined(count, "\n", |i| format!("    a{i}: int | None"));
    let narrows = joined(count, "\n", |i| format!("    assert o.a{i} is not None"));
    let again = joined(count, "\n", |i| {
        let write = if bad == Some(i) {
            format!("\n    o.a{i} = 'x'")
        } else {
            String::new()
        };
        format!("    del o.a{i}\n    assert o.a{i} is not None{write}")
    });
    let last = count - 1;
    let function =
        format!("def f(o: C) -> None:\n{narrows}\n{again}\n    print(o.a0, o.a{last})\n");
    format!("class C:\n{attributes}\n\n{function}")
}

/// Each write of an attribute adds a layer of facets on top of the facets that the previous
/// answer holds, so these measure keeping a long chain of layers short.
fn facet_layers(c: &mut Criterion) {
    let (functions, writes) = (64, 96);
    for (name, branches, bad) in [
        ("distinct", false, None),
        ("distinct_error_first", false, Some(0)),
        ("distinct_error_middle", false, Some(writes / 2)),
        ("distinct_error_last", false, Some(writes - 1)),
        ("branches", true, None),
        ("branches_error_middle", true, Some(writes / 2)),
    ] {
        let expected = if bad.is_some() { functions } else { 0 };
        measure(
            c,
            &format!("facet_layers/{name}_{writes}"),
            attribute_writes(functions, writes, branches, bad),
            expected,
        );
    }
    for (name, bad) in [("", None), ("_error_middle", Some(20))] {
        measure(
            c,
            &format!("facet_layers/joins_every_4_of_40{name}"),
            attribute_writes_with_joins(500, 40, bad),
            if bad.is_some() { 500 } else { 0 },
        );
    }
    let count = 4000;
    for (name, bad) in [
        ("", None),
        ("_error_first", Some(0)),
        ("_error_middle", Some(count / 2)),
        ("_error_last", Some(count - 1)),
    ] {
        measure(
            c,
            &format!("facet_layers/delete_and_narrow_again_{count}{name}"),
            delete_and_narrow_again(count, bad),
            usize::from(bad.is_some()),
        );
    }
}

fn narrow_chains(c: &mut Criterion) {
    measure(c, "repeated_narrows_4000", repeated_narrows(4000), 0);
    measure(c, "distinct_stores_5000", distinct_stores(5000), 0);
    for (label, statement, writes) in [
        (
            "with_nullcontext",
            "    with nullcontext():\n        x.a = {value}",
            1,
        ),
        (
            "with_suppress",
            "    with suppress(Exception):\n        x.a = {value}",
            1,
        ),
        (
            "if_else",
            "    if c:\n        x.a = {value}\n    else:\n        x.a = {value}",
            2,
        ),
    ] {
        measure(
            c,
            &format!("{label}_writes_2000"),
            joined_writes(2000, statement, false),
            0,
        );
        measure(
            c,
            &format!("{label}_writes_2000_erroring"),
            joined_writes(2000, statement, true),
            2000 * writes,
        );
    }
    for count in [5000, 10000, 40000] {
        measure(
            c,
            &format!("loop_of_identical_stores_{count}"),
            loop_of_identical_stores(count),
            0,
        );
        measure(
            c,
            &format!("loop_of_repeated_narrows_{count}"),
            loop_of_repeated_narrows(count),
            0,
        );
    }
}

/// Returning a field assigned from another field should not put every intervening write
/// in the cycle, whether the copy goes through a local or not.
fn loop_field_reads(c: &mut Criterion) {
    let count = 5_000;
    let fields = joined(100, "\n", |i| format!("    b{i}: int = 0"));
    for errors in [false, true] {
        let stores = joined(count, "\n", |i| {
            let value = if errors && (i == 0 || i == count / 2 || i == count - 1) {
                "'s'"
            } else {
                "1"
            };
            format!("        x.b{} = {value}", i % 100)
        });
        for (label, copy) in [
            ("direct", "x.a = x.b1"),
            ("local", "y = x.b1\n        x.a = y"),
        ] {
            let suffix = if errors { "_erroring" } else { "" };
            measure(
                c,
                &format!("loop_field_reads/{label}_{count}{suffix}"),
                format!(
                    "class Foo:\n    a: int = 0\n{fields}\n\
                 def g(x: Foo, flag: bool):\n    return f(x, flag)\n\
                 def f(x: Foo, flag: bool):\n    x.a = 7\n    while flag:\n{stores}\n        {copy}\n    return x.a"
                ),
                if errors { 3 } else { 0 },
            );
        }
    }
}

/// The fields depend on one another, so splitting the stores would only add work.
fn loop_carried(c: &mut Criterion) {
    for errors in [false, true] {
        let operand = if errors { "'s'" } else { "n" };
        let functions = joined(500, "\n", |i| {
            format!(
                "def f{i}(x: Foo, values: list[int]) -> int:\n    x.a = 0\n    x.b = 0\n    for n in values:\n        x.b = x.a\n        x.a = x.b + {operand}\n    return x.a\n"
            )
        });
        measure(
            c,
            if errors {
                "loop_carried_erroring"
            } else {
                "loop_carried"
            },
            format!("class Foo:\n    a: int = 0\n    b: int = 0\n{functions}"),
            if errors { 500 } else { 0 },
        );
    }
}

/// Write `fields` attributes in turn. An augmented assignment keeps the stores in the
/// cycle so the benchmark exercises forcing even when plain writes can be projected.
/// With `errors`, every tenth store assigns a value of the wrong type.
fn loop_of_field_stores(count: usize, fields: usize, errors: bool) -> String {
    let declarations = joined(fields, "\n", |i| format!("    b{i}: int = 0"));
    let stores = joined(count, "\n", |i| {
        let value = if errors && i % 10 == 9 { "'s'" } else { "1" };
        format!("        x.b{} = {value}", i % fields)
    });
    format!(
        "class Foo:\n    a: int = 0\n{declarations}\n\
         def g(x: Foo, flag: bool):\n    return f(x, flag)\n\
         def f(x: Foo, flag: bool):\n    x.a = 7\n    while flag:\n        x.b0 += 0\n{stores}\n        x.a = 2\n    return x.a"
    )
}

fn loop_field_stores(c: &mut Criterion) {
    let count = 5000;
    for fields in [2, 100, 1000] {
        for errors in [false, true] {
            let suffix = if errors { "_erroring" } else { "" };
            measure(
                c,
                &format!("loop_field_stores/{fields}_fields_{count}{suffix}"),
                loop_of_field_stores(count, fields, errors),
                if errors { count / 10 } else { 0 },
            );
        }
    }
}

/// At the loop head, `x.a` settles before the stores that carry it through the body.
/// They all use the current value on the last pass, including any ill-typed stores.
fn loop_convergence(c: &mut Criterion) {
    for errors in [false, true] {
        let functions = joined(100, "\n", |i| {
            let stores = joined(60, "\n", |j| {
                let value = if errors && matches!(j, 0 | 30 | 59) {
                    "'s'"
                } else {
                    "1"
                };
                format!("        x.b = {value}")
            });
            format!(
                "def f{i}(x: Foo, flag: bool) -> int:\n    x.a = 7\n    while flag:\n{stores}\n        x.a = 2\n    return x.a\n"
            )
        });
        measure(
            c,
            if errors {
                "loop_convergence_erroring"
            } else {
                "loop_convergence"
            },
            format!("class Foo:\n    a: int = 0\n    b: int = 0\n{functions}"),
            if errors { 300 } else { 0 },
        );
    }
}

criterion_group!(
    benches,
    nested_loops,
    facet_layers,
    narrow_chains,
    loop_field_reads,
    loop_carried,
    loop_convergence,
    loop_field_stores,
);
