#!/usr/bin/env python3
import unittest

from ci_scope import scope

PROBES = ["snmp", "mysql", "redis", "mqtt", "kafka_producer"]


def run(*paths):
    return scope(None if paths == (None,) else list(paths), PROBES, {"snmp", "mysql", "redis", "kafka_producer"})


class Scope(unittest.TestCase):
    def test_documentation_runs_nothing(self):
        result = run("README.md", "docs/plans/next.md", "web/public-status/README.md")
        self.assertFalse(any(result.values()), result)

    def test_documentation_read_by_tests_is_code(self):
        self.assertTrue(run("docs/mockups/status/data/example.json")["rust"])

    def test_the_console_needs_no_rust_job(self):
        result = run("console/src/shell.tsx", "docs/plans/next.md")
        self.assertTrue(result["code"] and result["console"])
        self.assertFalse(result["rust"] or result["features"] or result["sizes"] or result["fixtures"])

    def test_the_console_embeds_the_fonts_of_the_page(self):
        self.assertTrue(run("web/fonts/hanken-grotesk-latin.woff2")["console"])

    def test_the_page_is_tested_with_the_files_served_beside_it(self):
        for path in ("web/public-status/src/app.tsx", "templates/public/unsubscribe.html", "src/page_files.rs"):
            self.assertTrue(run(path)["web"], path)

    def test_other_code_checks_all_features_together(self):
        result = run("src/admin/mod.rs")
        self.assertEqual((result["features"], result["sizes"], result["fixtures"]), (["all"], [], []))
        self.assertFalse(result["console"] or result["web"])

    def test_a_probe_runs_alone(self):
        for path in (
            "src/probe/kafka_producer.rs",
            "src/probe/kafka_producer/webpki-roots.pem",
            "tests/phase5_kafka_producer.rs",
            "tests/fixtures/phase5/kafka_producer/ci.sh",
        ):
            result = run(path, "src/domain/monitor.rs")
            self.assertEqual(result["features"], ["all", "probe-kafka-producer"], path)
            self.assertEqual(result["sizes"], ["minimal probe-kafka-producer candidate"], path)
            self.assertEqual(result["fixtures"], ["kafka_producer"], path)

    def test_a_probe_without_fixture(self):
        self.assertEqual(run("src/probe/mqtt.rs")["fixtures"], [])

    def test_shared_files_select_every_probe(self):
        everything = run(None)
        self.assertEqual(everything["features"], ["all", "probe-snmp probe-mysql probe-redis probe-mqtt", "probe-kafka-producer"])
        self.assertEqual(everything["fixtures"], ["snmp mysql redis kafka_producer"])
        for path in ("src/probe/mod.rs", "src/probe/tls.rs", "tests/phase5_common.rs"):
            result = run(path)
            for name in ("features", "sizes", "fixtures"):
                self.assertEqual(result[name], everything[name], path)
        for path in ("Cargo.lock", "Cargo.toml", ".github/workflows/ci.yml"):
            self.assertEqual(run(path), everything, path)


if __name__ == "__main__":
    unittest.main()
