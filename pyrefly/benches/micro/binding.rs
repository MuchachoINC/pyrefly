/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Microbenchmarks of binding, of the use-def walk over the bindings, and of the suggestions
//! for unresolved names.

use std::cell::LazyCell;
use std::collections::HashSet;
use std::env;
use std::fmt::Write as _;
use std::hint::black_box;
use std::iter;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::LazyLock;

use criterion::BatchSize;
use criterion::Bencher;
use criterion::Criterion;
use criterion::criterion_group;
use dupe::Dupe;
use pyrefly::library::library::library::library::FileContents;
use pyrefly::library::library::library::library::Require;
use pyrefly::library::library::library::library::UseDefBench;
use pyrefly_build::handle::Handle;
use pyrefly_graph::index::Index;
use pyrefly_graph::index_map::IndexMap;
use pyrefly_python::module_name::ModuleName;
use pyrefly_python::module_path::ModulePath;
use pyrefly_python::sys_info::PythonPlatform;
use pyrefly_python::sys_info::PythonVersion;
use pyrefly_python::sys_info::SysInfo;
use pyrefly_util::suggest::Candidate;
use pyrefly_util::suggest::best_suggestion;
use pyrefly_util::suggest::char_mask;
use ruff_python_ast::name::Name;

use crate::BENCH_FILE;
use crate::SHARED_STATE;
use crate::check_module;
use crate::check_module_at;
use crate::checked;
use crate::flow;
use crate::joined;

// ---------------------------------------------------------------------------
// Unknown-name suggestion search
// ---------------------------------------------------------------------------

/// The name every case searches for. Twelve characters, matching the real
/// unresolved names in the Configerator config that motivated this: they are
/// short thrift type names like `ColumnSchema` and `Int64ColumnType`.
const MISSING: &str = "ColumnSchema";

/// Names visible in the scope the missing name is looked up against.
///
/// `Spread` varies their length the way ordinary source does. `Long` makes
/// every one far longer than the missing name, which is the production shape:
/// a Thrift IDL wildcard-imported ~94,000 generated enum members, all around
/// forty characters, into a module scope. `SameLength` makes every one exactly
/// as long as the missing name, so no candidate can be rejected on length and
/// every single one reaches the distance computation.
enum ScopeShape {
    Spread,
    Long,
    SameLength,
}

/// One name of the given shape. Kept separate from `scope_names` so that the
/// whole-file cases below do not have to follow it as later commits change what
/// the direct cases need alongside each name.
fn scope_name(i: usize, shape: &ScopeShape) -> String {
    match shape {
        ScopeShape::Spread => format!("Cand{}{i:07}", "Q".repeat(i % 37)),
        ScopeShape::Long => format!("Cand{}{i:07}", "Q".repeat(29)),
        // Four, plus eight digits, is the length of `MISSING`.
        ScopeShape::SameLength => format!("Cand{i:08}"),
    }
}

/// Paired with each name's character length, the way the static scope records
/// it, so the benchmark measures the same work the binder does.
fn scope_names(count: usize, shape: &ScopeShape) -> Vec<(Name, u32, u32)> {
    (0..count)
        .map(|i| {
            let name = Name::new(scope_name(i, shape));
            let (char_len, mask) = name.as_str().chars().fold((0u32, 0u32), |(len, mask), c| {
                (len + 1, mask | char_mask(c))
            });
            (name, char_len, mask)
        })
        .collect()
}

/// Stand-in for the builtins wildcard, which every lookup searches after the
/// enclosing scopes. Typeshed's `builtins.pyi` exports a few hundred names and,
/// unlike generated scope names, they are short and varied.
fn builtin_names() -> Vec<Name> {
    (0..250)
        .map(|i| Name::new(format!("bltn_{}{i:03}", "z".repeat(i % 11))))
        .collect()
}

/// One `best_suggestion` call shaped like the real one: the names in scope
/// innermost first with their lengths already known, then the builtins at a
/// priority no scope can reach.
fn search(missing: &Name, scope: &[(Name, u32, u32)], builtins: &[Name]) -> Option<Name> {
    best_suggestion(
        missing,
        scope
            .iter()
            .enumerate()
            .map(|(i, (name, char_len, mask))| {
                Candidate::new(name, *char_len as usize, *mask, i % 4)
            })
            .chain(builtins.iter().map(|n| Candidate::measured(n, usize::MAX))),
    )
}

/// A whole file: `scope` names in scope, then `missing` references to a name
/// that is not.
///
/// The cases above call `best_suggestion` directly, which measures the search
/// itself. These reach it the way the binder does, so they also cover walking
/// the scopes to collect candidates and deciding whether the error is worth
/// reporting -- work that a direct call cannot see.
fn unresolved_names(scope: usize, missing: usize, shape: &ScopeShape) -> String {
    let mut source = String::new();
    for i in 0..scope {
        source.push_str(&format!("{} = 1\n", scope_name(i, shape)));
    }
    for i in 0..missing {
        source.push_str(&format!("_r{i} = {MISSING}\n"));
    }
    source
}

fn suggestion_whole_file(c: &mut Criterion) {
    let mut group = c.benchmark_group("suggestion_whole_file");
    for (shape, label) in [
        (ScopeShape::Long, "unresolved_long"),
        (ScopeShape::Spread, "unresolved_spread"),
        (ScopeShape::SameLength, "unresolved_same_length"),
    ] {
        let name = format!("{label}_1k_scope_100_missing");
        let code = Arc::new(FileContents::from_source(unresolved_names(
            1000, 100, &shape,
        )));
        group.bench_function(
            &name,
            checked(
                || {
                    assert_eq!(
                        check_module(code.dupe(), "bench", BENCH_FILE),
                        100,
                        "benchmark `{name}` produced an unexpected error count"
                    )
                },
                || check_module(code.dupe(), "bench", BENCH_FILE),
            ),
        );
    }
    group.finish();
}

/// The same shape as `unresolved_names`, except that the names bound to the
/// unresolved one are module-level exports rather than private.
///
/// A module below `Require::Errors` still solves its exported keys, so making
/// these exports is what guarantees the unresolved name is actually looked up
/// rather than left for a solve that never happens.
fn exported_unresolved_names(scope: usize, missing: usize, shape: &ScopeShape) -> String {
    let mut source = String::new();
    for i in 0..scope {
        let _ = writeln!(source, "{} = 1", scope_name(i, shape));
    }
    for i in 0..missing {
        let _ = writeln!(source, "r{i} = {MISSING}");
    }
    source
}

/// A file loaded below `Require::Errors`, where every error it produces is
/// discarded.
///
/// This is what a module pulled in behind the file the user is editing looks
/// like: bound, because something needs its types, but silenced. An unresolved
/// name in one is still noticed while binding, so working out what the author
/// might have meant is pure waste -- the answer has nowhere to go. The
/// benchmark is that waste, and it should cost almost nothing.
fn suggestion_discarded_errors(c: &mut Criterion) {
    let code = Arc::new(FileContents::from_source(exported_unresolved_names(
        1000,
        100,
        &ScopeShape::Long,
    )));
    let mut group = c.benchmark_group("suggestion_whole_file");
    group.bench_function(
        "discarded_errors_1k_scope_100_missing",
        checked(
            || {
                // Checked, the same source has to produce one error per unresolved name, or
                // it no longer holds the names whose lookup this is here to measure.
                assert_eq!(
                    check_module(code.dupe(), "bench", BENCH_FILE),
                    100,
                    "the source should hold one unresolved name per error"
                );
                assert_eq!(
                    check_module_at(code.dupe(), "bench", BENCH_FILE, Require::Exports),
                    0,
                    "a module below `Require::Errors` should report nothing"
                );
            },
            || check_module_at(code.dupe(), "bench", BENCH_FILE, Require::Exports),
        ),
    );
    group.finish();
}

fn suggestion_search(c: &mut Criterion) {
    let builtins = builtin_names();
    let absent = Name::new(MISSING);

    // What almost every real lookup looks like: a handful of names in scope and
    // the builtins behind them. Worth measuring separately because the builtin
    // tail is a fixed cost paid on every unresolved name, however small the
    // file.
    let small = scope_names(200, &ScopeShape::Spread);
    c.bench_function("suggestion_small_scope", |b| {
        b.iter(|| black_box(search(black_box(&absent), &small, &builtins)))
    });

    // A genuine typo, so a match is found early and tightens the bound for
    // every candidate after it. The names are built when the benchmark runs, so
    // that the process CodSpeed starts for each other benchmark does not build
    // them.
    let names = LazyLock::new(|| scope_names(100_000, &ScopeShape::Spread));
    let typo = Name::new(format!("Cand{}0000123", "Q".repeat(12)));
    c.bench_function("suggestion_typo_100k", |b| {
        let names = &*names;
        b.iter(|| black_box(search(black_box(&typo), names, &builtins)))
    });
}

// ---------------------------------------------------------------------------
// Suggestion search: real identifiers
// ---------------------------------------------------------------------------

/// Collect the identifiers in `source`, which needs no parser: the search only
/// ever sees names, and every name is an ASCII identifier run.
fn push_identifiers(source: &str, out: &mut HashSet<String>) {
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            // The search skips one-character candidates, so they are noise here.
            if i - start > 1 {
                out.insert(source[start..i].to_owned());
            }
        } else {
            i += 1;
        }
    }
}

/// Every identifier in the bundled stubs, ordered so the corpus is stable.
///
/// The generated shapes above differ only in a filler run and a digit tail, so
/// each one holds nearly the same characters as the next. That makes them an
/// honest test of the length filter and a misleading one for the character
/// mask, which rejects on precisely the variety they lack: measured against
/// these stubs a real name reaches the distance computation 6.6% of the time,
/// against the generated ones 58%. Only real names put that filter under the
/// pressure it sees in production.
static REAL_IDENTIFIERS: LazyLock<Vec<Name>> = LazyLock::new(|| {
    let mut set = HashSet::new();
    for contents in pyrefly_bundled::bundled_typeshed()
        .expect("bundled typeshed should extract")
        .values()
    {
        push_identifiers(contents, &mut set);
    }
    for contents in pyrefly_bundled::bundled_third_party_stubs()
        .expect("bundled typeshed third-party stubs should extract")
        .values()
    {
        push_identifiers(contents, &mut set);
    }
    for contents in pyrefly_bundled::bundled_third_party()
        .expect("bundled third-party stubs should extract")
        .values()
    {
        push_identifiers(contents, &mut set);
    }
    let mut names: Vec<String> = set.into_iter().collect();
    names.sort();
    names.into_iter().map(Name::new).collect()
});

/// `count` identifiers spread across the whole corpus. Striding rather than
/// taking a prefix keeps the sample from being all names beginning with `_`.
fn real_scope(count: usize) -> Vec<(Name, u32, u32)> {
    let stride = (REAL_IDENTIFIERS.len() / count).max(1);
    REAL_IDENTIFIERS
        .iter()
        .step_by(stride)
        .take(count)
        .map(|name| {
            let (char_len, mask) = name.as_str().chars().fold((0u32, 0u32), |(len, mask), c| {
                (len + 1, mask | char_mask(c))
            });
            (name.clone(), char_len, mask)
        })
        .collect()
}

/// The real builtins wildcard, which every lookup searches after the enclosing
/// scopes. The stand-in above is uniform where these are short and varied, and
/// this tail is paid on every unresolved name, so its character spread matters.
fn real_builtins() -> Vec<Name> {
    let files = pyrefly_bundled::bundled_typeshed().expect("bundled typeshed should extract");
    let contents = files
        .get(Path::new("builtins.pyi"))
        .expect("bundled typeshed should contain builtins.pyi");
    let mut set = HashSet::new();
    push_identifiers(contents, &mut set);
    let mut names: Vec<String> = set.into_iter().collect();
    names.sort();
    names.into_iter().map(Name::new).collect()
}

/// `name` with one character replaced, the way a real misspelling arrives.
fn misspell(name: &Name) -> Name {
    let chars: Vec<char> = name.as_str().chars().collect();
    let at = chars.len() / 2;
    let replacement = if chars[at] == 'x' { 'q' } else { 'x' };
    Name::new(
        chars
            .iter()
            .enumerate()
            .map(|(i, c)| if i == at { replacement } else { *c })
            .collect::<String>(),
    )
}

fn suggestion_real(c: &mut Criterion) {
    // Built when a benchmark first runs, so that the process CodSpeed starts for
    // each other benchmark does not read every bundled stub.
    let corpus = LazyLock::new(|| (real_builtins(), real_scope(100_000)));

    // No candidate is close, so every one has to be rejected. This is the shape
    // production hits on a file full of names from an import that failed.
    let unknown = Name::new("Zqxjkvwmpfghbd");
    c.bench_function("suggestion_real_unknown", |b| {
        let (builtins, scope) = &*corpus;
        assert!(
            search(&unknown, scope, builtins).is_none(),
            "`suggestion_real_unknown` found a match, so it no longer measures the rejection path"
        );
        b.iter(|| black_box(search(black_box(&unknown), scope, builtins)))
    });

    // An ordinary typo: the name it was meant to be is in scope, one edit away.
    c.bench_function("suggestion_real_typo", |b| {
        let (builtins, scope) = &*corpus;
        let target = &scope[scope.len() / 2].0;
        let typo = misspell(target);
        assert_eq!(
            search(&typo, scope, builtins).as_ref(),
            Some(target),
            "`suggestion_real_typo` should recover the name it misspells"
        );
        b.iter(|| black_box(search(black_box(&typo), scope, builtins)))
    });

    // The same, but misspelling one of the long generated names, which select a
    // wider distance tier and survive the length filter against more candidates.
    c.bench_function("suggestion_real_long_typo", |b| {
        let (builtins, scope) = &*corpus;
        let longest = &scope
            .iter()
            .max_by_key(|(name, _, _)| name.as_str().len())
            .expect("scope is not empty")
            .0;
        let long_typo = misspell(longest);
        assert_eq!(
            search(&long_typo, scope, builtins).as_ref(),
            Some(longest),
            "`suggestion_real_long_typo` should recover the name it misspells"
        );
        b.iter(|| black_box(search(black_box(&long_typo), scope, builtins)))
    });
}

/// A file whose unresolved references sit at the bottom of `depth` nested
/// scopes, so each lookup walks every enclosing scope rather than just the
/// module. Every fourth level is a class, whose names the code blocks nested
/// inside it cannot see, so the walk also has to do its skipping.
fn nested_scopes(depth: usize, per_scope: usize, missing: usize) -> String {
    let mut source = String::new();
    for level in 0..depth {
        let pad = "    ".repeat(level);
        if level % 4 == 3 && level + 1 < depth {
            let _ = writeln!(source, "{pad}class C{level}:");
        } else if level > 0 && (level - 1) % 4 == 3 {
            // Directly under a class inserted above: take `self` so the
            // missing-receiver check does not inflate the expected error count.
            let _ = writeln!(source, "{pad}def f{level}(self):");
        } else {
            let _ = writeln!(source, "{pad}def f{level}():");
        }
        let inner = "    ".repeat(level + 1);
        for i in 0..per_scope {
            let _ = writeln!(source, "{inner}n{level}_{i} = 1");
        }
    }
    let inner = "    ".repeat(depth);
    for i in 0..missing {
        let _ = writeln!(source, "{inner}_r{i} = {MISSING}");
    }
    source
}

fn suggestion_nested(c: &mut Criterion) {
    let code = Arc::new(FileContents::from_source(nested_scopes(16, 60, 20)));
    let mut group = c.benchmark_group("suggestion_whole_file");
    group.bench_function(
        "nested_scopes_16_deep",
        checked(
            || {
                assert_eq!(
                    check_module(code.dupe(), "bench", BENCH_FILE),
                    20,
                    "benchmark `suggestion_whole_file/nested_scopes` produced an unexpected error count"
                )
            },
            || check_module(code.dupe(), "bench", BENCH_FILE),
        ),
    );
    group.finish();
}

/// A module whose function `f` has `body`, with the names that the use-def shapes read.
fn use_def_module(body: &str) -> String {
    format!(
        "from contextlib import nullcontext\n\
         class C:\n    a: int = 0\n\
         def g() -> int | None: ...\n\
         def f(c: int, xs: list[int]) -> None:\n{body}"
    )
}

/// The shapes that `use_def_walk` measures, each with its number of repetitions.
fn use_def_shapes() -> Vec<(String, String)> {
    let shape = |name: &str, n: usize, head: &str, each: &dyn Fn(usize) -> String| {
        let mut body = head.to_owned();
        for i in 0..n {
            body.push_str(&each(i));
        }
        (format!("{name}_{n}"), use_def_module(&body))
    };
    let mut shapes = vec![
        // A chain of assignments, each read seeing one definition.
        shape("straight_line", 5000, "    x0 = c\n", &|i| {
            format!("    x{} = x{i}\n", i + 1)
        }),
        // Joins of two definitions, under `if` statements that each narrow `c`.
        shape("branches", 5000, "", &|i| {
            format!("    if c:\n        x{i} = 1\n    else:\n        x{i} = 2\n    print(x{i})\n")
        }),
        // Names that a loop sets, read in the loop where the path entering it leaves them unset.
        shape("loops", 5000, "", &|i| {
            format!("    for v in xs:\n        if v:\n            y{i} = v\n        print(y{i})\n")
        }),
        // The joins after `with` statements whose bodies write an attribute of the name.
        shape("with_writes", 2000, "    x = C()\n", &|_| {
            "    with nullcontext():\n        x.a = 1\n    print(x)\n".to_owned()
        }),
        // Erroring code: names found nowhere, reads after a `del`, reads after a `del` of an
        // attribute, and reads in unreachable code.
        shape("unbound", 5000, "", &|i| format!("    print(missing{i})\n")),
        shape("deletes", 5000, "", &|i| {
            format!("    x{i} = 1\n    del x{i}\n    print(x{i})\n")
        }),
        shape("attribute_deletes", 5000, "    x = C()\n", &|_| {
            "    del x.a\n    print(x)\n".to_owned()
        }),
        shape("unreachable", 5000, "    x = c\n    return\n", &|_| {
            "    print(x)\n".to_owned()
        }),
    ];
    // Chains that each read may walk back through, at three sizes, to show whether the cost of a
    // read grows with the chain.
    for n in [1000, 5000, 10000] {
        shapes.push(shape("narrows", n, "    x = g()\n", &|_| {
            "    if x is not None:\n        pass\n    print(x)\n".to_owned()
        }));
        shapes.push(shape("attribute_writes", n, "    x = C()\n", &|i| {
            format!("    x.a = {i}\n    print(x)\n")
        }));
        shapes.push(shape("item_writes", n, "    x = {}\n", &|i| {
            format!("    x[{i}] = {i}\n    print(x)\n")
        }));
        shapes.push(shape(
            "elif_chain",
            n,
            "    if c == -1:\n        x = -1\n",
            &|i| format!("    elif c == {i}:\n        x = {i}\n"),
        ));
    }
    // A chain of narrows above a join of 16 definitions, with a read after each narrow.
    let wide_join: String = iter::once("    if c == 0:\n        x = 0\n".to_owned())
        .chain((1..15).map(|i| format!("    elif c == {i}:\n        x = {i}\n")))
        .chain(iter::once("    else:\n        x = 15\n".to_owned()))
        .collect();
    shapes.push(shape(
        "narrows_above_a_wide_join",
        10000,
        &wide_join,
        &|_| "    if x is not None:\n        pass\n    print(x)\n".to_owned(),
    ));
    // The assignment in each `if` reaches every later read, so the cost of a read grows with the
    // number of `if` statements before it, here with and without 8 narrows after each `if`.
    for n in [250, 500, 1000] {
        shapes.push(shape("sequential_ifs", n, "    x = 0\n", &|i| {
            format!("    if c:\n        x = {i}\n    print(x)\n")
        }));
        shapes.push(shape("ifs_between_narrows", n, "    x = g()\n", &|i| {
            format!(
                "    if c:\n        x = {i}\n{}    print(x)\n",
                "    if x is not None:\n        pass\n".repeat(8)
            )
        }));
    }
    shapes
}

/// Finding the definition that go-to-definition takes for every name read of a module, as
/// references and the reports do, with one walk for all of the module's reads or a new walk for
/// each, on chains that each read may walk back through, at three sizes. The module is bound once,
/// before the measurement, without solving it.
fn definition_lookup(c: &mut Criterion) {
    let mut group = c.benchmark_group("definition_lookup");
    group.sample_size(10);
    let narrows = "    if x is not None:\n        pass\n    print(x)\n";
    for n in [1000, 5000, 10000] {
        let shapes = [
            ("narrows", format!("    x = g()\n{}", narrows.repeat(n))),
            (
                "attribute_writes",
                format!(
                    "    x = C()\n{}",
                    (0..n)
                        .map(|i| format!("    x.a = {i}\n    print(x)\n"))
                        .collect::<String>()
                ),
            ),
            // Erroring code on the same chains: a name found nowhere, a name read after its
            // `del`, and deletions of an attribute between the narrows.
            ("unbound_narrows", narrows.repeat(n)),
            (
                "deleted_narrows",
                format!("    x = g()\n    del x\n{}", narrows.repeat(n)),
            ),
            (
                "attribute_deletes_between_narrows",
                format!(
                    "    x = C()\n{}",
                    "    if x is not None:\n        pass\n    del x.a\n    print(x)\n".repeat(n)
                ),
            ),
        ];
        for (name, body) in shapes {
            // Both lookup strategies share one module. Binding it at registration
            // would also bind it in every unrelated benchmark process.
            let walk = LazyCell::new(|| UseDefBench::new(&use_def_module(&body)));
            group.bench_function(format!("{name}_{n}_one_walk"), |b| {
                let walk = LazyCell::force(&walk);
                b.iter(|| black_box(walk.find_every_definition(true)))
            });
            // A walk for each read takes time quadratic in the length of a chain. The growth
            // shows at 1,000 reads already, and at 5,000 reads one iteration takes seconds, which
            // makes the benchmark too slow to run under CodSpeed's simulation.
            if n == 1000 {
                group.bench_function(format!("{name}_{n}_a_walk_each"), |b| {
                    let walk = LazyCell::force(&walk);
                    b.iter(|| black_box(walk.find_every_definition(false)))
                });
            }
        }
    }
    group.finish();
}

/// Building the def-use index of a module, which walks every name read of it once, over the long
/// chains of `definition_lookup`, and over erroring code on them. The module is bound once, before
/// the measurement, without solving it.
fn def_use_index(c: &mut Criterion) {
    let mut group = c.benchmark_group("def_use_index");
    group.sample_size(10);
    let narrows = "    if x is not None:\n        pass\n    print(x)\n";
    for n in [1000, 5000, 10000] {
        let shapes = [
            ("narrows", format!("    x = g()\n{}", narrows.repeat(n))),
            (
                "attribute_writes",
                format!(
                    "    x = C()\n{}",
                    (0..n)
                        .map(|i| format!("    x.a = {i}\n    print(x)\n"))
                        .collect::<String>()
                ),
            ),
            ("unbound_narrows", narrows.repeat(n)),
            (
                "deleted_narrows",
                format!("    x = g()\n    del x\n{}", narrows.repeat(n)),
            ),
            (
                "attribute_deletes_between_narrows",
                format!(
                    "    x = C()\n{}",
                    "    if x is not None:\n        pass\n    del x.a\n    print(x)\n".repeat(n)
                ),
            ),
        ];
        for (name, body) in shapes {
            // Binding the module at registration would also bind it in every unrelated benchmark
            // process.
            let bench = LazyCell::new(|| UseDefBench::new(&use_def_module(&body)));
            group.bench_function(format!("{name}_{n}"), |b| {
                let bench = LazyCell::force(&bench);
                b.iter(|| black_box(bench.index_every_read()))
            });
        }
    }
    group.finish();
}

/// Walking every name read of a module to the definitions that reach it, over generated modules
/// that each stress one shape of the bindings. The module is bound once, before the measurement,
/// without solving it.
fn use_def_walk(c: &mut Criterion) {
    let mut group = c.benchmark_group("use_def_walk");
    for (name, source) in use_def_shapes() {
        group.bench_function(name, |b| {
            let walk = UseDefBench::new(&source);
            b.iter(|| black_box(walk.walk_every_read()))
        });
    }
    group.finish();
}

/// Only binding is timed. Each iteration gets a fresh transaction through exports,
/// which Criterion drops after the measurement.
fn bench_binding(b: &mut Bencher, code: &Arc<FileContents>, require: Require) {
    let handle = Handle::new(
        ModuleName::from_str("bench"),
        ModulePath::memory(PathBuf::from(BENCH_FILE)),
        SysInfo::new(PythonVersion::default(), PythonPlatform::default()),
    );
    b.iter_batched_ref(
        || SHARED_STATE.prepare_binding_benchmark(&handle, code.dupe(), require),
        |bind| black_box(bind()),
        BatchSize::PerIteration,
    );
}

/// Build snippets inside the selected benchmark: CodSpeed may run each case in a separate process.
fn binding(c: &mut Criterion) {
    let mut group = c.benchmark_group("binding");
    // Isolate insertion from the cost of visiting a definition. A pair of
    // offsets stands in for the source range of an identifier.
    group.bench_function("key_table", |b| {
        b.iter_batched_ref(
            || (Index::new(), IndexMap::new()),
            |(keys, values)| {
                for start in 0..4096u32 {
                    let idx = keys.insert((start, start + 1));
                    values.insert(idx, start);
                }
                black_box((keys, values));
            },
            BatchSize::PerIteration,
        );
    });

    // Keep the large doubling sweep out of CodSpeed. Validate each selected input only once,
    // outside the binding measurement, even when Criterion runs many batches.
    let sizes: &[usize] = if env::var("PYREFLY_GUARDED_FACT_SWEEP").as_deref() == Ok("1") {
        &[4000, 8000, 16000]
    } else {
        &[400]
    };
    let shapes: [(&str, fn(usize, bool) -> String); 6] = [
        ("overwrite", flow::guarded_overwrites),
        ("distinct", flow::guarded_initializations),
        ("guard_write", flow::guarded_guard_writes),
        ("active_guard_write", flow::guarded_active_guard_writes),
        ("delete", flow::guarded_deletes),
        ("deleted_name", flow::guarded_deleted_names),
    ];
    for (shape, generate) in shapes {
        for (case, errors) in [("ok", false), ("error", true)] {
            for &count in sizes {
                let name = format!("guarded_{shape}_{case}_{count}");
                let code = LazyCell::new(|| {
                    let code = Arc::new(FileContents::from_source(generate(count, errors)));
                    assert_eq!(
                        check_module(code.dupe(), "bench", BENCH_FILE),
                        if errors { 3 } else { 0 },
                        "{name}"
                    );
                    code
                });
                group.bench_function(&name, |b| bench_binding(b, &code, Require::Errors));
            }
        }
    }

    let mut bench = |name: &str, require: Require, generate: fn() -> String| {
        group.bench_function(name, |b| {
            let code = Arc::new(FileContents::from_source(generate()));
            bench_binding(b, &code, require);
        });
    };

    // Many syntax nodes per binding. Open files must keep their original tree.
    fn literals() -> String {
        format!(
            "items = [{}]\n",
            joined(1024, ", ", |i| format!("({i}, 'value', [{i}])"))
        )
    }
    bench("literals_check", Require::Errors, literals);
    bench("literals_index", Require::Indexing, literals);
    bench("literals_open", Require::Everything, literals);

    bench("definitions", Require::Errors, || {
        joined(768, "\n", |i| format!("item_{i}: int = {i}"))
    });
    bench("name_reads", Require::Errors, || {
        let reads = "    use(local, local, value, value)\n".repeat(512);
        format!("value = 1\ndef f(local: int, use):\n{reads}")
    });
    bench("imported_calls", Require::Errors, || {
        let calls = "    use(convert(int, x), typing.cast(str, x))\n".repeat(192);
        format!(
            "import typing\nfrom typing import cast as convert\ndef f(x: object, use):\n{calls}"
        )
    });
    bench("nested_captures", Require::Errors, || {
        joined(96, "\n", |i| {
            format!(
                "def f{i}(x: int, y: int, unused: int):\n    z = x + y\n    def inner(a: int):\n        return a + x + z + z\n    return inner"
            )
        })
    });
    bench("local_uses", Require::Errors, || {
        let params = joined(48, ", ", |i| format!("p{i}: int"));
        let body = joined(192, "\n", |i| {
            format!(
                "    x{i} = p{}\n    x{i} = x{i} + p{}",
                i % 48,
                (i + 1) % 48
            )
        });
        format!("def f({params}):\n{body}\n")
    });
    bench("class_fallback", Require::Errors, || {
        let fields = joined(128, "\n", |i| {
            format!("    if flag:\n        x{i} = 1\n    y{i} = x{i}")
        });
        let globals = joined(128, "\n", |i| format!("x{i} = None"));
        format!("{globals}\nflag: bool = False\nclass C:\n{fields}\n")
    });
    bench("flow_joins", Require::Errors, || {
        let arms = "    if flag:\n        x = y\n    else:\n        y = x\n".repeat(128);
        format!("def f(flag: bool, x: int, y: int):\n{arms}    return x + y\n")
    });
    bench("decorated_methods", Require::Errors, || {
        joined(64, "\n", |i| {
            format!(
                "class C{i}:\n    field: int = {i}\n    @staticmethod\n    def f(x: int) -> int:\n        if x:\n            return x\n        return 0"
            )
        })
    });
    bench("open_scopes", Require::Everything, || {
        joined(192, "\n", |i| {
            format!("def f{i}(x: int):\n    y = x\n    return y")
        })
    });
    bench("reassignments", Require::Errors, || {
        let writes = "    x = x + 1\n".repeat(512);
        format!("def f(x: int):\n{writes}    return x\n")
    });
    bench("narrowing_calls", Require::Errors, || {
        let guards = "    if isinstance(x, (int, str)):\n        use(x)\n".repeat(128);
        format!("def f(x: object, use):\n{guards}")
    });
    bench("assignment_targets", Require::Errors, || {
        let stores = "    obj.a, items[i] = pair\n    obj.b = items[i] = pair\n    items[i] += 1\n"
            .repeat(96);
        format!("def f(obj, items, i: int, pair):\n{stores}")
    });
}

criterion_group!(
    benches,
    binding,
    use_def_walk,
    definition_lookup,
    def_use_index,
    suggestion_search,
    suggestion_whole_file,
    suggestion_real,
    suggestion_nested,
    suggestion_discarded_errors,
);
