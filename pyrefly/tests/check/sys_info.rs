/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use pyrefly_python::sys_info::PythonPlatform;
use pyrefly_python::sys_info::PythonVersion;

use crate::test::util::TestEnv;
use crate::testcase;

testcase!(
    test_sys_version,
    r#"
from typing import assert_type
import sys
if sys.version_info >= (3, 0):
    X = str
else:
    X = int
assert_type(X(), str)

if sys.version_info == (2, 7):
    Y = str
else:
    Y = int
assert_type(Y(), int)

if sys.version_info < (3, 0, 0):
    Z = str
else:
    Z = int
assert_type(Z(), int)

if sys.version_info[0] == 3:
    A = str
else:
    A = int
assert_type(A(), str)

if sys.version_info[0] == 2:
    B = str
else:
    B = int
assert_type(B(), int)

if sys.version_info[1] >= 6:
    C = str
else:
    C = int
assert_type(C(), str)

if sys.version_info.minor >= 6:
    D = str
else:
    D = int
assert_type(D(), str)

if sys.version_info.major == 3:
    E = str
else:
    E = int
assert_type(E(), str)
"#,
);

testcase!(
    test_class_under_version,
    r#"
from typing import assert_type
import sys
if sys.version_info >= (3, 0):
    class Bar:
        def magic(self) -> "Foo":
            return Foo()
    class Foo: ...

    assert_type(Bar().magic(), Foo)
"#,
);

testcase!(
    test_bool_literals,
    r#"
from typing import assert_type
if True:
    X = str
else:
    X = int  # E: This code is unreachable
assert_type(X(), str)

if False:
    Y = str  # E: This code is unreachable
else:
    Y = int
assert_type(Y(), int)

if not(False):
    X = str
else:
    X = int  # E: This code is unreachable
assert_type(X(), str)

if not(True):
    Y = str  # E: This code is unreachable
else:
    Y = int
assert_type(Y(), int)
"#,
);

testcase!(
    test_typechecking_constant,
    r#"
import typing
import typing_extensions as te
from typing import TYPE_CHECKING, assert_type
if TYPE_CHECKING:
    X0 = str
else:
    X0 = int
assert_type(X0(), str)

if typing.TYPE_CHECKING:
    X1 = str
else:
    X1 = int
assert_type(X1(), str)

if not TYPE_CHECKING:
    Y0 = str
else:
    Y0 = int
assert_type(Y0(), int)

if not typing.TYPE_CHECKING:
    Y1 = str
else:
    Y1 = int
assert_type(Y1(), int)

if te.TYPE_CHECKING:
    Z1 = str
else:
    Z1 = bool
assert_type(Z1(), str)
"#,
);

testcase!(
    test_typechecking_with_pyrefly_constant,
    TestEnv::one("foo", "TYPE_CHECKING_WITH_PYREFLY: bool = False"),
    r#"
from typing import assert_type
from foo import TYPE_CHECKING_WITH_PYREFLY

if TYPE_CHECKING_WITH_PYREFLY:
    X0 = str
else:
    X0 = int
assert_type(X0(), str)

import foo
if foo.TYPE_CHECKING_WITH_PYREFLY:
    X1 = str
else:
    X1 = int
assert_type(X1(), str)
"#,
);

testcase!(
    test_platform,
    r#"
from typing import assert_type
import sys
if sys.platform == "linux":
    X = str
else:
    X = int
assert_type(X(), str)

if sys.platform.startswith("win"):
    Y = str
elif sys.platform.startswith("lin"):
    Y = int
else:
    Y = None
assert_type(Y(), int)
"#,
);

testcase!(
    test_platform_ternary_linux,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import subprocess
import sys

value: int = subprocess.CREATE_NO_WINDOW if sys.platform == "win32" else 0
inverted: int = 0 if sys.platform != "win32" else subprocess.CREATE_NO_WINDOW

def condition() -> bool:
    return False

subprocess.CREATE_NO_WINDOW if condition() else 0  # E: No attribute `CREATE_NO_WINDOW` in module `subprocess`
"#,
);

testcase!(
    test_platform_ternary_windows,
    TestEnv::new_with_platform(PythonPlatform::windows()),
    r#"
import subprocess
import sys

value: int = subprocess.CREATE_NO_WINDOW if sys.platform == "win32" else "not windows"
inverted: int = "not windows" if sys.platform != "win32" else subprocess.CREATE_NO_WINDOW
"#,
);

testcase!(
    test_platform_ternary_walrus,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
from typing import Literal, assert_type
import sys

(skipped_body := 1) if sys.platform == "win32" else (live_else := 2)
(live_body := 3) if sys.platform == "linux" else (skipped_else := 4)
assert_type(live_else, Literal[2])
assert_type(live_body, Literal[3])

(outer := ((nested_skipped := 1) if sys.platform == "win32" else (nested_live := 2)))
assert_type(outer, Literal[2])
assert_type(nested_live, Literal[2])

[(comp_skipped_body := 1) if sys.platform == "win32" else (comp_live_else := 2) for _ in [0]]
[(comp_live_body := 3) if sys.platform == "linux" else (comp_skipped_else := 4) for _ in [0]]
[(comp_outer := ((comp_nested_skipped := 1) if sys.platform == "win32" else 2)) for _ in [0]]
"#,
);

testcase!(
    test_platform_ternary_yield_in_skipped_orelse,
    TestEnv::new_with_platform(PythonPlatform::windows()),
    r#"
from typing import Generator, assert_type
import sys

def gen() -> Generator[int, None, None]:
    x = 1 if sys.platform == "win32" else (yield 2)
    raise NotImplementedError

assert_type(gen(), Generator[int, None, None])
"#,
);

testcase!(
    test_platform_ternary_yield_in_skipped_body,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
from typing import Generator, assert_type
import sys

def gen() -> Generator[int, None, None]:
    x = (yield 2) if sys.platform == "win32" else 1
    raise NotImplementedError

assert_type(gen(), Generator[int, None, None])
"#,
);

testcase!(
    test_platform_membership,
    r#"
from typing import assert_type
import sys
if sys.platform in ("linux", "darwin"):
    X = str
else:
    X = int
assert_type(X(), str)

if sys.platform not in {"win32", "cygwin"}:
    Y = str
else:
    Y = int
assert_type(Y(), str)

if sys.platform in ["linux", "win32"]:
    Z = str
else:
    Z = int
assert_type(Z(), str)
"#,
);

testcase!(
    test_os_name,
    r#"
from typing import assert_type
import os
if os.name == "posix":
    X = str
else:
    X = int
assert_type(X(), str)

if os.name == "nt":
    Y = str
else:
    Y = int
assert_type(Y(), int)

if os.name != "posix":
    Z = str
else:
    Z = int
assert_type(Z(), int)
"#,
);

testcase!(
    test_sys_version_release_level,
    TestEnv::new_with_version(PythonVersion::new(3, 14, 0)),
    r#"
from typing import assert_type
import sys
if sys.version_info >= (3, 14, 0, "beta"):
    X = str
else:
    X = int
assert_type(X(), str)

if sys.version_info < (3, 14, 0, "candidate", 1):
    Y = str
else:
    Y = int
assert_type(Y(), int)
"#,
);

testcase!(
    test_sys_version_subscript,
    TestEnv::new_with_version(PythonVersion::new(3, 13, 0)),
    r#"
from typing import assert_type
import sys
if sys.version_info[:2] >= (3, 10):
    X = str
else:
    X = int
assert_type(X(), str)

if sys.version_info[0] == 3:
    Y = str
else:
    Y = int
assert_type(Y(), str)

if sys.version_info == (3, 13):
    Z = str
else:
    Z = int
assert_type(Z(), str)

if sys.version_info == (3, 13, 0):
    W = str
else:
    W = int
assert_type(W(), str)

if sys.version_info in ((3, 13), (3, 12)):
    V = str
else:
    V = int
assert_type(V(), str)

if sys.version_info not in {(3, 12), (3, 11)}:
    U = str
else:
    U = int
assert_type(U(), str)
"#,
);

testcase!(
    test_sys_info_with_or,
    r#"
from typing import TYPE_CHECKING, Literal, assert_type
x = True

if x or TYPE_CHECKING:
    y = ""
else:
    y = 1

assert_type(y, Literal[''])
"#,
);

testcase!(
    test_sys_version_unpack_alias,
    TestEnv::new_with_version(PythonVersion::new(3, 11, 0)),
    r#"
import sys
import typing
import typing_extensions
from typing import TypedDict, assert_type

if sys.version_info >= (3, 11):
    Unpack = typing.Unpack
else:
    Unpack = typing_extensions.Unpack

class Kwargs(TypedDict, total=False):
    x: int

def f(**kwargs: Unpack[Kwargs]) -> None:
    assert_type(kwargs, Kwargs)
"#,
);

testcase!(
    test_version_guard_and_short_circuit,
    r#"
if False:
    A = 3  # E: This code is unreachable

if False:
    B = 3  # E: This code is unreachable

if False:
    C = 3  # E: This code is unreachable


def test_and_basic() -> None:
    # `and` short-circuits on False: A in the condition and body are unreachable.
    if False and A:
        _ = A  # E: This code is unreachable

def test_and_longer_chain() -> None:
    # Both B and C are gated: the guard short-circuits before reaching them.
    if False and B and C:
        _ = B  # E: This code is unreachable
        _ = C

def test_and_three_guards() -> None:
    # Three consecutive False guards in a single and-chain.
    if False and A and B and C:
        _ = A  # E: This code is unreachable
        _ = B
        _ = C

def test_or_basic() -> None:
    # `or` short-circuits when the left side is *true*. False on the left
    # means the right side IS evaluated — the name is unknown.
    if False or A:  # E: Could not find name `A`
        pass

def test_or_always_true_guard() -> None:
    # True → right side is unreachable.
    if True or A:
        pass

def test_or_longer_chain() -> None:
    # Chain: first element is always-true, so B and C are never evaluated.
    if True or B or C:
        pass

def test_and_body_unreachable() -> None:
    # An `if False` body is also unreachable; accessing A inside it is fine.
    if False:
        _ = A  # E: This code is unreachable

def test_no_guard_produces_error() -> None:
    # Baseline: without any guard, accessing A must produce an error.
    A  # E: Could not find name `A`
"#,
);

testcase!(
    test_typechecking_unpack_alias,
    r#"
import typing
import typing_extensions
from typing import TYPE_CHECKING, TypedDict, assert_type

if TYPE_CHECKING:
    GuardedUnpack = typing.Unpack
else:
    GuardedUnpack = typing_extensions.Unpack

class Kwargs(TypedDict, total=False):
    x: int

def f(**kwargs: GuardedUnpack[Kwargs]) -> None:
    assert_type(kwargs, Kwargs)
"#,
);

testcase!(
    test_negative_platform_gate_import,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import sys

def darwin_only_example() -> int:
    if sys.platform != "darwin":
        return 0

    from fcntl import F_FULLFSYNC  # If tested on mac laptop this will be a Pyrefly FP
    return F_FULLFSYNC

def linux_only_example() -> int:
    if sys.platform != "linux":
        return 0
    from socket import SO_DOMAIN   # If tested on Linux machine this will be a Pyrefly FP
    return SO_DOMAIN
"#,
);

testcase!(
    test_python_3_14,
    TestEnv::new_with_version(PythonVersion::new(3, 14, 0)),
    "",
);

testcase!(
    test_python_3_13,
    TestEnv::new_with_version(PythonVersion::new(3, 13, 0)),
    "",
);

testcase!(
    test_python_3_12,
    TestEnv::new_with_version(PythonVersion::new(3, 12, 0)),
    "",
);

testcase!(
    test_python_3_11,
    TestEnv::new_with_version(PythonVersion::new(3, 11, 0)),
    "",
);

testcase!(
    test_python_3_10,
    TestEnv::new_with_version(PythonVersion::new(3, 10, 0)),
    "",
);

testcase!(
    test_python_3_9,
    TestEnv::new_with_version(PythonVersion::new(3, 9, 0)),
    "",
);

testcase!(
    test_python_3_8,
    TestEnv::new_with_version(PythonVersion::new(3, 8, 0)),
    "",
);

testcase!(
    test_python_3_7,
    TestEnv::new_with_version(PythonVersion::new(3, 7, 0)),
    "",
);

// https://github.com/pyrefly-org/pyrefly/issues/3756: a module-level `TYPE_CHECKING` constant is
// treated as `True` by type checkers and `False` at runtime, so it must have type `bool`.
testcase!(
    test_type_checking_constant_bad_annotation,
    r#"
TYPE_CHECKING: str = ""  # E: TYPE_CHECKING
"#,
);

testcase!(
    test_type_checking_constant_bad_value,
    r#"
TYPE_CHECKING = 1  # E: `TYPE_CHECKING` must have type `bool`
"#,
);

// The canonical `from typing import TYPE_CHECKING` is an import, not an assignment, so it is fine.
testcase!(
    test_type_checking_constant_import_ok,
    r#"
from typing import TYPE_CHECKING
if TYPE_CHECKING:
    x: int = 1
"#,
);

testcase!(
    test_type_checking_constant_define_ok,
    r#"
TYPE_CHECKING = False
TYPE_CHECKING_WITH_PYREFLY: bool = False
"#,
);

// A local variable that merely shares the name is not the module-level constant, so don't flag it.
testcase!(
    test_type_checking_constant_local_ok,
    r#"
def f() -> None:
    TYPE_CHECKING: str = ""
"#,
);

// We check the type is `bool`; we do not additionally require the value to be `False`, so a
// `True` value (a runtime bug) is currently accepted.
testcase!(
    bug = "TYPE_CHECKING = True is a runtime bug but is not flagged (we only check the type)",
    test_type_checking_constant_true_not_flagged,
    r#"
TYPE_CHECKING = True
"#,
);

// A class attribute that merely shares the name is not the module-level sentinel.
testcase!(
    test_type_checking_constant_class_attr_ok,
    r#"
class C:
    TYPE_CHECKING: str = ""
"#,
);

// `TYPE_CHECKING_WITH_PYREFLY` is also recognized, so a bad definition is flagged too.
testcase!(
    test_type_checking_with_pyrefly_bad,
    r#"
TYPE_CHECKING_WITH_PYREFLY = 1  # E: must have type `bool`
"#,
);

// Annotation-only declarations route through a different binding, so we don't check them yet.
testcase!(
    bug = "annotation-only `TYPE_CHECKING: str` (no value) is not yet flagged",
    test_type_checking_constant_annotation_only_not_flagged,
    r#"
TYPE_CHECKING: str
"#,
);

// Stub (`.pyi`) files have no runtime and conventionally initialize typing constants to placeholder
// values (e.g. `TYPE_CHECKING = 1` in mypy's test fixtures), so the check is skipped there.
testcase!(
    test_type_checking_constant_stub_ok,
    TestEnv::one_with_path("foo", "foo.pyi", "TYPE_CHECKING = 1"),
    r#"
import foo
"#,
);

// A line continuation joins the walrus to the `if`, so the parser recovers a ternary
// whose test `SysInfo` decides is false, and `q` is defined in the skipped branch.
testcase!(
    test_walrus_continued_into_statically_false_if,
    r#"
import sys

# E: Invalid annotated assignment target
(q := 1) \
if sys.version_info >= (3, 99):  # E: Expected `else`, found `:` # E: Expected an expression
    pass  # E: Unexpected indentation
"#,
);

testcase!(
    test_walrus_in_statically_decided_ternary,
    r#"
import sys
y = (q := 1) if sys.version_info >= (3, 99) else 2
z = 3 if sys.version_info >= (3, 0) else (r := 4)
w = [(s := 5) if sys.version_info >= (3, 99) else 6 for _ in range(1)]
"#,
);

// A test that the configuration rules out still runs, and control continues past it on the
// path on which it is false, which keeps what the test assigned.
testcase!(
    test_walrus_in_ruled_out_if_test,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import sys
from typing import assert_type
def foo() -> int: ...

if sys.platform == "win32":
    pass
elif (n := foo()) and sys.platform == "darwin":
    pass
assert_type(n, int)

if (k := foo()) and sys.platform == "win32":
    pass
assert_type(k, int)

if sys.platform == "win32":
    pass
elif (j := foo()) and sys.platform == "darwin":
    pass
else:
    assert_type(j, int)

def f(c: bool, d: bool) -> None:
    if c:
        return
    elif (m := foo()) and sys.platform == "darwin":
        pass
    assert_type(m, int)
    if c:
        return
    elif (p := foo()) and d:
        pass
    assert_type(p, int)
"#,
);

testcase!(
    test_inactive_code,
    TestEnv::new().enable_inactive_code_error(),
    r#"
import sys
import typing
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    X = int
else:
    class X: ...  # E: This code is inactive for the current type-checking configuration
    Y = 1

if not typing.TYPE_CHECKING:
    Z = 1  # E: inactive

if sys.version_info < (3, 0):
    print(1)  # E: inactive
elif sys.version_info >= (3, 0):
    print(2)
else:
    print(3)  # E: inactive

while sys.version_info < (3, 0):
    w: int = ""  # E: inactive
"#,
);

// A test that the configuration decides is false still runs, so it is checked even though
// its suite is skipped. Operands after one that decides the test, and tests after a suite
// that the configuration chooses, do not run under this configuration, so they stay
// unchecked, as the operands of a conditional expression do.
testcase!(
    test_statically_false_test_is_checked,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import sys
from typing import TYPE_CHECKING

def foo() -> int: ...

if undefined_a and sys.platform == "win32":  # E: Could not find name `undefined_a`
    pass
elif undefined_b and sys.platform == "darwin":  # E: Could not find name `undefined_b`
    pass
if foo(1) and sys.version_info < (3, 0):  # E: Expected 0 positional arguments
    pass
if sys.platform == "win32":
    pass
elif foo(2) and not TYPE_CHECKING:  # E: Expected 0 positional arguments
    pass

def bar() -> None:
    if undefined_c and sys.platform == "win32":  # E: Could not find name `undefined_c`
        pass

class Baz:
    if undefined_d and not TYPE_CHECKING:  # E: Could not find name `undefined_d`
        x = 1

if sys.platform == "win32" and undefined_e:
    pass
if sys.platform == "linux":
    pass
elif undefined_f:
    pass

assert undefined_h or sys.version_info >= (3, 0)  # E: Could not find name `undefined_h`
"#,
);

// An operand that the configuration decides short-circuits a boolean operation, so the
// operands after it, which never run under this configuration, are not checked.
testcase!(
    test_operand_decided_by_environment_short_circuits,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import subprocess
import sys
from typing import Literal, assert_type

def foo() -> bool: ...

if sys.platform == "win32" and subprocess.CREATE_NO_WINDOW:
    pass
x = 1 if sys.platform == "win32" and subprocess.CREATE_NO_WINDOW else 2
assert_type(sys.platform == "win32" and subprocess.CREATE_NO_WINDOW, Literal[False])
assert_type(sys.platform == "linux" or subprocess.CREATE_NO_WINDOW, Literal[True])
assert_type((sys.platform == "win32" and "foo") or "bar", Literal["bar"])
assert_type(foo() and sys.platform == "win32" and subprocess.CREATE_NO_WINDOW, Literal[False])
foo() and subprocess.CREATE_NO_WINDOW  # E: No attribute `CREATE_NO_WINDOW` in module `subprocess`
"#,
);

// The environment idioms themselves are neither redundant conditions nor implicit `bool`s.
testcase!(
    test_statically_false_environment_idioms,
    TestEnv::new_with_platform(PythonPlatform::linux())
        .enable_implicit_bool_error()
        .enable_inactive_code_error(),
    r#"
import os
import sys
import typing
from typing import TYPE_CHECKING

if sys.platform == "win32":
    pass  # E: inactive
elif sys.platform.startswith("darwin"):
    pass  # E: inactive
if sys.platform in ("win32", "cygwin"):
    pass  # E: inactive
if os.name == "nt":
    pass  # E: inactive
if sys.version_info < (3, 0):
    pass  # E: inactive
if sys.version_info[0] == 2:
    pass  # E: inactive
if not typing.TYPE_CHECKING:
    pass  # E: inactive
if not TYPE_CHECKING:
    pass  # E: inactive
"#,
);

testcase!(
    test_inactive_code_in_unreachable_code,
    TestEnv::new().enable_inactive_code_error(),
    r#"
import sys

def f() -> None:
    return
    if sys.version_info < (3, 0):  # E: This code is unreachable
        print(1)
"#,
);

testcase!(
    test_inactive_code_suppression,
    TestEnv::new().enable_inactive_code_error(),
    r#"
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    pass
else:
    x = 1  # pyrefly: ignore[inactive-code]
    y = 2
"#,
);

// A `while` loop whose test the configuration rules out is skipped like an `if` suite whose test
// it rules out: nothing in the body is checked, and the body is reported as inactive when the
// test reads the environment, or as unreachable when it does not.
testcase!(
    test_while_ruled_out_by_configuration,
    TestEnv::new_with_platform(PythonPlatform::linux()).enable_inactive_code_error(),
    r#"
import os
import sys

def foo() -> bool: ...

while sys.platform == "win32":
    bar  # E: inactive
    x: int = ""
while foo() and sys.platform == "win32":
    bar  # E: inactive
    x: int = ""
while sys.version_info < (3, 0) and foo():
    bar  # E: inactive
    x: int = ""
while not (foo() or os.name == "posix"):
    bar  # E: inactive
    x: int = ""
while False:
    bar  # E: This code is unreachable
    x: int = ""
while foo() and False:
    bar  # E: This code is unreachable
    x: int = ""
"#,
);

// The test of a `while` loop that the configuration rules out still runs, and so does the `else`
// clause, since control leaves the loop through the false test.
testcase!(
    test_while_ruled_out_test_and_else_checked,
    TestEnv::new_with_platform(PythonPlatform::linux()).enable_inactive_code_error(),
    r#"
import sys

while bar and sys.platform == "win32":  # E: Could not find name `bar`
    pass  # E: inactive
else:
    x: int = ""  # E: `Literal['']` is not assignable to `int`
while False:
    pass  # E: This code is unreachable
else:
    y: int = ""  # E: `Literal['']` is not assignable to `int`
"#,
);

// A name that only a skipped `while` body defines behaves like one that only a skipped `if` suite
// defines.
testcase!(
    test_while_ruled_out_defines_name,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import sys

if sys.platform == "win32":
    a = 1
print(a)  # E: Could not find name `a`
while sys.platform == "win32":
    b = 1
print(b)  # E: Could not find name `b`
if False:
    c = 1  # E: This code is unreachable
print(c)  # E: Could not find name `c`
while False:
    d = 1  # E: This code is unreachable
print(d)  # E: Could not find name `d`

def foo() -> None:
    if sys.platform == "win32":
        a = 1
    print(a)  # E: `a` is uninitialized
    while sys.platform == "win32":
        b = 1
    print(b)  # E: `b` is uninitialized
    if False:
        c = 1  # E: This code is unreachable
    print(c)  # E: `c` is uninitialized
    while False:
        d = 1  # E: This code is unreachable
    print(d)  # E: `d` is uninitialized
"#,
);

// Python decides that a function is a generator from its syntax, so a `yield` in a skipped body
// still makes it one.
testcase!(
    test_while_ruled_out_yield,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import sys
from typing import AsyncGenerator, Generator

def foo() -> Generator[int, None, None]:
    while sys.platform == "win32":
        yield 1

def bar() -> Generator[int, None, None]:
    while False:
        yield 1

async def baz() -> AsyncGenerator[int, None]:
    while sys.platform == "win32":
        yield 1
"#,
);

// Python decides a function's locals from every binding in its body, so a binding in a skipped
// `while` body makes the name local to the whole function, as one in a skipped `if` suite does.
// At module scope, the skipped body leaves the earlier definition in place.
testcase!(
    test_while_ruled_out_binding_makes_local,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import sys
from typing import Literal, assert_type

x = 1

def if_local() -> None:
    if sys.platform == "win32":
        x = 2
    print(x)  # E: `x` is uninitialized

def while_local() -> None:
    while sys.platform == "win32":
        x = 2
    print(x)  # E: `x` is uninitialized

def while_false_local() -> None:
    while False:
        x = 2  # E: This code is unreachable
    print(x)  # E: `x` is uninitialized

def while_local_only() -> None:
    while sys.platform == "win32":
        y = 2
    print(y)  # E: `y` is uninitialized

while sys.platform == "win32":
    x = 4
assert_type(x, Literal[1])
"#,
);

// Python applies a `global` or `nonlocal` declaration to the whole function, even in a suite that
// never runs, and reports an assignment before it. A skipped `while` body behaves as a skipped `if`
// suite does.
testcase!(
    test_while_ruled_out_declaration,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import sys
from typing import Literal, assert_type

x = 1

def if_global() -> None:
    if sys.platform == "win32":
        global x
    assert_type(x, Literal[1])
    x = 3

def while_global() -> None:
    while sys.platform == "win32":
        global x
    assert_type(x, Literal[1])
    x = 3

def if_assigned_before() -> None:
    x = 2
    if sys.platform == "win32":
        global x  # E: `x` was assigned in the current scope before the global declaration

def while_assigned_before() -> None:
    x = 2
    while sys.platform == "win32":
        global x  # E: `x` was assigned in the current scope before the global declaration

def outer() -> None:
    z = 1
    def if_nonlocal() -> None:
        if False:
            nonlocal z  # E: This code is unreachable
        assert_type(z, Literal[1])
        z = 2
    def while_nonlocal() -> None:
        while False:
            nonlocal z  # E: This code is unreachable
        assert_type(z, Literal[1])
        z = 2
"#,
);

// A loop in code that is already unreachable gets no hint of its own, and a loop whose test the
// configuration makes true is checked as usual.
testcase!(
    test_while_ruled_out_in_unreachable_code,
    TestEnv::new_with_platform(PythonPlatform::linux()).enable_inactive_code_error(),
    r#"
import sys

def foo() -> None:
    return
    while sys.platform == "win32":  # E: This code is unreachable
        pass
    while False:
        pass

def bar() -> int:
    while sys.platform == "linux":
        x: int = ""  # E: `Literal['']` is not assignable to `int`
    return 1
"#,
);

// The body of a loop that the configuration rules out binds nothing on a back edge of a loop
// around it, as the suite of an `if` clause that it rules out does, so a name that only that body
// binds is unset in the outer loop and after it.
testcase!(
    test_while_ruled_out_in_loop_binds_nothing_on_back_edge,
    TestEnv::new_with_platform(PythonPlatform::linux()),
    r#"
import sys

def ruled_out_while(items: list[int]) -> None:
    for _ in items:
        while sys.platform == "win32":
            x = 1
        print(x)  # E: `x` is uninitialized
    print(x)  # E: `x` is uninitialized

def ruled_out_if(items: list[int]) -> None:
    for _ in items:
        if sys.platform == "win32":
            x = 1
        print(x)  # E: `x` is uninitialized
    print(x)  # E: `x` is uninitialized

def while_false(items: list[int]) -> None:
    for _ in items:
        while False:
            x = 1  # E: This code is unreachable
        print(x)  # E: `x` is uninitialized
    print(x)  # E: `x` is uninitialized
"#,
);
