# Copyright (c) Meta Platforms, Inc. and affiliates.
#
# This source code is licensed under the MIT license found in the
# LICENSE file in the root directory of this source tree.


def foo() -> int:
    return 1


# The expressions in a lambda default have types.
g = lambda p=foo(): p  # noqa: E731
