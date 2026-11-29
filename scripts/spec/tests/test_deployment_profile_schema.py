"""The public deployment schema and the operator's CLI accept the same profile examples."""

import json
import runpy
import unittest
from pathlib import Path

from jsonschema import Draft202012Validator

ROOT = Path(__file__).resolve().parents[3]
PROFILE = ROOT / "fixtures/qualification/deployment"
SCHEMA = json.loads((ROOT / "specs/deployment-profile.schema.json").read_text())
CLI = runpy.run_path(str(ROOT / "scripts/quality/deployment-profile.py"))


class DeploymentProfileSchemaTest(unittest.TestCase):
    def assert_profile(self, profile, valid):
        self.assertEqual(valid, Draft202012Validator(SCHEMA).is_valid(profile))
        structural = CLI["validate_schema"](profile, SCHEMA)
        self.assertEqual(valid, not (structural or CLI["validate_semantics"](profile)))

    def test_published_examples(self):
        Draft202012Validator.check_schema(SCHEMA)
        for path in PROFILE.glob("*.json"):
            with self.subTest(path=path.name):
                self.assert_profile(json.loads(path.read_text()), True)

    def test_generated_at_uses_ascii_digits(self):
        profile = json.loads((PROFILE / "contracts-only.json").read_text())
        profile["generatedAt"] = "٢٠٢٦-11-22T19:00:00Z"
        self.assert_profile(profile, False)

    def test_contract_only_rejection_reports_the_invalid_switch(self):
        profile = json.loads((PROFILE / "contracts-only.json").read_text())
        profile["environment"] = "production"
        profile["modules"]["executionEnabled"] = True
        self.assert_profile(profile, False)
        errors = list(Draft202012Validator(SCHEMA).iter_errors(profile))
        self.assertEqual([list(error.path) for error in errors], [["modules", "executionEnabled"]])

    def test_live_requirements_in_both_activation_paths(self):
        for mode in ("live", "simulated"):
            for section, field, invalid in [
                ("qualification", "unresolvedGaps", ["pending-lookup"]),
                ("qualification", "status", "simulated_only"),
                ("driver", "historicalRefundSupported", False),
                ("driver", "capabilities", ["recurring_consent"]),
                ("authority", "egressQuiesceRunbookRef", ""),
                ("retention", "legalHoldSupported", False),
                ("evidenceRefs", "securityGateRef", None),
            ]:
                with self.subTest(mode=mode, section=section, field=field):
                    profile = json.loads((PROFILE / "remote-live.json").read_text())
                    profile["activationMode"] = mode
                    profile[section][field] = invalid
                    self.assert_profile(profile, False)

    def test_contract_only_and_sandbox_profiles(self):
        contract = json.loads((PROFILE / "contracts-only.json").read_text())
        remote = json.loads((PROFILE / "remote-live.json").read_text())
        self.assert_profile({**contract, "driver": remote["driver"]}, False)
        self.assert_profile({**contract, "profileType": "embedded"}, False)
        sandbox = {**remote, "environment": "sandbox", "activationMode": "simulated"}
        sandbox["qualification"]["liveEvidenceRefs"] = []
        self.assert_profile(sandbox, True)
        sandbox["mandateAndFiscal"]["mandatePolicyRef"] = None
        self.assert_profile(sandbox, False)
