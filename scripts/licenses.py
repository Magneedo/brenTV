#!/usr/bin/env python3
"""Prints the licenses of everything built into brenTV.

Usage: licenses.py TARGET [FFMPEG] > licenses.txt

TARGET is one such as aarch64-apple-ios, FFMPEG what build-ffmpeg.sh made.
Settings shows the file, which lies next to the program.
"""
import json
import os
import subprocess
import sys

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

texts = {}  # by what they say, whatever the line breaks


def add(name, *path):
    with open(os.path.join(*path), encoding="utf-8", errors="replace") as file:
        text = file.read()
    texts.setdefault(" ".join(text.split()), (text.strip(), []))[1].append(name)


here = os.path.dirname(os.path.abspath(__file__))
add("brenTV", here, "../LICENSE")
if len(sys.argv) > 2:
    add("FFmpeg", sys.argv[2], "COPYING.LGPLv2.1")
for package in sorted((packages[p] for p in built), key=lambda p: p["name"]):
    if package["source"] is None:
        continue
    folder = os.path.dirname(package["manifest_path"])
    files = [f for f in os.listdir(folder) if f.startswith(("LICENSE", "COPYING"))]
    # Where there is a choice it is the short one, MIT.
    chosen = [f for f in files if "MIT" in f] or [f for f in files if "APACHE" not in f] or files
    if not chosen:
        sys.exit(f"{package['name']} brings no license")
    for file in chosen:
        add(package["name"], folder, file)

print("""brenTV is free software under the GNU Affero General Public License, version 3 or later. It \
is based on Fred TV Mobile by Fredolx. Its source is at https://github.com/Magneedo/brenTV

It is built with the software below and with the Rust standard library (MIT, The Rust Project \
Contributors). Icons are from Google's Material Symbols (Apache 2.0).""")
if len(sys.argv) > 2:
    print("""
It also has parts of FFmpeg (LGPL 2.1 or later), unchanged and from https://ffmpeg.org. \
scripts/build-ffmpeg.sh of brenTV's source says which, and builds them anew; with that, brenTV can \
be built with a changed FFmpeg.""")
for text, names in sorted(texts.values(), key=lambda t: (len(t[0]) > 5000, t[1])):
    print(f"\n\n{', '.join(dict.fromkeys(names))}\n\n{text}")
