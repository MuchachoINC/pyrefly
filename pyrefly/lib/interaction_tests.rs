/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! In-process tests of the language and type servers.

use pyrefly::library::library::library::library as server;

mod test {
    use pyrefly_lsp_test::util;

    mod lsp {
        mod lsp_interaction;
    }
    #[path = "interaction_python_env.rs"]
    mod python_env;
    mod tsp {
        mod tsp_interaction;
    }
    mod venv;
}
