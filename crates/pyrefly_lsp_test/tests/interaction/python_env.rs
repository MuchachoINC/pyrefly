/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Synthetic interpreters for server interaction tests.

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::iter;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

#[cfg(unix)]
use pyrefly_util::fs_anyhow::write;
#[cfg(unix)]
use serde_json::Value;
#[cfg(unix)]
use serde_json::json;

use crate::test::venv::TestVenv;

/// The `sys.platform` value a real interpreter on this host would report,
/// for the unix platforms `create_mock_interpreter` runs on.
#[cfg(unix)]
fn mock_python_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

/// Directory names pyrefly's workspace auto-discovery scans for a venv root
/// (mirrors `pyrefly_config::environment::venv`'s private candidate list;
/// that module is `pub(crate)` and unreachable from this test-only crate, so
/// the names are duplicated here rather than imported — a stale copy could
/// only make `TestVenv::new_synthetic_excluded_from_discovery` reject a name
/// it need not have, never let a truly-discoverable one slip through).
const AUTO_DISCOVERED_VENV_DIR_NAMES: &[&str] = &[".venv", "venv", "env"];

impl TestVenv {
    /// Create a synthetic venv at the given path (no real interpreter).
    ///
    /// Writes `pyvenv.cfg` and creates the `lib/python3.12/site-packages`
    /// directory tree. Use this when the venv must live at a specific path
    /// (e.g. inside a test-fixture directory); otherwise prefer
    /// `PythonTestWorkspace::create_venv`.
    #[cfg(unix)]
    pub(crate) fn synthetic(root: impl Into<PathBuf>) -> Self {
        Self::new_synthetic(root.into(), true)
    }

    /// Like `synthetic`, but never creates the `site-packages` directory, for
    /// tests exercising a client-reported site-packages path that is truly
    /// missing on disk (distinct from an existing-but-empty directory).
    pub(crate) fn synthetic_without_site_packages(root: impl Into<PathBuf>) -> Self {
        Self::new_synthetic(root.into(), false)
    }

    /// Create a synthetic venv at `root`, for a venv that must be reachable
    /// only through explicit configuration (`pythonPath` or
    /// `python-interpreter-path`), never through workspace auto-discovery.
    ///
    /// Panics if `root`'s directory name is one auto-discovery scans for, so
    /// that invariant is checked by the harness itself instead of relying on
    /// each call site to pick a safe-looking name and explain why in a
    /// comment.
    pub(crate) fn new_synthetic_excluded_from_discovery(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let name = root.file_name().and_then(|name| name.to_str());
        assert!(
            !name.is_some_and(|name| AUTO_DISCOVERED_VENV_DIR_NAMES.contains(&name)),
            "TestVenv: {root:?} would be auto-discovered by pyrefly (directory name is one of \
             {AUTO_DISCOVERED_VENV_DIR_NAMES:?}); this venv must be reachable only through \
             explicit configuration, so it needs a different directory name"
        );
        Self::new_synthetic(root, true)
    }

    /// Copy a Python module file into site-packages, keeping its filename.
    /// Returns `self` so call sites that immediately follow up with e.g.
    /// `create_mock_interpreter` can chain into one expression.
    #[cfg(unix)]
    pub(crate) fn add_site_package_module(&self, source: &Path) -> &Self {
        let filename = source
            .file_name()
            .expect("module source must have a filename");
        fs::copy(source, self.site_packages().join(filename)).unwrap();
        self
    }

    /// Shorthand for `Self::synthetic(root).create_mock_interpreter()`, for
    /// call sites that only need the interpreter path and have no other use
    /// for the venv.
    #[cfg(unix)]
    pub(crate) fn mock_interpreter(root: impl Into<PathBuf>) -> PathBuf {
        Self::synthetic(root).create_mock_interpreter()
    }

    /// Like `mock_interpreter`, for an interpreter that must be reachable
    /// only through explicit configuration (`pythonPath` or
    /// `python-interpreter-path`), never through workspace auto-discovery.
    /// See `new_synthetic_excluded_from_discovery` for the enforced invariant.
    #[cfg(unix)]
    pub(crate) fn mock_interpreter_excluded_from_discovery(root: impl Into<PathBuf>) -> PathBuf {
        Self::new_synthetic_excluded_from_discovery(root).create_mock_interpreter()
    }

    /// Create a mock Python interpreter at `bin/python` that responds to
    /// pyrefly's environment query with this venv's site-packages path.
    #[cfg(unix)]
    pub(crate) fn create_mock_interpreter(&self) -> PathBuf {
        let response = self.mock_response(&[]);
        self.write_mock_interpreter(&format!(
            r#"    cat << 'EOF'
{response}
EOF"#
        ))
    }

    /// Like `create_mock_interpreter`, but once `marker` exists the query also
    /// reports `extra_site_packages`, so a test can change the environment
    /// that an already-running server sees.
    #[cfg(unix)]
    pub(crate) fn create_mock_interpreter_switching_on(
        &self,
        marker: &Path,
        extra_site_packages: &[PathBuf],
    ) -> PathBuf {
        let before = self.mock_response(&[]);
        let after = self.mock_response(extra_site_packages);
        let marker = marker.display();
        self.write_mock_interpreter(&format!(
            r#"    if [[ -e "{marker}" ]]; then
        cat << 'EOF'
{after}
EOF
    else
        cat << 'EOF'
{before}
EOF
    fi"#
        ))
    }

    #[cfg(unix)]
    fn mock_response(&self, extra_site_packages: &[PathBuf]) -> Value {
        // Serialize through `serde_json` (rather than interpolating
        // `to_str().unwrap()` into a hand-built JSON literal) so a
        // site-packages path containing `"` or `\` still produces valid JSON,
        // and a non-UTF8 path fails with a clear message instead of panicking
        // inside `to_str()`.
        let site_package_path = serde_json::to_value(
            iter::once(&self.site_packages())
                .chain(extra_site_packages)
                .collect::<Vec<_>>(),
        )
        .expect("mock site-packages paths must be valid UTF-8");
        json!({
            "python_platform": mock_python_platform(),
            "python_version": "3.12.0",
            "site_package_path": site_package_path,
            "stdlib_paths": [],
            "distribution_urls": [],
        })
    }

    /// Write an executable `bin/python` that runs `query_response` for
    /// pyrefly's environment query and fails for anything else. The query is
    /// recognized by `distribution_urls`, a key of the JSON it prints, so the
    /// mock keeps working when the query script's implementation changes.
    #[cfg(unix)]
    fn write_mock_interpreter(&self, query_response: &str) -> PathBuf {
        let script = format!(
            r#"#!/usr/bin/env bash
if [[ "$1" == "-c" && "$2" == *"distribution_urls"* ]]; then
{query_response}
else
    echo "Mock python interpreter - args: $@" >&2
    exit 1
fi
"#
        );

        let bin_dir = self.root.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let interpreter_path = bin_dir.join("python");
        write(&interpreter_path, script).unwrap();
        let mut perms = fs::metadata(&interpreter_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&interpreter_path, perms).unwrap();

        interpreter_path
    }
}

#[cfg(test)]
mod tests {
    //! Mock-interpreter self-tests run scripts through Bash to avoid Linux
    //! ETXTBSY ("Text file busy") on freshly written executables. They check
    //! the mock's responses, not its shebang or executable permissions.

    #[cfg(unix)]
    use std::process::Command;

    use super::*;
    use crate::test::venv::PythonTestWorkspace;

    #[test]
    fn test_new_synthetic_excluded_from_discovery_rejects_auto_discovered_names() {
        let ws = PythonTestWorkspace::new();
        for reserved in AUTO_DISCOVERED_VENV_DIR_NAMES {
            let root = ws.path().join(reserved);
            let result =
                std::panic::catch_unwind(|| TestVenv::new_synthetic_excluded_from_discovery(root));
            assert!(
                result.is_err(),
                "expected a panic for reserved directory name {reserved:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_mock_interpreter_responds_to_env_query() {
        let ws = PythonTestWorkspace::new();
        let venv = ws.create_venv(".venv");
        let interpreter_path = venv.create_mock_interpreter();

        assert!(interpreter_path.exists());
        let output = Command::new("bash")
            .arg(&interpreter_path)
            .args(["-c", "print(distribution_urls)"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["python_platform"], mock_python_platform());
        assert_eq!(response["python_version"], "3.12.0");
        let sp = response["site_package_path"][0].as_str().unwrap();
        assert_eq!(sp, venv.site_packages().to_str().unwrap());
    }

    #[test]
    fn test_synthetic_without_site_packages_does_not_create_directory() {
        let ws = PythonTestWorkspace::new();
        let venv = TestVenv::synthetic_without_site_packages(ws.path().join(".venv"));
        assert!(!venv.site_packages().exists());
    }

    // The mock response is JSON-serialized (via `serde_json`) rather than
    // interpolated as a raw string, so the site-packages path round-trips
    // correctly through JSON even when it contains characters like `"` or
    // `\` that would otherwise need escaping.
    #[cfg(unix)]
    #[test]
    fn test_mock_interpreter_escapes_special_characters_in_path() {
        let ws = PythonTestWorkspace::new();
        for dir_name in [r#"weird "quoted" dir"#, r"weird \backslash\ dir"] {
            let venv = TestVenv::synthetic(ws.path().join(dir_name));
            let interpreter_path = venv.create_mock_interpreter();

            let output = Command::new("bash")
                .arg(&interpreter_path)
                .args(["-c", "print(distribution_urls)"])
                .output()
                .unwrap();
            assert!(output.status.success());
            let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let sp = response["site_package_path"][0].as_str().unwrap();
            assert_eq!(sp, venv.site_packages().to_str().unwrap());
        }
    }
}
