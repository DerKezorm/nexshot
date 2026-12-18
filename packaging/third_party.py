#!/usr/bin/env python3
"""Writes THIRD-PARTY.md: every library built into nexshot, its licence, and
the licence texts its authors ship, as binary packages must carry them.

    python3 packaging/third_party.py > THIRD-PARTY.md
"""
import json
import os
import subprocess
import sys

TARGET = "x86_64-unknown-linux-gnu"
NAMES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")


def crates():
    """The crates of nexshot's normal dependency tree on Linux, without nexshot."""
    out = subprocess.run(
        ["cargo", "tree", "--offline", "-e", "normal", "--target", TARGET, "--prefix", "none", "-f", "{p}"],
        check=True, capture_output=True, text=True,
    ).stdout
    seen = set()
    for line in out.splitlines():
        parts = line.replace(" (*)", "").split()
        if len(parts) >= 2 and parts[0] != "nexshot":
            seen.add((parts[0], parts[1].lstrip("v")))
    return seen


def main():
    run = subprocess.run(
        ["cargo", "metadata", "--offline", "--format-version", "1", "--filter-platform", TARGET],
        capture_output=True, text=True,
    )
    if run.returncode:
        sys.exit(run.stderr)
    meta = json.loads(run.stdout)
    wanted = crates()
    packages = sorted(
        (p for p in meta["packages"] if (p["name"], p["version"]) in wanted),
        key=lambda p: (p["name"], p["version"]),
    )
    missing = wanted - {(p["name"], p["version"]) for p in packages}
    if missing:
        sys.exit(f"not in cargo metadata: {sorted(missing)}")

    w = sys.stdout.write
    w("# Libraries in nexshot\n\n")
    w("nexshot is free software under the GPL-3.0-or-later (see LICENSE). It is built\n")
    w("with the following libraries; their licences and notices follow.\n\n")
    w("| Library | Version | Licence |\n|---|---|---|\n")
    for p in packages:
        w(f"| {p['name']} | {p['version']} | {p.get('license') or p.get('license_file') or '?'} |\n")
    w("\n")
    texts = {}
    for p in packages:
        root = os.path.dirname(p["manifest_path"])
        files = sorted(f for f in os.listdir(root) if f.upper().startswith(NAMES) and os.path.isfile(os.path.join(root, f)))
        for f in files:
            with open(os.path.join(root, f), encoding="utf-8", errors="replace") as fh:
                text = fh.read().strip()
            texts.setdefault(text, []).append(f"{p['name']} {p['version']} ({f})")
    without = [p["name"] for p in packages
               if not any(f"{p['name']} {p['version']} " in who for whos in texts.values() for who in whos)]
    for text, who in texts.items():
        w("## " + ", ".join(who) + "\n\n```\n" + text + "\n```\n\n")
    if without:
        w("## Without a licence file of their own\n\n")
        w("These ship no licence text; their licence is the one named in the table above:\n")
        w(", ".join(without) + ".\n")


if __name__ == "__main__":
    main()
