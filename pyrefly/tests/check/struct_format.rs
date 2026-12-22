/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use crate::testcase;

testcase!(
    test_struct_unpack,
    r#"
import struct
from collections.abc import Iterator
from typing import assert_type

assert_type(struct.unpack(">bhl", b""), tuple[int, int, int])
assert_type(struct.unpack("2s?xfd", b""), tuple[bytes, bool, float, float])
assert_type(struct.unpack("0s 2c", b""), tuple[bytes, bytes, bytes])
assert_type(struct.unpack(b"i", b""), tuple[int])
assert_type(struct.unpack("", b""), tuple[()])
assert_type(struct.unpack_from("?F", b""), tuple[bool, complex])
assert_type(struct.unpack("@nNP", b""), tuple[int, int, int])
assert_type(struct.unpack("300s2p", b""), tuple[bytes, bytes])
assert_type(struct.unpack(">H2s", b""), tuple[int, bytes])
assert_type(struct.unpack_from(">H2s", buffer=b"", offset=0), tuple[int, bytes])
assert_type(struct.iter_unpack(">H2s", b""), Iterator[tuple[int, bytes]])
struct.unpack("i", 1)  # E: is not assignable to parameter `buffer`
struct.unpack_from("i", b"", offset="bad")  # E: is not assignable to parameter `offset`
struct.iter_unpack("i")  # E: Missing positional argument `buffer`
"#,
);

testcase!(
    test_struct_fallback,
    r#"
import struct
from typing import Any, assert_type

fmt: str = "i"
assert_type(struct.unpack(fmt, b""), tuple[Any, ...])
assert_type(struct.unpack("not a format", b""), tuple[Any, ...])
assert_type(struct.unpack("257i", b""), tuple[Any, ...])
assert_type(struct.unpack("9999999999999999999999i", b""), tuple[Any, ...])
assert_type(struct.unpack(">P", b""), tuple[Any, ...])
assert_type(struct.Struct("i").unpack(b""), tuple[Any, ...])
struct.pack(fmt, "unknown")
struct.pack("257i", "unknown")
struct.pack("2 i", "unknown")
struct.Struct("i").pack("unknown")
"#,
);

testcase!(
    test_struct_pack,
    r#"
import struct
from typing import assert_type

class Indexable:
    def __index__(self) -> int:
        return 0

class Floatable:
    def __float__(self) -> float:
        return 0.0

class Complexable:
    def __complex__(self) -> complex:
        return 0j

struct.pack(">bhl", 1, 2, 3)
struct.pack("2s?xfd", b"x", object(), 1, 2.0)
struct.pack("0s2c", bytearray(), b"x", b"y")
assert_type(struct.pack_into("i", bytearray(), 0, 1), None)
assert_type(struct.pack(b">H2s", 1, b"ab"), bytes)
struct.pack("if", Indexable(), Floatable())
struct.pack("dFFD", Indexable(), Complexable(), Floatable(), 1j)
struct.pack("0i3x")

struct.pack("ii", 1)  # E: Expected 1 more positional argument in function `_struct.pack`
struct.pack("i", 1, 2)  # E: Expected 2 positional arguments, got 3 in function `_struct.pack`
struct.pack_into("i", bytearray(), 0)  # E: Expected 1 more positional argument in function `_struct.pack_into`
struct.pack_into("i", bytearray(), "bad", 1)  # E: is not assignable to parameter `offset`
struct.pack_into("i", 1, 0, 1)  # E: is not assignable to parameter `buffer`
struct.pack("i", "not an int")  # E: Argument `Literal['not an int']` is not assignable to parameter with type `SupportsIndex` in function `_struct.pack`
struct.pack("s", "not bytes")  # E: Argument `Literal['not bytes']` is not assignable to parameter with type `bytearray | bytes` in function `_struct.pack`
struct.pack("c", bytearray(b"x"))  # E: Argument `bytearray` is not assignable to parameter with type `bytes` in function `_struct.pack`
"#,
);

testcase!(
    test_struct_pack_star_args,
    r#"
import struct
from typing import Literal, assert_type

def pack(fmt: Literal[">H2s"], fields: tuple[int, bytes], wrong: tuple[int, str]):
    struct.pack(fmt, *fields)
    struct.pack_into(fmt, bytearray(), 0, *fields)
    struct.pack(fmt, *wrong)  # E: Argument `str` is not assignable
    struct.pack_into(fmt, bytearray(), 0, *(1,))  # E: Expected 1 more positional argument
    struct.pack(fmt, *fields, 3)  # E: Expected 3 positional arguments, got 4
    struct.pack(*(fmt, 1, "bad"))  # E: is not assignable to parameter with type `bytearray | bytes`
    assert_type(struct.unpack(*(fmt, b"")), tuple[int, bytes])
"#,
);

testcase!(
    test_struct_computed_star_args,
    r#"
import struct
from typing import Literal, assert_type

def fields() -> tuple[int, str]:
    return (1, "bad")

struct.pack(">H2s", *fields())  # E: Argument `str` is not assignable

def decode(buf: bytes) -> None:
    assert_type(struct.unpack(*("i", *(buf,))), tuple[int])

def int_format() -> Literal["i"]:
    return "i"

assert_type(struct.unpack(*(int_format(), bytes(4))), tuple[int])
"#,
);

testcase!(
    test_struct_fallback_preserves_context,
    r#"
import struct
from collections.abc import Callable
from typing import TypeVar, cast

T = TypeVar("T")

def make_fmt(consume: Callable[[T], None]) -> T:
    return cast(T, "i")

def consume(value: str | bytes | int) -> None:
    pass

struct.pack(make_fmt(consume), 1)
"#,
);

testcase!(
    test_struct_unknown_length_star_args,
    r#"
import struct

def pack_pair(xs: list[int]) -> bytes:
    return struct.pack("ii", *xs, 2)

fields: list[int | bytes] = [1, b"ok"]
struct.pack(">H2s", *fields)
"#,
);

testcase!(
    test_struct_function_aliases,
    r#"
from struct import pack as encode, unpack as decode
from typing import assert_type

assert_type(decode("i?", b""), tuple[int, bool])
encode("i", "bad")  # E: Argument `Literal['bad']` is not assignable to parameter with type `SupportsIndex` in function `_struct.pack`
"#,
);
