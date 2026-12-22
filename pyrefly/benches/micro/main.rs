/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Microbenchmarks for Pyrefly type checking, run with the `criterion` benchmark
//! harness.
//!
//! Each case builds a synthetic Python snippet that stresses one part of the
//! checker and times a single in-memory check of it, or of one step of it.
//! `SHARED_STATE` pre-initializes the stdlib once, so only the snippet's check is
//! measured, and each case asserts its expected error count before it is measured,
//! so a scenario that stops exercising the intended path fails loudly instead of
//! silently measuring nothing.
//!
//! The cases are grouped into one module for each part of the checker they stress:
//! `flow` for joins of branches, `with` statements and `try` statements; `loops`
//! for loops and long chains of narrows and writes; `types` for type system
//! features; and `binding` for binding, the use-def walk and name suggestions.
//! CodSpeed CI runs each module in a job of its own, selected by the module's file
//! name, so add a case to the module for the part of the checker it stresses, and
//! split a module, with a job for the new module, when its job gets too slow.
//!
//! Build mode matters: must be optimized. Buck requires `@fbcode//mode/opt`
//! (or `opt-clang-thinlto` for final numbers); Cargo `cargo bench` builds the
//! optimized bench profile (release-like) by default, `cargo run` needs `--release`.
//!
//! Run with cargo: `cargo bench -p pyrefly --bench micro`
//! Run with buck: `buck run @fbcode//mode/opt fbcode//pyrefly/pyrefly:micro_bench -- --bench`

mod binding;
mod flow;
mod loops;
mod types;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::LazyLock;

use criterion::Bencher;
use criterion::Criterion;
use criterion::criterion_main;
use dupe::Dupe;
use pyrefly::library::library::library::library::FileContents;
use pyrefly::library::library::library::library::Require;
use pyrefly::library::library::library::library::State;
use pyrefly_build::handle::Handle;
use pyrefly_config::config::ConfigFile;
use pyrefly_config::error_kind::ErrorKind;
use pyrefly_config::error_kind::Severity;
use pyrefly_config::finder::ConfigFinder;
use pyrefly_python::module_name::ModuleName;
use pyrefly_python::module_path::ModulePath;
use pyrefly_python::sys_info::PythonPlatform;
use pyrefly_python::sys_info::PythonVersion;
use pyrefly_python::sys_info::SysInfo;
use pyrefly_util::arc_id::ArcId;
use pyrefly_util::thread_pool::ThreadCount;
use pyrefly_util::timer::set_timing_enabled;

const BENCH_FILE: &str = "bench.py";

/// Single-threaded state with stdlib pre-initialized.
static SHARED_STATE: LazyLock<State> = LazyLock::new(|| {
    // Disable the type checker's profiling timers: each `Instant::now()` is a
    // `clock_gettime` syscall under instrumentation and the benchmark doesn't need them.
    set_timing_enabled(false);
    let sys_info = SysInfo::new(PythonVersion::default(), PythonPlatform::default());
    let config = {
        let mut c = ConfigFile::default();
        c.python_environment.python_version = Some(PythonVersion::default());
        c.python_environment.python_platform = Some(PythonPlatform::default());
        // Skip interpreter discovery: `configure()` otherwise spawns `python3` to
        // probe site-packages. The snippets only use stdlib from bundled typeshed.
        c.interpreters.skip_interpreter_query = true;
        c.python_environment.site_package_path = Some(Vec::new());
        c.root
            .errors
            .get_or_insert_default()
            .set_error_severity(ErrorKind::ImplicitAnyLambda, Severity::Error);
        c.configure();
        ArcId::new(c)
    };
    let finder = ConfigFinder::new_constant(config);
    // Inline (no rayon pool): a pooled run would block this thread on a `futex`
    // while a worker does the check. Inline keeps the whole check on this thread.
    let state = State::new(finder, ThreadCount::Inline);
    // Force stdlib init by running an empty module.
    let h = Handle::new(
        ModuleName::from_str("_bench_init"),
        ModulePath::memory(PathBuf::from("_bench_init.py")),
        sys_info,
    );
    let mut t = state.new_committable_transaction(Require::Errors, None);
    t.as_mut().set_memory(vec![(
        PathBuf::from("_bench_init.py"),
        Some(Arc::new(FileContents::from_source(String::new()))),
    )]);
    t.as_mut().run(&[h], Require::Errors, None);
    state.commit_transaction(t, None);
    state
});

fn check_module(code: Arc<FileContents>, module: &str, path: &str) -> usize {
    check_module_at(code, module, path, Require::Errors)
}

/// Check a module at a given require level.
///
/// Below `Require::Errors` the module is loaded with `ErrorStyle::Never`, so
/// every error it produces is discarded. It is still bound: binding is what
/// produces the types a dependent module reads, and binding is also where an
/// unresolved name is noticed. Work done there on behalf of an error is
/// therefore still reachable at this level, and still thrown away.
fn check_module_at(code: Arc<FileContents>, module: &str, path: &str, require: Require) -> usize {
    check_module_error_counts(code, module, path, require).0
}

fn check_module_error_counts(
    code: Arc<FileContents>,
    module: &str,
    path: &str,
    require: Require,
) -> (usize, usize) {
    let sys_info = SysInfo::new(PythonVersion::default(), PythonPlatform::default());
    let h = Handle::new(
        ModuleName::from_str(module),
        ModulePath::memory(PathBuf::from(path)),
        sys_info,
    );
    let mut t = SHARED_STATE.transaction();
    t.set_memory(vec![(PathBuf::from(path), Some(code))]);
    t.run(&[h.dupe()], require, None);
    let errors = t.get_errors([&h]);
    let collected = errors.collect_errors();
    (collected.ordinary.len(), collected.disabled.len())
}

/// Join a range `0..n` into a single string, formatting each index with `f` and
/// separating with `sep`. Most snippet generators are just a few of these joins
/// stitched together with fixed headers.
fn joined(n: usize, sep: &str, mut f: impl FnMut(usize) -> String) -> String {
    let mut out = String::new();
    for i in 0..n {
        if i != 0 {
            out.push_str(sep);
        }
        out.push_str(&f(i));
    }
    out
}

/// Register a criterion benchmark that repeats a check of `source`, after asserting
/// once that the check produces `expected_errors`. The assertion guards against a
/// scenario silently drifting to a different error count (and therefore measuring
/// something other than intended).
fn measure(c: &mut Criterion, name: &str, source: String, expected_errors: usize) {
    measure_module(c, name, source, expected_errors, "bench", BENCH_FILE);
}

fn measure_module(
    c: &mut Criterion,
    name: &str,
    source: String,
    expected_errors: usize,
    module: &str,
    path: &str,
) {
    let code = Arc::new(FileContents::from_source(source));
    c.bench_function(
        name,
        checked(
            || {
                assert_eq!(
                    check_module(code.dupe(), module, path),
                    expected_errors,
                    "benchmark `{name}` produced an unexpected error count"
                )
            },
            || check_module(code.dupe(), module, path),
        ),
    );
}

/// Run `check` on the benchmark's first run, then measure `routine`.
///
/// CodSpeed runs each benchmark in its own copy of this process, and every copy
/// registers every benchmark, so a check made when a benchmark is registered would
/// run once for every benchmark in the suite.
fn checked<O>(check: impl FnOnce(), mut routine: impl FnMut() -> O) -> impl FnMut(&mut Bencher) {
    let mut check = Some(check);
    move |b| {
        if let Some(check) = check.take() {
            check();
        }
        b.iter(&mut routine);
    }
}

criterion_main!(
    flow::benches,
    loops::benches,
    types::benches,
    binding::benches
);
