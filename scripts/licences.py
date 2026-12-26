#!/usr/bin/env python3
"""Collects the licences of every library in a build: licences.py <target> > file"""
import json
import pathlib
import subprocess
import sys

meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", sys.argv[1]]))
used = {n["id"] for n in meta["resolve"]["nodes"]} - {meta["resolve"]["root"]}
out = ["Camkeep is built with these libraries. Each keeps its own licence.\n"]
for p in sorted((p for p in meta["packages"] if p["id"] in used), key=lambda p: (p["name"], p["version"])):
    out.append("=" * 78 + f"\n{p['name']} {p['version']}\nLicence: {p['license'] or 'see below'}\n{p['repository'] or ''}\n")
    folder = pathlib.Path(p["manifest_path"]).parent
    for f in sorted(folder.iterdir()):
        if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "COPYRIGHT")):
            out.append(f"--- {f.name}\n{f.read_text('utf-8', 'replace').strip()}\n")
sys.stdout.reconfigure(encoding="utf-8")
print("\n".join(out))
