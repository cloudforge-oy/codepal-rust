#!/usr/bin/env python3
"""Writes the licences of the crates compiled into CodePal: licenses.py <file>."""

import json
import subprocess
import sys
from pathlib import Path

target = next(l.split()[1] for l in subprocess.check_output(["rustc", "-vV"], text=True).splitlines() if l.startswith("host:"))
command = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target]
meta = json.loads(subprocess.check_output(command))
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

# What ends up in the program: normal dependencies, not those of tests and build scripts.
used, todo = set(), [meta["resolve"]["root"]]
while todo:
    for dep in nodes[todo.pop()]["deps"]:
        if dep["pkg"] not in used and any(k["kind"] is None for k in dep["dep_kinds"]):
            used.add(dep["pkg"])
            todo.append(dep["pkg"])

texts = {}  # licence text -> crates
for p in sorted((packages[i] for i in used), key=lambda p: p["name"]):
    name = f"{p['name']} {p['version']}"
    # Crates in a repository of several keep the licence at its root.
    folders = [Path(p["manifest_path"]).parent]
    if p["source"].startswith("git+"):
        folders += folders[0].parents[:2]
    files = []
    for folder in folders:
        files = files or sorted(
            f for f in folder.iterdir() if f.is_file() and f.name.upper().startswith(("LICEN", "COPYING", "NOTICE", "UNLICENSE"))
        )
    # C libraries that a crate brings along, such as QuickJS.
    files += sorted(f for f in folders[0].glob("*/LICEN*") if f.is_file())
    found = [f.read_text("utf-8", "replace").strip() for f in files] or [f"Licence: {p['license']}. {p['repository'] or ''}"]
    for text in found:
        texts.setdefault(text, []).append(name)

out = ["Licences of the Rust crates compiled into CodePal."]
for text, crates in texts.items():
    out.append("=" * 80 + "\n" + ", ".join(crates) + "\n\n" + text)
Path(sys.argv[1]).write_text("\n\n".join(out) + "\n", "utf-8")
print(f"{len(used)} crates, {len(texts)} licence texts")
