/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use std::collections::HashMap;
use std::path::Path;

use dupe::Dupe;
use pyrefly_build::handle::Handle;
use pyrefly_build::source_db::buck_check::BuckCheckSourceDatabase;
use pyrefly_python::sys_info::SysInfo;
use pyrefly_types::class::Class;
use pyrefly_types::types::Type;
use pyrefly_util::fs_anyhow;
use pyrefly_util::prelude::SliceExt;
use ruff_python_ast::name::Name;
use ruff_source_file::LineIndex;
use ruff_source_file::OneIndexed;
use ruff_source_file::PositionEncoding;
use ruff_source_file::SourceLocation;
use ruff_text_size::TextRange;
use ruff_text_size::TextSize;

use crate::binding::binding::KeyExport;
use crate::state::require::Require;
use crate::state::state::State;
use crate::state::state::StateReader;
pub(crate) use crate::test::harness::TestEnv;
pub(crate) use crate::test::harness::init_test;
pub(crate) use crate::test::harness::report_unreachable_at_warn;
pub(crate) use crate::test::harness::shape_extensions_env;
pub(crate) use crate::test::harness::testcase_for_macro;

pub(crate) struct UnusedSuppressionTestCase {
    pub(crate) name: &'static str,
    pub(crate) code: &'static str,
    pub(crate) expected: &'static str,
}

pub(crate) const UNUSED_SUPPRESSION_TEST_CASES: &[UnusedSuppressionTestCase] = &[
    UnusedSuppressionTestCase {
        name: "own-line CRLF",
        code: "# pyrefly: ignore\r\nx = 1\r\n",
        expected: "x = 1\r\n",
    },
    UnusedSuppressionTestCase {
        name: "inline CRLF",
        code: "x = 1  # pyrefly: ignore\r\n",
        expected: "x = 1\r\n",
    },
    UnusedSuppressionTestCase {
        name: "own-line CR",
        code: "# pyrefly: ignore\rx = 1\r",
        expected: "x = 1\r",
    },
    UnusedSuppressionTestCase {
        name: "inline CR",
        code: "x = 1  # pyrefly: ignore\ry = 2\r",
        expected: "x = 1\ry = 2\r",
    },
    UnusedSuppressionTestCase {
        name: "trailing whitespace",
        code: "x = 1  # pyrefly: ignore   \n",
        expected: "x = 1\n",
    },
    UnusedSuppressionTestCase {
        name: "inline following comment",
        code: "x = 1  # pyrefly: ignore  # noqa\n",
        expected: "x = 1  # noqa\n",
    },
    UnusedSuppressionTestCase {
        name: "own-line following comment",
        code: "# pyrefly: ignore  # noqa\nx = 1\n",
        expected: "# noqa\nx = 1\n",
    },
    UnusedSuppressionTestCase {
        name: "indented own-line",
        code: "def f():\n    # pyrefly: ignore\n    return 1\n",
        expected: "def f():\n    return 1\n",
    },
    UnusedSuppressionTestCase {
        name: "last line without newline",
        code: "x = 1  # pyrefly: ignore",
        expected: "x = 1",
    },
];

/// A source database built the way `pyrefly buck-check` builds one. The manifests list
/// module-relative paths of the checked target's files under `root/src`, of dependency files
/// under `root/deps`, and of toolchain typeshed files under `root/typeshed`. As in fbcode's BUCK
/// files, a file in a top-level `X-shape-stubs` directory is installed in `X-stubs`.
pub(crate) fn buck_check_source_db(
    root: &Path,
    sources: &[&str],
    dependencies: &[&str],
    typeshed: &[&str],
    sys_info: SysInfo,
) -> BuckCheckSourceDatabase {
    let installed_path = |file: &str| match file.split_once('/') {
        Some((dir, rest)) if let Some(package) = dir.strip_suffix("-shape-stubs") => {
            format!("{package}-stubs/{rest}")
        }
        _ => file.to_owned(),
    };
    let manifest = |dir: &str, files: &[&str]| {
        let entries = files.map(|file| (installed_path(file), root.join(dir).join(file), "test"));
        let path = root.join(format!("{dir}.json"));
        fs_anyhow::write(&path, serde_json::to_vec(&entries).unwrap()).unwrap();
        path
    };
    BuckCheckSourceDatabase::from_manifest_files(
        &[manifest("src", sources)],
        &[manifest("deps", dependencies)],
        &[manifest("typeshed", typeshed)],
        sys_info,
        false,
        Vec::new(),
        &[],
    )
    .unwrap()
}

/// A module whose function `f` narrows all 150 attributes of its parameter `x` in turn, more narrows
/// of one name than a narrow chain keeps between checkpoints (`MAX_FLOW_NARROW_DEPTH`), followed by
/// the lines of `tail` in its body.
pub(crate) fn code_after_long_narrow_chain(tail: &str) -> String {
    const N: usize = 150;
    let mut code = String::from("class C:\n");
    for i in 0..N {
        code.push_str(&format!("    a{i}: int | None\n"));
    }
    code.push_str("def f(x: C) -> None:\n");
    for i in 0..N {
        code.push_str(&format!("    assert x.a{i} is not None\n"));
    }
    code.push_str(tail);
    code
}

pub(crate) fn code_frame_of_source_at_range(source: &str, range: TextRange) -> String {
    let index = LineIndex::from_source_text(source);
    let start_loc = index.line_column(range.start(), source);
    let end_loc = index.line_column(range.end(), source);
    if (range.start().checked_add(TextSize::from(1))) == Some(range.end()) {
        let full_line = source
            .lines()
            .nth(start_loc.line.to_zero_indexed())
            .unwrap();
        format!(
            "{} | {}\n{}   {}^",
            start_loc.line,
            full_line,
            " ".repeat(start_loc.line.to_string().len()),
            " ".repeat(start_loc.column.to_zero_indexed())
        )
    } else if start_loc.line == end_loc.line {
        let full_line = source
            .lines()
            .nth(start_loc.line.to_zero_indexed())
            .unwrap();
        format!(
            "{} | {}\n{}   {}{}",
            start_loc.line,
            full_line,
            " ".repeat(start_loc.line.to_string().len()),
            " ".repeat(start_loc.column.to_zero_indexed()),
            "^".repeat(std::cmp::max(
                end_loc.column.to_zero_indexed() - start_loc.column.to_zero_indexed(),
                1
            ))
        )
    } else {
        panic!("Computing multi-line code frame is unsupported for now.")
    }
}

pub(crate) fn code_frame_of_source_at_position(source: &str, position: TextSize) -> String {
    code_frame_of_source_at_range(
        source,
        TextRange::new(position, position.checked_add(TextSize::new(1)).unwrap()),
    )
}

/// Given `source`, this function will find all the positions pointed by the special `# ^` comments.
///
/// e.g. for
/// ```
/// Line 1: x = 42
/// Line 2: #    ^
/// ```
///
/// The position will be the position of `2` in Line 1.
pub(crate) fn extract_cursors_for_test(source: &str) -> Vec<TextSize> {
    let mut ranges = Vec::new();
    let mut prev_line = "";
    let index = LineIndex::from_source_text(source);
    for (line_index, line_str) in source.lines().enumerate() {
        for (row_index, _) in line_str.match_indices('^') {
            if prev_line.len() < row_index {
                panic!("Invalid cursor at {line_index}:{row_index}");
            }
            let position = index.offset(
                SourceLocation {
                    line: OneIndexed::from_zero_indexed(line_index - 1),
                    character_offset: OneIndexed::from_zero_indexed(row_index),
                },
                source,
                PositionEncoding::Utf32,
            );
            ranges.push(position);
        }
        prev_line = line_str;
    }
    ranges
}

pub(crate) fn mk_multi_file_state(
    files: &[(&'static str, &str)],
    default_require_level: Require,
    assert_zero_errors: bool,
) -> (HashMap<&'static str, Handle>, State) {
    mk_multi_file_state_with_env(
        TestEnv::new(),
        files,
        default_require_level,
        assert_zero_errors,
    )
}

pub(crate) fn mk_multi_file_state_with_env(
    mut test_env: TestEnv,
    files: &[(&'static str, &str)],
    default_require_level: Require,
    assert_zero_errors: bool,
) -> (HashMap<&'static str, Handle>, State) {
    for (name, code) in files {
        test_env.add(name, code);
    }
    let (state, handle) = test_env
        .with_default_require_level(default_require_level)
        .to_state();
    let mut handles = HashMap::new();
    for (name, _) in files {
        handles.insert(*name, handle(name));
    }
    if assert_zero_errors {
        let errors = state
            .transaction()
            .get_errors(handles.values())
            .collect_errors()
            .ordinary;
        assert!(
            errors.is_empty(),
            "Expected no errors, but got: {errors:#?}"
        );
    }
    (handles, state)
}

pub(crate) fn mk_multi_file_state_assert_no_errors(
    files: &[(&'static str, &str)],
    default_require_level: Require,
) -> (HashMap<&'static str, Handle>, State) {
    mk_multi_file_state(files, default_require_level, true)
}

fn get_batched_lsp_operations_report_helper(
    files: &[(&'static str, &str)],
    assert_zero_errors: bool,
    get_report: impl Fn(&State, &Handle, TextSize) -> String,
) -> String {
    let (handles, state) = mk_multi_file_state(files, Require::Exports, assert_zero_errors);
    let mut report = String::new();
    for (name, code) in files {
        report.push_str("# ");
        report.push_str(name);
        report.push_str(".py\n");
        let handle = handles.get(name).unwrap();
        for position in extract_cursors_for_test(code) {
            report.push_str(&code_frame_of_source_at_position(code, position));
            report.push('\n');
            report.push_str(&get_report(&state, handle, position));
            report.push_str("\n\n");
        }
        report.push('\n');
    }

    report
}

/// Given a list of `files`, extract the location pointed by the special `#   ^` comments
/// (See `extract_cursors_for_test`), and perform the operation defined by `get_report`.
/// A human-readable report of the results of all specified operations will be returned.
pub(crate) fn get_batched_lsp_operations_report(
    files: &[(&'static str, &str)],
    get_report: impl Fn(&State, &Handle, TextSize) -> String,
) -> String {
    get_batched_lsp_operations_report_helper(files, true, get_report)
}

pub(crate) fn get_batched_lsp_operations_report_allow_error(
    files: &[(&'static str, &str)],
    get_report: impl Fn(&State, &Handle, TextSize) -> String,
) -> String {
    get_batched_lsp_operations_report_helper(files, false, get_report)
}

pub(crate) fn get_batched_lsp_operations_report_no_cursor(
    files: &[(&'static str, &str)],
    get_report: impl Fn(&State, &Handle) -> String,
) -> String {
    get_batched_lsp_operations_report_no_cursor_helper(files, true, get_report)
}

pub(crate) fn get_batched_lsp_operations_report_no_cursor_allow_error(
    files: &[(&'static str, &str)],
    get_report: impl Fn(&State, &Handle) -> String,
) -> String {
    get_batched_lsp_operations_report_no_cursor_helper(files, false, get_report)
}

fn get_batched_lsp_operations_report_no_cursor_helper(
    files: &[(&'static str, &str)],
    assert_zero_errors: bool,
    get_report: impl Fn(&State, &Handle) -> String,
) -> String {
    let (handles, state) = mk_multi_file_state(files, Require::Exports, assert_zero_errors);
    let mut report = String::new();
    for (name, _code) in files {
        report.push_str("# ");
        report.push_str(name);
        report.push_str(".py\n");
        let handle = handles.get(name).unwrap();
        report.push('\n');
        report.push_str(&get_report(&state, handle));
        report.push_str("\n\n");
        report.push('\n');
    }

    report
}

pub(crate) fn mk_state(code: &str) -> (Handle, State) {
    let (state, handle) = TestEnv::one("main", code).to_state();
    (handle("main"), state)
}

pub(crate) fn get_class(name: &str, handle: &Handle, reader: &StateReader) -> Class {
    let solutions = reader.get_solutions(handle).unwrap();

    match solutions.get(&KeyExport(Name::new(name))) {
        Type::ClassDef(cls) => cls.dupe(),
        _ => unreachable!(),
    }
}

#[test]
fn test_inception() {
    assert!(testcase_for_macro(TestEnv::new(), "i: int = 'test'", file!(), line!()).is_err());
}
