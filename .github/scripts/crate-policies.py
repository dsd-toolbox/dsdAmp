#!/usr/bin/env python3
"""Each workspace member's licence policy. This is the only allow-list.

The licence check, cargo-deny and the MSRV job read this script instead of
keeping their own copies. One tab-separated line per member, on stdout:

    name, SPDX licence, cargo-deny config, manifest path

deny.toml covers MIT OR Apache-2.0 and MIT (the permissive libraries, which the
MSRV job may build on an older toolchain than the programs). deny-programs.toml
covers GPL-3.0-or-later, including a future GPL library such as dsdamp-asio.
Any other licence fails: a new licence needs a decision first (AGENTS.md).

The crate directory must also hold byte-identical copies of the root licence
texts for that expression, and no other licence text:

    MIT OR Apache-2.0    LICENSE-MIT and LICENSE-APACHE
    MIT                  LICENSE-MIT
    GPL-3.0-or-later     COPYING

Fields are separated by tabs. Read them with IFS set to a tab: the SPDX
expression contains spaces.
"""

import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# config file, then the licence texts that must sit beside the manifest.
POLICIES = {
    "MIT OR Apache-2.0": ("deny.toml", ("LICENSE-APACHE", "LICENSE-MIT")),
    "MIT": ("deny.toml", ("LICENSE-MIT",)),
    "GPL-3.0-or-later": ("deny-programs.toml", ("COPYING",)),
}

def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


def is_licence_file(name):
    # The same prefixes Cargo packages on its own (LICENSE-MIT, COPYING, ...).
    lower = name.lower()
    return lower.startswith(("license", "licence", "copying", "unlicense"))


def licence_files(crate_dir):
    return sorted(
        path.name for path in crate_dir.iterdir() if path.is_file() and is_licence_file(path.name)
    )


def check_texts(name, licence, crate_dir, texts):
    expected = sorted(texts)
    found = licence_files(crate_dir)
    if found != expected:
        fail(f"{name}: licence files {found or ['none']} but {licence} requires {expected}")
    for text in texts:
        crate_text = crate_dir / text
        root_text = ROOT / text
        if not root_text.is_file():
            fail(f"repository root has no {text}")
        if crate_text.read_bytes() != root_text.read_bytes():
            rel = crate_text.resolve().relative_to(ROOT).as_posix()
            fail(f"{name}: {rel} differs from {text}")


def members():
    try:
        raw = subprocess.check_output(
            ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"],
            cwd=ROOT,
            text=True,
        )
    except subprocess.CalledProcessError as err:
        fail(f"cargo metadata failed ({err.returncode})")
    meta = json.loads(raw)
    wanted = set(meta["workspace_members"])
    rows = []
    for pkg in meta["packages"]:
        if pkg["id"] not in wanted:
            continue
        name = pkg["name"]
        licence = pkg["license"] or ""
        policy = POLICIES.get(licence)
        if policy is None:
            fail(
                f"{name} has licence '{licence}'; only "
                "MIT OR Apache-2.0, MIT and GPL-3.0-or-later are allowed"
            )
        config, texts = policy
        manifest = Path(pkg["manifest_path"])
        check_texts(name, licence, manifest.parent, texts)
        relative = Path(os.path.relpath(manifest, ROOT)).as_posix()
        rows.append((name, licence, config, relative))
    return rows


def main():
    for name, licence, config, manifest in sorted(members()):
        print(f"{name}\t{licence}\t{config}\t{manifest}")


if __name__ == "__main__":
    main()
