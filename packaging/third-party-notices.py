#!/usr/bin/env python3
"""Gather the licences of everything the program contains and did not write itself.

Usage: third-party-notices.py OUTPUT_DIRECTORY [CARGO_FEATURES]
Run from the root of the repository, with the console and the public page built, on the machine that builds the program.
"""

import json
import shutil
import subprocess
import sys
from pathlib import Path

PREFIXES = ("LICENSE", "LICENCE", "NOTICE", "COPYING", "COPYRIGHT", "UNLICENSE")
SOURCE_CODE = {".c", ".go", ".h", ".json", ".py", ".rs", ".toml"}
# Files the program embeds or links without a package manager.
EMBEDDED = [
    ("htmx", "0BSD", "assets/admin/htmx/LICENSE"),
    ("uPlot", "MIT", "assets/admin/uplot/LICENSE"),
    ("Hanken Grotesk", "OFL-1.1", "web/fonts/OFL-hankengrotesk.txt"),
    ("JetBrains Mono", "OFL-1.1", "console/src/assets/fonts/OFL-jetbrainsmono.txt"),
    ("musl", "MIT", "packaging/notices/musl.txt"),
]


def output(*command):
    return subprocess.check_output(command, text=True)


def crates(features):
    """The crates linked into the program: neither build tools, macros nor test dependencies."""
    selected = ("--locked", "--no-default-features", "--features", features)
    tree = output("cargo", "tree", *selected, "-e", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}")
    linked = {tuple(line.split()[:2]) for line in tree.splitlines()[1:]}
    metadata = json.loads(output("cargo", "metadata", *selected, "--format-version", "1"))
    for package in metadata["packages"]:
        if (package["name"], "v" + package["version"]) not in linked:
            continue
        directory = Path(package["manifest_path"]).parent
        files = {
            path for path in directory.rglob("*")
            if path.is_file() and path.name.upper().startswith(PREFIXES) and path.suffix not in SOURCE_CODE
        }
        if package["license_file"]:
            files.add(directory / package["license_file"])
        texts = [path.read_text(errors="replace") for path in sorted(files)]
        if not texts:
            texts = [
                "The package has no licence file. It declares:\n"
                f"Licence: {package['license']}\n"
                f"Authors: {', '.join(package['authors']) or 'not given'}\n"
                f"Source: {package['repository'] or 'https://crates.io/crates/' + package['name']}"
            ]
        yield f"{package['name']} {package['version']}", package["license"] or package["license_file"], texts


def main():
    destination = Path(sys.argv[1])
    features = sys.argv[2] if len(sys.argv) > 2 else ""
    components = [(name, license, [Path(path).read_text()]) for name, license, path in EMBEDDED]
    components += crates(features)
    # The console and the page share some packages.
    packages = {}
    for built in ("console/dist", "web/public-status/dist"):
        for package in json.loads(Path(built, "licenses.json").read_text()):
            packages[f"{package['name']} {package['version']}"] = (package["license"], package["texts"])
    components += [(name, *package) for name, package in packages.items()]
    components.sort(key=lambda component: component[0].lower())

    # Most packages carry the same few texts: each is written once.
    shared = {}
    for name, _, texts in components:
        for text in texts:
            _, names = shared.setdefault(" ".join(text.split()), (text.strip("\r\n"), []))
            if name not in names:
                names.append(name)

    rule = "=" * 80
    lines = [
        "TWT Status contains the components below, each under its own licence.",
        "The Rust standard library is described in rust-library/COPYRIGHT-library.html.",
        "",
        *(f"{name}: {license}" for name, license, _ in components),
    ]
    for text, names in shared.values():
        lines += ["", rule, ", ".join(names), rule, "", text]
    destination.mkdir(parents=True)
    (destination / "NOTICES.txt").write_text("\n".join(lines) + "\n")

    # Contents only: the Rust image leaves its own files writable by everyone.
    rust = Path(output("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
    library = destination / "rust-library"
    (library / "licenses").mkdir(parents=True)
    for source in [rust / "COPYRIGHT-library.html", *(rust / "licenses").iterdir()]:
        shutil.copyfile(source, library / source.relative_to(rust))
    print(f"{len(components)} components, {len(shared)} texts")


if __name__ == "__main__":
    main()
