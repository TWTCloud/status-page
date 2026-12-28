#!/usr/bin/env python3
"""Prints, as GitHub outputs, what CI must run for the changes since a commit.

Without a commit, or with one outside the history of HEAD, everything runs. A path nobody
thought of counts as code, and one that several probes share selects them all: this filter
may run too much, never too little.
"""

import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# What the public page is made of, and what its browser tests serve with it.
PAGE = ("web/", "templates/public/", "docs/mockups/status/data/", "src/page_files.rs")
EVERYTHING = re.compile(r"\.github/|Cargo\.(toml|lock)$")
PROBE_FILE = re.compile(r"(?:src/probe/|tests/phase5_|tests/fixtures/phase5/)(\w+)")


def chunks(items, size):
    """Several short builds share a job, and its compiled dependencies."""
    return [" ".join(items[start : start + size]) for start in range(0, len(items), size)]


def scope(paths, probes, fixtures):
    """`paths` is None when everything must run. Probes are named after their module."""
    full = paths is None or any(EVERYTHING.match(path) for path in paths)
    code = [path for path in paths or [] if not path.endswith(".md")]
    rust = full or any(not path.startswith("console/") for path in code)
    touched = {match[1] for path in code if (match := PROBE_FILE.match(path))}
    if full or touched - set(probes):
        touched = set(probes)
    selected = [probe for probe in probes if probe in touched]
    features = ["probe-" + probe.replace("_", "-") for probe in selected]
    return {
        "code": full or bool(code),
        "rust": rust,
        "console": full or any(path.startswith(("console/", "web/fonts/")) for path in code),
        "web": full or any(path.startswith(PAGE) for path in code),
        "features": (["all"] if rust else []) + chunks(features, 4),
        "sizes": chunks(["minimal", *features, "candidate"], 3) if features else [],
        "fixtures": chunks([probe for probe in selected if probe in fixtures], 4),
    }


def changed_since(base):
    def git(*arguments):
        return subprocess.run(["git", "-C", ROOT, *arguments], capture_output=True, text=True)

    if git("merge-base", "--is-ancestor", base, "HEAD").returncode:
        return None
    diff = git("diff", "--name-only", "--no-renames", base, "HEAD")
    diff.check_returncode()
    return diff.stdout.splitlines()


def main():
    manifest = tomllib.loads((ROOT / "Cargo.toml").read_text())
    probes = [name[6:].replace("-", "_") for name in manifest["features"] if name.startswith("probe-")]
    fixtures = {script.parent.name for script in ROOT.glob("tests/fixtures/phase5/*/ci.sh")}
    assert fixtures <= set(probes), "A fixture has no probe feature of its name"
    base = sys.argv[1] if len(sys.argv) > 1 else ""
    for name, value in scope(changed_since(base) if base else None, probes, fixtures).items():
        print(f"{name}={json.dumps(value)}")


if __name__ == "__main__":
    main()
