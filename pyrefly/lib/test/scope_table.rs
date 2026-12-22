/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Tests of the scope table (`Bindings::scope_table`). Each expectation lists every scope in
//! table order as `kind line:column-line:column < parent`, indented by its depth.

use crate::state::require::Require;
use crate::test::util::mk_multi_file_state;

fn scopes(code: &str) -> String {
    let (handles, state) = mk_multi_file_state(&[("main", code)], Require::Exports, false);
    let handle = handles.get("main").unwrap();
    let answers = state.transaction().get_answers(handle).unwrap();
    let bindings = answers.bindings();
    let rows = bindings.scope_table().debug_rows();
    let module = bindings.module();
    let name = |i: usize| {
        let (kind, range, _) = rows[i];
        format!(
            "{kind:?} {}-{}",
            module.display_pos(range.start()),
            module.display_pos(range.end())
        )
    };
    let depth = |i: usize| std::iter::successors(rows[i].2, |p| rows[*p].2).count();
    (0..rows.len())
        .map(|i| {
            let parent = rows[i]
                .2
                .map_or(String::new(), |p| format!(" < {}", name(p)));
            format!("{}{}{parent}\n", "  ".repeat(depth(i)), name(i))
        })
        .collect()
}

#[test]
fn test_scope_kinds() {
    let code = r#"
class Foo:
    def bar(self) -> None:
        f = lambda x: [y for y in x]
def baz[T](a: T) -> T:
    return a
type Qux[U] = list[U]
"#;
    assert_eq!(
        scopes(code),
        r#"Module 1:1-8:1
  Class 2:1-4:37 < Module 1:1-8:1
    Method 3:5-4:37 < Class 2:1-4:37
      Lambda 4:13-4:37 < Method 3:5-4:37
        Comprehension 4:23-4:37 < Lambda 4:13-4:37
  Annotation 5:1-6:13 < Module 1:1-8:1
    Function 5:1-6:13 < Annotation 5:1-6:13
  TypeAlias 7:1-7:22 < Module 1:1-8:1
"#
    );
}

#[test]
fn test_scopes_in_type_expressions() {
    let code = r#"
class Foo[T: [x for x in (1,)]]: pass
type Bar = (lambda: int)()
def baz(a: [y for y in (1,)]) -> None: pass
"#;
    assert_eq!(
        scopes(code),
        r#"Module 1:1-5:1
  Annotation 2:1-2:38 < Module 1:1-5:1
    Class 2:1-2:38 < Annotation 2:1-2:38
    Comprehension 2:14-2:31 < Annotation 2:1-2:38
  TypeAlias 3:1-3:27 < Module 1:1-5:1
    Lambda 3:13-3:24 < TypeAlias 3:1-3:27
  Function 4:1-4:44 < Module 1:1-5:1
  Comprehension 4:12-4:29 < Module 1:1-5:1
"#
    );
}

#[test]
fn test_class_scopes() {
    let code = r#"
class Foo[T]:
    class Bar: pass
class Baz(list[int]): pass
"#;
    assert_eq!(
        scopes(code),
        r#"Module 1:1-5:1
  Annotation 2:1-3:20 < Module 1:1-5:1
    Class 2:1-3:20 < Annotation 2:1-3:20
      Class 3:5-3:20 < Class 2:1-3:20
  Class 4:1-4:27 < Module 1:1-5:1
"#
    );
}
