#!/usr/bin/env python3
"""Prints the license of brenTV and those of what is built into it.

Usage: licenses.py TARGET [FFMPEG] > licenses.txt

TARGET is one such as aarch64-apple-ios, FFMPEG what build-ffmpeg.sh made.
Settings shows the file, which lies next to the program. It has what the
licenses ask for and no more. Where there is a choice, the one that asks for
least counts: the Apache License wants its text in a built program, but no names.
"""
import json
import os
import re
import subprocess
import sys

# These ask for nothing in a program that is given away built.
SILENT = {"Zlib", "Unlicense", "0BSD", "CC0-1.0"}


def cargo(*args):
    return subprocess.run(["cargo", *args], check=True, capture_output=True, text=True).stdout


tree = cargo("tree", "--locked", "--edges=normal,no-proc-macro", f"--target={sys.argv[1]}", "--prefix=none", "--format={p}")
built = {tuple(line.split()[:2]) for line in tree.splitlines()}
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
packages = json.loads(cargo("metadata", "--locked", "--format-version=1"))["packages"]
for package in sorted(packages, key=lambda p: (p["name"], p["version"])):
    name, terms = package["name"], package["license"]
    if package["source"] is None or (name, "v" + package["version"]) not in built:
        continue
    folder = os.path.dirname(package["manifest_path"])
    files = sorted(os.listdir(folder))
    for file in files:
        if file.startswith("NOTICE"):
            add(name, folder, file)
    # Those with "WITH" and "AND" have to be looked at. The MIT part of dpi is
    # for systems without Rust's whole library.
    if (SILENT | {"Apache-2.0"}) & set(re.split(r" OR |/", terms)) or name == "dpi":
        continue
    chosen = [f for f in files if f.startswith(("LICENSE", "COPYING"))]
    if not chosen or " AND " in terms:
        sys.exit(f"{name} ({terms}) needs a look at its license")
    for file in chosen:
        add(name, folder, file)
add("Rust's libraries, the Material Icons and all packages that offer this license", here, "../assets/icons-LICENSE")
if len(sys.argv) > 2:
    add("FFmpeg", sys.argv[2], "COPYING.LGPLv2.1")

with open(os.path.join(here, "../LICENSE"), encoding="utf-8") as file:
    print("brenTV\n\n" + file.read().strip())
print("\n\nWhat follows is built into it.")
if len(sys.argv) > 2:
    with open(os.path.join(here, "ffmpeg-notices.txt"), encoding="utf-8") as file:
        print("\n\n" + file.read().strip())
for text, users in sorted(texts.values(), key=lambda t: (len(t[0]) > 5000, -len(t[1]))):
    print("\n")
    for name, holders in users.items():
        print("\n".join([name + (":" if holders else "")] + ["  " + h for h in holders]))
    print("\n" + text)
