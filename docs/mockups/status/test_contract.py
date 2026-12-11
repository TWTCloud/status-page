"""Validate the public response fixtures and their cross-document references."""

from copy import deepcopy
from datetime import date, timedelta
import json
from pathlib import Path
import unittest

from jsonschema import Draft202012Validator

DATA = Path(__file__).with_name("data")


def load(filename):
    return json.loads((DATA / filename).read_text(encoding="utf-8"))


SCHEMA = load("status.schema.json")
FIXTURE = load("example.json")
FORMAT_CHECKER = Draft202012Validator.FORMAT_CHECKER


def endpoint_validator(name):
    schema = {"$ref": f"#/$defs/{name}", "$defs": SCHEMA["$defs"]}
    return Draft202012Validator(schema, format_checker=FORMAT_CHECKER)


class PublicContractTests(unittest.TestCase):
    def test_example_matches_public_schema(self):
        self.assertIn("date-time", FORMAT_CHECKER.checkers, "Install jsonschema[format]")
        Draft202012Validator.check_schema(SCHEMA)
        Draft202012Validator(SCHEMA, format_checker=FORMAT_CHECKER).validate(FIXTURE)
        self.assertEqual(
            {status["indicator"] for status in FIXTURE["banner_variants"]},
            {"none", "minor", "major", "critical", "maintenance"},
        )

    def test_endpoint_examples_match_their_definitions(self):
        pairs = (
            ("summary", FIXTURE["summary"]),
            ("history", FIXTURE["history"]),
            ("incident_list", FIXTURE["incidents"]),
            ("embed_state", load("component.json")),
            ("embed_state", load("group.json")),
        )
        for definition, payload in pairs:
            with self.subTest(definition=definition):
                endpoint_validator(definition).validate(payload)

        summary = FIXTURE["summary"]
        archive = FIXTURE["incidents"]
        components = {component["id"]: component for component in summary["components"]}
        for filename, is_group in (("component.json", False), ("group.json", True)):
            embed = load(filename)
            component = components[embed["id"]]
            self.assertEqual(component["group"], is_group)
            for key in ("name", "status", "data_delayed"):
                self.assertEqual(embed[key], component[key])

        for bucket in (summary, archive):
            self.assertEqual(bucket["page"], summary["page"])
            for event in bucket["incidents"] + bucket["scheduled_maintenances"]:
                endpoint_validator("incident_detail").validate(
                    {"page": summary["page"], "incident": event},
                )
                for component in event["components"]:
                    self.assertIn(component["id"], components)
                    self.assertEqual(component["name"], components[component["id"]]["name"])
                updates = event["incident_updates"]
                self.assertEqual(event["status"], updates[0]["status"])
                self.assertEqual(
                    [update["display_at"] for update in updates],
                    sorted((update["display_at"] for update in updates), reverse=True),
                )

    def test_internal_fields_are_rejected(self):
        summary = FIXTURE["summary"]
        for field in ("target_url", "org_id", "monitor_id", "monitor_name", "msg", "tags"):
            with self.subTest(field=field):
                payload = deepcopy(summary)
                payload["components"][0][field] = "private-canary"
                self.assertFalse(endpoint_validator("summary").is_valid(payload))

        payload = deepcopy(summary)
        payload["incidents"][0]["incident_updates"][0]["author_id"] = "private-canary"
        self.assertFalse(endpoint_validator("summary").is_valid(payload))

    def test_history_has_90_consecutive_days_and_public_references(self):
        summary = FIXTURE["summary"]
        history = FIXTURE["history"]
        self.assertEqual(history["page"], summary["page"])
        by_id = {component["id"]: component for component in summary["components"]}
        self.assertEqual(len(by_id), len(summary["components"]))
        for component in by_id.values():
            if component["group_id"] is not None:
                self.assertFalse(component["group"])
                self.assertTrue(by_id[component["group_id"]]["group"])
        leaves = {key for key, component in by_id.items() if not component["group"]}
        self.assertCountEqual([row["id"] for row in history["components"]], leaves)
        last_day = date.fromisoformat(history["page"]["updated_at"][:10])
        dates = [(last_day - timedelta(days=offset)).isoformat() for offset in range(89, -1, -1)]
        archive = FIXTURE["incidents"]
        events = {
            event["id"]: event
            for bucket in (summary, archive)
            for key in ("incidents", "scheduled_maintenances")
            for event in bucket[key]
        }
        for row in history["components"]:
            self.assertEqual([day["date"] for day in row["days"]], dates)
            for day in row["days"]:
                for incident in day["incidents"]:
                    event = events[incident["id"]]
                    self.assertEqual(event["name"], incident["name"])
                    self.assertIn(row["id"], [component["id"] for component in event["components"]])


if __name__ == "__main__":
    unittest.main()
