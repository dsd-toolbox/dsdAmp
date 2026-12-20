#!/usr/bin/env python3
"""Changelog fragments (changelog.d/): check a pull request, or fold them into CHANGELOG.md.

Each pull request adds one Markdown file per entry, changelog.d/<issue>.<section>.md, instead of
editing CHANGELOG.md, so pull requests stop conflicting with each other. <section> is one of the
Keep a Changelog sections below. The release pull request folds the fragments in and deletes them.

    changelog.py check BASE_SHA HEAD_SHA   # CI: a code change adds a fragment
    changelog.py fold                      # release: fragments -> CHANGELOG.md "## Unreleased"
    changelog.py lint                      # fragment names and contents are well formed
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FRAGMENTS = ROOT / "changelog.d"
CHANGELOG = ROOT / "CHANGELOG.md"
# Keep a Changelog order.
SECTIONS = ["added", "changed", "deprecated", "removed", "fixed", "security"]
NAME = re.compile(r"^(\d+)\.(" + "|".join(SECTIONS) + r")(?:\.(\d+))?\.md$")
# Paths whose change needs a changelog entry: the shipped code.
CODE = re.compile(r"^(crates/|fuzz/|Cargo\.toml$|Cargo\.lock$)")


def fragments() -> list[tuple[Path, int, str, int]]:
    out = []
    for path in sorted(FRAGMENTS.glob("*.md")):
        if path.name == "README.md":
            continue
        m = NAME.match(path.name)
        if not m:
            sys.exit(f"{path.relative_to(ROOT)}: name must be <issue>.<section>[.<n>].md, "
                     f"section one of {', '.join(SECTIONS)}")
        out.append((path, int(m.group(1)), m.group(2), int(m.group(3) or 0)))
    return out


def lint() -> None:
    for path, _, _, _ in fragments():
        text = path.read_text(encoding="utf-8").strip()
        if not text.startswith("- "):
            sys.exit(f"{path.relative_to(ROOT)}: must be one or more list items starting with '- '")
        if re.search(r"^#", text, re.M):
            sys.exit(f"{path.relative_to(ROOT)}: no headings; the section comes from the file name")


def check(base: str, head: str) -> None:
    lint()
    diff = subprocess.run(["git", "diff", "--name-status", f"{base}...{head}"], cwd=ROOT,
                          check=True, capture_output=True, text=True).stdout.splitlines()
    changed = {line.split("\t")[-1]: line.split("\t")[0] for line in diff if line}
    code = sorted(p for p in changed if CODE.match(p))
    added = [p for p, s in changed.items()
             if p.startswith("changelog.d/") and p != "changelog.d/README.md" and s[0] in "AM"]
    edited = "CHANGELOG.md" in changed
    if edited and not any(p.startswith("changelog.d/") and s == "D" for p, s in changed.items()):
        print("::warning file=CHANGELOG.md::Add a changelog.d/<issue>.<section>.md fragment "
              "instead of editing CHANGELOG.md (AGENTS.md). Only the release pull request edits it.")
    if not code:
        print("No code change: no changelog entry needed.")
        return
    if added or edited:
        print("Changelog entry present: " + ", ".join(added or ["CHANGELOG.md"]))
        return
    print("::error::This pull request changes code but adds no changelog.d/<issue>.<section>.md "
          "fragment (see changelog.d/README.md). Changed code: " + ", ".join(code[:10]))
    sys.exit(1)


def fold() -> None:
    lint()
    frags = fragments()
    if not frags:
        print("No fragments to fold.")
        return
    lines = CHANGELOG.read_text(encoding="utf-8").splitlines()
    try:
        start = lines.index("## Unreleased")
    except ValueError:
        sys.exit("CHANGELOG.md has no '## Unreleased' heading")
    end = next((i for i in range(start + 1, len(lines)) if lines[i].startswith("## ")), len(lines))
    body = lines[start + 1:end]

    # Existing entries per section, in file order.
    current: dict[str, list[str]] = {}
    section = None
    for line in body:
        if line.startswith("### "):
            section = line[4:].strip().lower()
            current.setdefault(section, [])
        elif section is not None:
            current[section].append(line)
    unknown = set(current) - set(SECTIONS)
    if unknown:
        sys.exit(f"CHANGELOG.md Unreleased has unknown sections: {sorted(unknown)}")

    for path, _, sec, _ in sorted(frags, key=lambda f: (f[1], f[3])):
        entries = current.setdefault(sec, [])
        while entries and not entries[-1].strip():
            entries.pop()
        entries.extend(path.read_text(encoding="utf-8").strip().splitlines())

    new_body = [""]
    for sec in SECTIONS:
        entries = current.get(sec)
        if not entries:
            continue
        while entries and not entries[0].strip():
            entries.pop(0)
        while entries and not entries[-1].strip():
            entries.pop()
        new_body += [f"### {sec.capitalize()}", ""] + entries + [""]
    CHANGELOG.write_text("\n".join(lines[:start + 1] + new_body + lines[end:]) + "\n",
                         encoding="utf-8")
    for path, _, _, _ in frags:
        path.unlink()
    print(f"Folded {len(frags)} fragment(s) into CHANGELOG.md")


def main() -> None:
    args = sys.argv[1:]
    if args[:1] == ["check"] and len(args) == 3:
        check(args[1], args[2])
    elif args == ["fold"]:
        fold()
    elif args == ["lint"]:
        lint()
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
