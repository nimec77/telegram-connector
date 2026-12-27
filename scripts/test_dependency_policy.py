"""Observable acceptance/rejection tests for the external dependency policy."""
import copy
import datetime
import json
from pathlib import Path
import unittest

from check_dependency_policy import PROJECT_ROOT, PolicyError, validate_metadata

REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
SHA = "1e31e73cd9797790905bbea82cd75adcbe6f1242"
TODAY = datetime.date(2026, 10, 31)


def metadata():
    return {
        "version": 1,
        "workspace_root": str(PROJECT_ROOT),
        "workspace_members": ["root"],
        "packages": [
            {"id": "root", "name": "telegram-connector",
             "manifest_path": str(PROJECT_ROOT / "crates/telegram-connector/Cargo.toml"),
             "version": "0.27.0", "source": None, "license": None},
            {"id": "dep", "name": "example-dependency", "version": "1.0.0", "source": REGISTRY, "license": "MIT"},
        ],
        "resolve": {"root": None, "nodes": [
            {"id": "root", "dependencies": ["dep"], "deps": [{"name": "example_dependency", "pkg": "dep", "dep_kinds": [{"kind": None, "target": None}]}]},
            {"id": "dep", "dependencies": [], "deps": []},
        ]},
    }


class DependencyPolicyTests(unittest.TestCase):
    def setUp(self):
        self.policy = json.loads((Path(__file__).resolve().parents[1] / "dependency-policy.json").read_text())
        self.metadata = metadata()

    def check(self):
        return validate_metadata(self.metadata, self.policy, TODAY)

    def assert_code(self, code):
        self.assertIn(code, [issue["code"] for issue in self.check()])

    def test_virtual_workspace_accepts_exact_unlicensed_connector_and_reviewed_external(self):
        self.assertEqual(self.check(), [])

    def test_former_connector_manifest_at_workspace_root_is_rejected(self):
        self.metadata["packages"][0]["manifest_path"] = str(PROJECT_ROOT / "Cargo.toml")
        with self.assertRaises(PolicyError):
            self.check()

    def add_core(self, manifest="crates/telegram-core/Cargo.toml", *, member=True):
        self.metadata["packages"].append({
            "id": "core", "name": "telegram-core", "version": "0.26.1",
            "source": None, "license": None, "manifest_path": str(PROJECT_ROOT / manifest),
        })
        root = self.metadata["resolve"]["nodes"][0]
        root["dependencies"].append("core")
        root["deps"].append({"name": "telegram_core", "pkg": "core", "dep_kinds": [{"kind": None, "target": None}]})
        self.metadata["resolve"]["nodes"].append({"id": "core", "dependencies": [], "deps": []})
        if member:
            self.metadata["workspace_members"].append("core")

    def test_exact_reviewed_workspace_member_is_accepted(self):
        self.add_core()
        self.assertEqual(self.check(), [])

    def test_same_named_workspace_member_at_wrong_path_is_checked(self):
        self.add_core("elsewhere/telegram-core/Cargo.toml")
        self.assert_code("source_not_allowed")

    def test_reviewed_path_without_workspace_membership_is_checked(self):
        self.add_core(member=False)
        self.assert_code("source_not_allowed")

    def test_reviewed_workspace_membership_does_not_exempt_dependencies(self):
        self.add_core()
        root, external, core = self.metadata["resolve"]["nodes"]
        root["dependencies"].remove(external["id"])
        core["dependencies"].append(external["id"])
        core["deps"].append(root["deps"].pop(0))
        self.metadata["packages"][1]["license"] = None
        self.assertEqual(self.check(), [{"code": "dependency_unlicensed", "package": "example-dependency@1.0.0"}])

    def test_workspace_root_cannot_retarget_the_reviewed_manifests(self):
        self.metadata["workspace_root"] = str(PROJECT_ROOT.parent)
        with self.assertRaises(PolicyError):
            self.check()

    def test_root_exemption_cannot_be_retargeted_by_policy(self):
        self.policy["root_package"] = "other-project"
        self.metadata["packages"][0]["name"] = "other-project"
        with self.assertRaises(PolicyError): self.check()

    def test_invalid_license_choice_cannot_be_approved(self):
        self.policy["reviewed_license_choices"]["MIT"] = [True]
        with self.assertRaises(PolicyError): self.check()

    def test_external_missing_license_is_rejected(self):
        self.metadata["packages"][1]["license"] = None
        self.assert_code("dependency_unlicensed")

    def test_unlicensed_path_dependency_is_not_exempt(self):
        self.metadata["packages"][1].update(source=None, license=None)
        self.assert_code("dependency_unlicensed")
        self.assert_code("source_not_allowed")

    def test_root_name_cannot_be_changed_to_gain_exemption(self):
        self.metadata["packages"][0]["name"] = "other-project"
        with self.assertRaises(PolicyError): self.check()

    def test_root_source_must_be_local(self):
        self.metadata["packages"][0]["source"] = REGISTRY
        with self.assertRaises(PolicyError): self.check()

    def test_missing_resolve_graph_is_rejected(self):
        self.metadata["resolve"] = None
        with self.assertRaises(PolicyError): self.check()

    def test_incomplete_graph_is_rejected(self):
        self.metadata["resolve"]["nodes"].pop()
        with self.assertRaises(PolicyError): self.check()

    def test_removing_package_and_node_cannot_leave_a_dangling_dependency(self):
        self.metadata["packages"].pop()
        self.metadata["resolve"]["nodes"].pop()
        with self.assertRaises(PolicyError): self.check()

    def test_dependency_and_named_edge_references_must_agree(self):
        self.metadata["resolve"]["nodes"][0]["deps"] = []
        with self.assertRaises(PolicyError): self.check()

    def test_node_edge_fields_cannot_be_omitted(self):
        del self.metadata["resolve"]["nodes"][0]["dependencies"]
        with self.assertRaises(PolicyError): self.check()

    def test_duplicate_package_ids_are_rejected(self):
        self.metadata["packages"].append(copy.deepcopy(self.metadata["packages"][0]))
        with self.assertRaises(PolicyError): self.check()

    def use_sender_patch(self):
        sender = self.metadata["packages"][1]
        sender.update(name="grammers-mtsender", version="0.12.0", source=None,
                      license="MIT OR Apache-2.0",
                      manifest_path=str(PROJECT_ROOT / "vendor/grammers-mtsender/Cargo.toml"))
        return sender

    def test_reviewed_sender_is_external_and_requires_its_license(self):
        sender = self.use_sender_patch()
        self.assertEqual(self.check(), [])
        sender["license"] = None
        self.assert_code("dependency_unlicensed")

    def test_sender_patch_rejects_wrong_path_or_version(self):
        for change in ({"manifest_path": str(PROJECT_ROOT / "other/Cargo.toml")},
                       {"version": "0.12.1"}, {"name": "other"}):
            with self.subTest(change=change):
                self.use_sender_patch().update(change)
                self.assert_code("source_not_allowed")

    def test_sender_patch_cannot_mix_grammers_revisions(self):
        self.use_sender_patch()
        self.metadata["packages"].append({
            "id": "sdk", "name": "grammers-client", "version": "0.12.0", "license": "MIT",
            "source": "git+https://codeberg.org/Lonami/grammers?rev=" + SHA + "#" + SHA,
        })
        self.metadata["resolve"]["nodes"].append({"id":"sdk","dependencies":[],"deps":[]})
        self.assert_code("git_revision_mismatch")

    def test_sender_patch_requires_an_explicit_reviewed_digest(self):
        self.use_sender_patch()
        self.policy["grammers_mtsender_sha256"] = "0" * 64
        self.assert_code("source_not_allowed")

    def use_snapshot(self):
        revision = "e61cf8585e1e9969ab81eda9fb4725a1500e2d86"
        package = self.metadata["packages"][1]
        package.update(
            name="grammers-client", version="0.12.0",
            source=f"git+https://codeberg.org/Lonami/grammers?rev={revision}#{revision}",
            manifest_path=str(PROJECT_ROOT / "vendor/grammers/grammers-client-0.12.0/Cargo.toml"),
        )
        return package

    def test_snapshot_requires_reviewed_distribution(self):
        self.use_snapshot()
        self.assertEqual(self.check(), [])
        self.policy["grammers_snapshot_sha256"] = "0" * 64
        self.assert_code("source_not_allowed")

    def test_snapshot_cannot_silently_fall_back_to_a_git_cache(self):
        self.use_snapshot()["manifest_path"] = str(PROJECT_ROOT / "other/grammers-client/Cargo.toml")
        self.assert_code("source_not_allowed")

    def test_unknown_registry_is_rejected(self):
        self.metadata["packages"][1]["source"] = "registry+https://unreviewed.invalid/index"
        self.assert_code("source_not_allowed")

    def test_official_grammers_immutable_revision_is_accepted(self):
        self.metadata["packages"][1]["source"] = "git+https://codeberg.org/Lonami/grammers?rev=" + SHA + "#" + SHA
        self.assertEqual(self.check(), [])

    def test_git_branch_tracking_is_rejected(self):
        self.metadata["packages"][1]["source"] = "git+https://codeberg.org/Lonami/grammers?branch=master#" + SHA
        self.assert_code("source_not_allowed")

    def test_git_revision_must_match_resolved_commit(self):
        self.metadata["packages"][1]["source"] = "git+https://codeberg.org/Lonami/grammers?rev=" + SHA + "#" + "0" * 40
        self.assert_code("source_not_allowed")

    def test_same_git_repository_must_use_one_revision(self):
        self.metadata["packages"][1]["source"] = "git+https://codeberg.org/Lonami/grammers?rev=" + SHA + "#" + SHA
        other = copy.deepcopy(self.metadata["packages"][1])
        other.update(id="other", name="other-grammers-package", source="git+https://codeberg.org/Lonami/grammers?rev=" + "0" * 40 + "#" + "0" * 40)
        self.metadata["packages"].append(other)
        self.metadata["resolve"]["nodes"].append({"id": "other", "dependencies": [], "deps": []})
        self.assert_code("git_revision_mismatch")

    def test_stale_github_mirror_is_rejected(self):
        self.metadata["packages"][1]["source"] = "git+https://github.com/Lonami/grammers?rev=" + SHA + "#" + SHA
        self.assert_code("source_not_allowed")

    def test_lookalike_git_repository_is_rejected(self):
        self.metadata["packages"][1]["source"] = "git+https://codeberg.org/Lonami/grammers-other?rev=" + SHA + "#" + SHA
        self.assert_code("source_not_allowed")

    def test_unknown_license_or_combined_obligation_is_rejected(self):
        for expression in ["Proprietary", "MIT AND Proprietary", "MIT OR Proprietary"]:
            self.metadata["packages"][1]["license"] = expression
            self.assert_code("license_unreviewed")

    def test_unicode_combined_obligation_is_reviewed_as_a_whole(self):
        self.metadata["packages"][1]["license"] = "(MIT OR Apache-2.0) AND Unicode-3.0"
        self.assertEqual(self.check(), [])

    def test_only_whitespace_is_normalized(self):
        self.metadata["packages"][1]["license"] = "MIT  OR  Apache-2.0"
        self.assertEqual(self.check(), [])

    def test_mpl_exception_is_exact_and_version_scoped(self):
        package = self.metadata["packages"][1]
        package.update(name="option-ext", version="0.2.0", license="MPL-2.0")
        self.assertEqual(self.check(), [])
        package["version"] = "0.2.1"
        self.assert_code("license_unreviewed")
        package.update(name="other-crate", version="0.2.0")
        self.assert_code("license_unreviewed")

    def test_expired_license_exception_is_rejected(self):
        self.metadata["packages"][1].update(name="option-ext", version="0.2.0", license="MPL-2.0")
        self.policy["license_exceptions"][0]["expires"] = "2026-10-30"
        self.assert_code("license_exception_expired")


if __name__ == "__main__": unittest.main()
