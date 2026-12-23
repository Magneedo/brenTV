#!/usr/bin/env python3
"""Prints the license of brenTV and those of what is built into it.

Usage: licenses.py TARGET [FFMPEG] > licenses.txt

TARGET is one such as aarch64-apple-ios, FFMPEG what build-ffmpeg.sh made.
Settings shows the file, which lies next to the program. It has what the
licenses ask for and no more: where there is a choice, the one that asks for
least counts, and each text is there once.
"""
import json
import os
import re
import subprocess
import sys

# These ask for nothing in a program that is given away built.
SILENT = {"Zlib", "Unlicense", "0BSD", "CC0-1.0"}

command = ["cargo", "metadata", "--locked", "--format-version=1", "--filter-platform", sys.argv[1]]
data = json.loads(subprocess.run(command, check=True, capture_output=True).stdout)
packages = {p["id"]: p for p in data["packages"]}
needs = {
    node["id"]: [d["pkg"] for d in node["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    for node in data["resolve"]["nodes"]
}
built, todo = set(), [data["resolve"]["root"]]
while todo:
    package = todo.pop()
    # Macros only run while brenTV is built.
    if package not in built and packages[package]["targets"][0]["kind"] != ["proc-macro"]:
        built.add(package)
        todo += needs[package]

texts = {}  # what each says without the names in it, and who uses it


def add(name, *path):
    with open(os.path.join(*path), encoding="utf-8", errors="replace") as file:
        lines = [line.strip() for line in file.read().strip().split("\n")]
    title = r"(The )?MIT License( \(MIT\))?|=+|-+"
    holder = r"(Copyright|\(c\)|©) .*(\d{4}|Developers|Contributors|Authors)"
    whole = len(lines) > 100  # the long ones name others, and stay as they are
    holders = [] if whole else [line for line in lines if re.match(holder, line, re.I)]
    rest = [line for line in lines if line not in holders and not re.fullmatch(title, line, re.I)]
    key = re.sub(r"\W+", " ", " ".join(rest)).strip().lower()
    text = re.sub(r"\n{3,}", "\n\n", "\n".join(lines if whole else rest)).strip()
    users = texts.setdefault(key, (text, {}))[1]
    users.setdefault(name, []).extend(h for h in holders if h not in users.get(name, []))


here = os.path.dirname(os.path.abspath(__file__))
for package in sorted((packages[p] for p in built), key=lambda p: p["name"]):
    if package["source"] is None or SILENT & set(re.split(r" OR |/", package["license"])):
        continue
    folder = os.path.dirname(package["manifest_path"])
    files = [f for f in os.listdir(folder) if f.startswith(("LICENSE", "COPYING"))]
    # Of the others MIT is the short one.
    chosen = [f for f in files if "MIT" in f] or [f for f in files if "APACHE" not in f] or files
    if " AND " in package["license"]:
        chosen = files
    if not chosen:
        sys.exit(f"{package['name']} brings no license")
    for file in chosen:
        add(package["name"], folder, file)
add("Material Icons, cut down to those used here", here, "../assets/icons-LICENSE")
if len(sys.argv) > 2:
    add("FFmpeg", sys.argv[2], "COPYING.LGPLv2.1")

with open(os.path.join(here, "../LICENSE"), encoding="utf-8") as file:
    print("brenTV\n\n" + file.read().strip())
print("\n\nbrenTV is built with the Rust standard library (MIT, Copyright (c) The Rust Project \
Contributors) and with what follows.")
if len(sys.argv) > 2:
    print("""
FFmpeg (LGPL 2.1 or later) is unchanged and from https://ffmpeg.org, with only the parts that \
scripts/build-ffmpeg.sh names. With the source at https://github.com/Magneedo/brenTV, brenTV can be \
built with a changed FFmpeg.""")
for text, users in sorted(texts.values(), key=lambda t: (len(t[0]) > 5000, -len(t[1]))):
    print("\n")
    for name, holders in users.items():
        print("\n".join([name + (":" if holders else "")] + ["  " + h for h in holders]))
    print("\n" + text)
