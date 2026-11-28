"""Regression checks for crates that omit their repository license notice."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("package_release", Path(__file__).with_name("package-release.py"))
packaging = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packaging)


class DependencyNotices(unittest.TestCase):
    def metadata(self, directory, version):
        packages = [{"id": "root", "name": "codeenv", "version": "0.3.0", "source": None}]
        dependencies = []
        for name in ("objc2-core-foundation", "objc2-core-services"):
            dependencies.append(name)
            packages.append({"id": name, "name": name, "version": version,
                             "source": "registry", "license": "Zlib OR Apache-2.0 OR MIT",
                             "manifest_path": str(Path(directory) / "Cargo.toml"),
                             "repository": "https://github.com/madsmtm/objc2"})
        return json.dumps({"packages": packages, "resolve": {"root": "root", "nodes": [
            {"id": "root", "dependencies": dependencies},
            *({"id": name, "dependencies": []} for name in dependencies)]}})

    def test_known_omissions_include_upstream_notice_and_source(self):
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(packaging.subprocess, "check_output", return_value=self.metadata(directory, "0.3.2")):
                text = packaging.dependency_notices("aarch64-apple-darwin")
        self.assertIn("objc2-core-foundation 0.3.2", text)
        self.assertIn("objc2-core-services 0.3.2", text)
        self.assertEqual(text.count(packaging.OBJC2_LICENSE_SOURCE), 2)
        self.assertEqual(text.count("# License"), 2)

    def test_unknown_versions_still_fail_when_the_license_is_missing(self):
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(packaging.subprocess, "check_output", return_value=self.metadata(directory, "0.3.3")):
                with self.assertRaisesRegex(RuntimeError, "No license text found"):
                    packaging.dependency_notices("aarch64-apple-darwin")


if __name__ == "__main__":
    unittest.main()
