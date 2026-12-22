# Copyright (c) Meta Platforms, Inc. and affiliates.
#
# This source code is licensed under the MIT license found in the
# LICENSE file in the root directory of this source tree.

# A read of `foo` in a lambda default is an occurrence of `foo`.
foo = 1
bar = lambda p=foo: p  # noqa: E731
