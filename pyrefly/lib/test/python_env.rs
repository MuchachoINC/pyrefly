/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! Editable package fixtures for import resolution tests.

use std::fs;
use std::path::Path;
use std::path::PathBuf;

use lsp_types::Uri;
use pyrefly_util::fs_anyhow::write;
use serde_json::json;

use crate::test::venv::TestVenv;

/// A Python package that can be installed into a `TestVenv`.
pub(crate) struct TestPackage {
    name: String,
    version: String,
    import_root: PathBuf,
    project_root: PathBuf,
}

impl TestPackage {
    /// Create a package with a src-layout: `{project_root}/src/{package_name}/`.
    fn src_layout(project_root: impl Into<PathBuf>, name: &str, version: &str) -> Self {
        let project_root = project_root.into();
        let normalized = name.replace('-', "_");
        let import_root = project_root.join("src");
        fs::create_dir_all(import_root.join(&normalized)).unwrap();
        write(&import_root.join(&normalized).join("__init__.py"), "").unwrap();
        Self {
            name: name.to_owned(),
            version: version.to_owned(),
            import_root,
            project_root,
        }
    }

    /// Create a package with a flat layout: `{project_root}/{package_name}/`.
    pub(crate) fn flat_layout(project_root: impl Into<PathBuf>, name: &str, version: &str) -> Self {
        let project_root = project_root.into();
        let normalized = name.replace('-', "_");
        let import_root = project_root.clone();
        fs::create_dir_all(import_root.join(&normalized)).unwrap();
        write(&import_root.join(&normalized).join("__init__.py"), "").unwrap();
        Self {
            name: name.to_owned(),
            version: version.to_owned(),
            import_root,
            project_root,
        }
    }

    /// The normalized distribution name used for `.dist-info` directories.
    fn dist_name(&self) -> String {
        self.name.replace('-', "_")
    }

    pub(crate) fn import_root(&self) -> &Path {
        &self.import_root
    }

    pub(crate) fn project_root(&self) -> &Path {
        &self.project_root
    }
}

impl TestVenv {
    /// Install a package as editable with UV-equivalent metadata:
    /// - A `.pth` file in site-packages pointing to the package's import root
    /// - A `.dist-info/METADATA` file with package name and version
    /// - A `.dist-info/direct_url.json` with PEP 610 editable marker
    pub(crate) fn install_editable(&self, package: &TestPackage) {
        let dist_name = package.dist_name();

        // .pth file: UV writes `_editable_impl_{name}.pth`
        write(
            &self
                .site_packages()
                .join(format!("_editable_impl_{dist_name}.pth")),
            format!("{}\n", package.import_root.display()),
        )
        .unwrap();

        // .dist-info directory
        let dist_info = self
            .site_packages()
            .join(format!("{dist_name}-{}.dist-info", package.version));
        fs::create_dir_all(&dist_info).unwrap();

        // METADATA
        write(
            &dist_info.join("METADATA"),
            format!(
                "Metadata-Version: 2.1\nName: {}\nVersion: {}\n",
                package.name, package.version
            ),
        )
        .unwrap();

        // PEP 610 direct_url.json
        let project_url = Uri::from_file_path(&package.project_root).unwrap();
        write(
            &dist_info.join("direct_url.json"),
            json!({"url": project_url.as_str(), "dir_info": {"editable": true}}).to_string(),
        )
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test::venv::PythonTestWorkspace;

    #[test]
    fn test_editable_install_creates_metadata() {
        let ws = PythonTestWorkspace::new();
        let pkg = TestPackage::src_layout(ws.path().join("my_pkg"), "my-pkg", "1.0.0");
        let venv = ws.create_venv(".venv");
        venv.install_editable(&pkg);

        assert!(
            venv.site_packages()
                .join("_editable_impl_my_pkg.pth")
                .exists()
        );
        assert!(
            venv.site_packages()
                .join("my_pkg-1.0.0.dist-info/METADATA")
                .exists()
        );
        assert!(
            venv.site_packages()
                .join("my_pkg-1.0.0.dist-info/direct_url.json")
                .exists()
        );

        let pth =
            fs::read_to_string(venv.site_packages().join("_editable_impl_my_pkg.pth")).unwrap();
        assert!(pth.contains(&pkg.import_root().to_string_lossy().to_string()));

        let direct_url: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(
                venv.site_packages()
                    .join("my_pkg-1.0.0.dist-info/direct_url.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(direct_url["dir_info"]["editable"], json!(true));
    }
}
