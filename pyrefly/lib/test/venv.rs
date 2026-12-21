/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Disk layout shared by editable-install and interpreter tests.

use std::fs;
use std::path::Path;
use std::path::PathBuf;

use pyrefly_util::fs_anyhow::write;
use tempfile::TempDir;

/// A workspace on disk containing Python packages and virtual environments.
///
/// Owns the `TempDir` whose lifetime governs all paths handed out.
pub(crate) struct PythonTestWorkspace {
    dir: TempDir,
}

impl PythonTestWorkspace {
    pub(crate) fn new() -> Self {
        Self {
            dir: TempDir::with_prefix("pyrefly_test_ws_").unwrap(),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Create a synthetic (non-interpreter) virtual environment in the workspace.
    pub(crate) fn create_venv(&self, relative_path: &str) -> TestVenv {
        TestVenv::new_synthetic(self.dir.path().join(relative_path), true)
    }
}

/// A virtual environment on disk with a `site-packages` directory.
pub(crate) struct TestVenv {
    pub(crate) root: PathBuf,
}

impl TestVenv {
    pub(crate) fn new_synthetic(root: PathBuf, create_site_packages: bool) -> Self {
        fs::create_dir_all(&root).unwrap();
        write(&root.join("pyvenv.cfg"), "").unwrap();
        let venv = Self { root };
        if create_site_packages {
            fs::create_dir_all(venv.site_packages()).unwrap();
        }
        venv
    }

    pub(crate) fn site_packages(&self) -> PathBuf {
        self.root.join("lib/python3.12/site-packages")
    }
}
