#!/usr/bin/env python3
"""Check explicit Bash requirements against the publishing workflows' block mappings."""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def environment(text, indent):
    block = re.search(rf"^{indent}env:\n(.*?)(?=^{indent}\S|\Z)", text, re.M | re.S)
    return dict(re.findall(rf"^{indent}  ([A-Z_]\w*):[ \t]*(.*)$", block[1], re.M)) if block else {}


class PublishEnvironment(unittest.TestCase):
    def test_apt_suites_use_their_own_signing_secrets(self):
        workflow = (ROOT / ".github/workflows/apt-publish.yml").read_text()
        steps = re.split(r"^      - ", workflow, flags=re.M)
        for channel, verb, secret_prefix in (("test", "add", "APT_TEST"), ("stable", "promote", "APT")):
            with self.subTest(channel=channel):
                command = rf"^ +bash packaging/apt-repo\.sh {verb}\b"
                calls = [step for step in steps if re.search(command, step, re.M)]
                self.assertEqual(len(calls), 1)
                step = calls[0]
                self.assertRegex(step, rf"(?m)^        if: inputs\.channel == '{channel}'$")
                expected = {
                    f"APT_SIGNING_{kind}": "${{ secrets." + f"{secret_prefix}_SIGNING_{kind}" + " }}"
                    for kind in ("KEY", "PASSPHRASE")
                }
                self.assertEqual(environment(step, "        "), expected)

    def test_required_variables(self):
        channels = (ROOT / ".github/scripts/image-channels.sh").read_text()
        for workflow, job_id, script, arguments in (
            ("image", "manifest", ".github/scripts/manifest.sh", ""),
            ("promote-stable", "promote", ".github/scripts/promote-image.sh", ""),
            ("apt-publish", "publish", "packaging/apt-repo.sh", r" (?:add|promote)\b"),
        ):
            with self.subTest(workflow=workflow, job=job_id):
                workflow_header, jobs = (ROOT / f".github/workflows/{workflow}.yml").read_text().split("\njobs:\n")
                job = re.search(rf"^  {job_id}:\n(.*?)(?=^  [\w-]+:|\Z)", jobs, re.M | re.S)[1]
                header, steps = job.split("\n    steps:\n")
                source = (ROOT / script).read_text()
                if "image-channels.sh" in source:
                    source += channels
                required = set(re.findall(r"\$\{([A-Z_]\w*):?\?", source))
                command = rf"^ *(?:run: )?{re.escape(f'bash {script}')}{arguments}(?=\s|$)"
                calls = [step for step in re.split(r"^      - ", steps, flags=re.M) if re.search(command, step, re.M)]
                self.assertTrue(calls, f"No step calls {script}")
                for step in calls:
                    env = environment(workflow_header, "") | environment(header, "    ") | environment(step, "        ")
                    provided = {key for key, value in env.items() if not re.fullmatch(r"(?:''|\"\"|null|~)?\s*(?:#.*)?", value)}
                    self.assertEqual(required - provided - {"GITHUB_SHA"}, set(), f"Missing environment for {script}")
                    dependencies = set(re.findall(r"\bneeds\.([\w-]+)\.outputs\.", " ".join(env.values())))
                    needs = re.findall(r"^    needs: ([^#\n]+)", header, re.M)
                    direct = set(re.findall(r"[\w-]+", "".join(needs)))
                    self.assertEqual(dependencies - direct, set(), "Missing direct job dependencies")


if __name__ == "__main__":
    unittest.main()
