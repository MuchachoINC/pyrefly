/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use itertools::Itertools as _;
use pretty_assertions::assert_eq;
use pyrefly_build::handle::Handle;
use pyrefly_python::module::TextRangeWithModule;
use ruff_text_size::TextSize;

use crate::state::state::State;
use crate::test::util::code_frame_of_source_at_range;
use crate::test::util::get_batched_lsp_operations_report;
use crate::test::util::get_batched_lsp_operations_report_allow_error;

fn get_declaration_report(state: &State, handle: &Handle, position: TextSize) -> String {
    let defs = state
        .transaction()
        .goto_declaration(handle, position)
        .unwrap_or_default();
    if !defs.is_empty() {
        defs.into_iter()
            .map(
                |TextRangeWithModule {
                     module: module_info,
                     range,
                 }| {
                    format!(
                        "Declaration Result:\n{}",
                        code_frame_of_source_at_range(module_info.contents(), range)
                    )
                },
            )
            .join("\n")
    } else {
        "Declaration Result: None".to_owned()
    }
}

#[test]
fn goto_declaration_stops_at_import() {
    let code_import_provider: &str = r#"
def f():
    pass
"#;
    let code_test: &str = r#"
from .import_provider import f
bar = f()
#     ^
"#;

    let report = get_batched_lsp_operations_report(
        &[
            ("main", code_test),
            ("import_provider", code_import_provider),
        ],
        get_declaration_report,
    );
    assert_eq!(
        r#"
# main.py
3 | bar = f()
          ^
Declaration Result:
2 | from .import_provider import f
                                 ^


# import_provider.py
"#
        .trim(),
        report.trim()
    );
}

#[test]
fn goto_declaration_aliased_import() {
    let code_import_provider: &str = r#"
# top of module
class Foo: pass
    "#;
    let code_test: &str = r#"
from import_provider import Foo as F
#                                  ^

def f(y: F):
#        ^
    return y
"#;

    let report = get_batched_lsp_operations_report(
        &[
            ("main", code_test),
            ("import_provider", code_import_provider),
        ],
        get_declaration_report,
    );
    assert_eq!(
        r#"
# main.py
2 | from import_provider import Foo as F
                                       ^
Declaration Result:
2 | from import_provider import Foo as F
                                       ^

5 | def f(y: F):
             ^
Declaration Result:
2 | from import_provider import Foo as F
                                       ^


# import_provider.py
"#
        .trim(),
        report.trim()
    );
}

#[test]
fn goto_declaration_module_binding() {
    let code_import_provider: &str = r#"
def helper():
    pass
"#;
    let code_test: &str = r#"
import import_provider

def main():
    import_provider
#   ^
"#;

    let report = get_batched_lsp_operations_report(
        &[
            ("main", code_test),
            ("import_provider", code_import_provider),
        ],
        get_declaration_report,
    );
    assert_eq!(
        r#"
# main.py
5 |     import_provider
        ^
Declaration Result:
2 | import import_provider
           ^^^^^^^^^^^^^^^


# import_provider.py
"#
        .trim(),
        report.trim()
    );
}

#[test]
fn goto_declaration_through_renamed_reexport() {
    let code_lib = r#"
def f():
    pass
"#;
    let code_mid = r#"
from lib import f as g
#               ^
"#;
    let code_main = r#"
import mid
mid.g()
#   ^
"#;
    let report = get_batched_lsp_operations_report(
        &[("main", code_main), ("mid", code_mid), ("lib", code_lib)],
        get_declaration_report,
    );
    assert_eq!(
        r#"
# main.py
3 | mid.g()
        ^
Declaration Result:
2 | from lib import f as g
                         ^


# mid.py
2 | from lib import f as g
                    ^
Declaration Result:
2 | from lib import f as g
                    ^


# lib.py
"#
        .trim(),
        report.trim()
    );
}

// `import foo.bar` after `import foo` binds `foo` again, to the module of the first import, which is
// where go-to-declaration goes from a read of `foo`.
#[test]
fn goto_declaration_module_imported_again_with_a_submodule() {
    let code: &str = r#"
import foo
import foo.bar
foo
# ^
"#;
    let report = get_batched_lsp_operations_report(
        &[("main", code), ("foo", "x = 1\n"), ("foo.bar", "x = 1\n")],
        get_declaration_report,
    );
    assert!(
        report.contains("Declaration Result:\n2 | import foo\n"),
        "{report}"
    );
}

// After a loop whose body imports a submodule of a module imported before the loop, a read of the
// module goes to the import before the loop, which the value entering the loop is.
#[test]
fn goto_declaration_module_imported_again_in_a_loop() {
    let code: &str = r#"
import foo
for _ in []:
    import foo.bar
foo
# ^
"#;
    let report = get_batched_lsp_operations_report(
        &[("main", code), ("foo", "x = 1\n"), ("foo.bar", "x = 1\n")],
        get_declaration_report,
    );
    assert!(
        report.contains("Declaration Result:\n2 | import foo\n"),
        "{report}"
    );
}

// With no import of the module before the loop, the import in the loop has no earlier import to
// link to, and is the declaration (`foo` is unset where the loop does not run, an error).
#[test]
fn goto_declaration_module_imported_only_in_a_loop() {
    let code: &str = r#"
for _ in []:
    import foo.bar
foo
# ^
"#;
    let report = get_batched_lsp_operations_report_allow_error(
        &[("main", code), ("foo", "x = 1\n"), ("foo.bar", "x = 1\n")],
        get_declaration_report,
    );
    assert!(
        report.contains("Declaration Result:\n3 |     import foo.bar\n"),
        "{report}"
    );
}

// `import foo` again after `import foo` adds nothing to the module, so a read of `foo` after both
// declares it at the second import, which the read reaches alone.
#[test]
fn goto_declaration_module_imported_again() {
    let code: &str = r#"
import foo
import foo
foo
# ^
"#;
    let report = get_batched_lsp_operations_report(
        &[("main", code), ("foo", "x = 1\n")],
        get_declaration_report,
    );
    assert!(
        report.contains("Declaration Result:\n3 | import foo\n"),
        "{report}"
    );
}

// The import of `foo` in a `TYPE_CHECKING` suite does not replace the one before it, which is the
// one in use at runtime, so go-to-declaration goes to that one.
#[test]
fn goto_declaration_module_imported_again_for_type_checking() {
    let code: &str = r#"
from typing import TYPE_CHECKING
import foo
if TYPE_CHECKING:
    import foo
foo
# ^
"#;
    let report = get_batched_lsp_operations_report(
        &[("main", code), ("foo", "x = 1\n")],
        get_declaration_report,
    );
    assert!(
        report.contains("Declaration Result:\n3 | import foo\n"),
        "{report}"
    );
}
