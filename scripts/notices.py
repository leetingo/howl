#!/usr/bin/env python3
"""Prints the notices of the third-party code that crate PACKAGE links when
cargo builds it for TARGET: the file package.sh puts beside LICENSE.

Usage: scripts/notices.py PACKAGE TARGET

The crates are those `cargo tree` resolves, and the texts are the licence
files in their sources. So C code and data that a crate bundles, such as
libopus, come with the crate. Of Howl's own crates it takes the licence
files of what they bundle, such as RNNoise.
A crate whose terms it finds nowhere fails the run.
"""

import json
import os
import re
import shutil
import struct
import subprocess
import sys
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LICENCE = re.compile(r"licen[cs]e|copying|copyright|notice", re.I)
CODE = {".rs", ".c", ".h", ".java", ".swift", ".py", ".js", ".ts", ".json", ".toml", ".bin"}
# Not part of a build.
UNLINKED = re.compile(r"^(\..*|target|examples|(.*-)?tests?)$")


def run(*command):
    return subprocess.run(command, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout


def licence_files(crate):
    """The licence files of a crate, by their path in it."""
    top = Path(crate["manifest_path"]).parent
    found = {}
    for folder, folders, names in os.walk(top):
        folders[:] = sorted(f for f in folders if not UNLINKED.match(f))
        for name in sorted(names):
            path = Path(folder, name)
            if LICENCE.search(name) and path.suffix.lower() not in CODE:
                found[str(path.relative_to(top))] = path.read_text("utf-8", "replace")
    return found


def standard_text(name):
    """The text of a licence as SPDX names it, from the Rust toolchain."""
    folder = Path(run("rustc", "--print", "sysroot").strip(), "share/doc/rust/licenses")
    text = (folder / f"{name}.txt").read_text("utf-8")
    return text.replace("Copyright (c) <year> <copyright holders>\n\n", "")


def terms(crate, crates):
    """The licence text of a crate that comes without one: that of another
    crate of its repository, or else the standard text."""
    for other in crates:
        if crate["repository"] and (other["repository"], other["license"]) == (crate["repository"], crate["license"]):
            for path, text in licence_files(other).items():
                if "/" not in path:
                    return text
    licence = crate["license"] or ""
    for name in ("MIT", "Apache-2.0"):
        if " AND " not in licence and name in re.split(r"[\s/()]+", licence):
            return standard_text(name)
    sys.exit(f"{crate['name']} {crate['version']}: no licence file, and no text for \"{licence}\"")


def two_face_files(crate):
    """The licences of the syntaxes and themes in two-face, which it packs
    as bincode: two lists of (kind: u32, text, path)."""
    packed = Path(crate["manifest_path"]).parent / "generated/acknowledgements_full.bin"
    data = zlib.decompress(packed.read_bytes())
    at = 0

    def number(form):
        nonlocal at
        value = struct.unpack_from(form, data, at)[0]
        at += struct.calcsize(form)
        return value

    def string():
        nonlocal at
        size = number("<Q")
        at += size
        return data[at - size : at].decode()

    found = {}
    for _ in range(2):
        for _ in range(number("<Q")):
            number("<I")
            text = string()
            found[string()] = text
    if at != len(data):
        sys.exit("two-face packs its licences in another form")
    return found


def mingw_text():
    """The terms of the MinGW-w64 runtime, which its gcc links into every
    executable."""
    gcc = shutil.which("x86_64-w64-mingw32-gcc")
    for folder in Path(gcc or "/").resolve().parents:
        if (folder / "COPYING").is_file():
            return (folder / "COPYING").read_text("utf-8")
    sys.exit("no COPYING of MinGW-w64 above x86_64-w64-mingw32-gcc")


def main(package, target):
    metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1"))
    crates = sorted(metadata["packages"], key=lambda c: (c["name"], c["version"]))
    tree = run("cargo", "tree", "--locked", "-p", package, "--target", target,
               "-e", "normal,no-proc-macro", "--prefix", "none", "-f", "{p}")
    linked = {tuple(line.split()[:2]) for line in tree.splitlines()}

    rust = run("rustc", "--version").split()[1]
    index = [f"Rust standard library {rust}: MIT OR Apache-2.0, https://www.rust-lang.org"]
    # The text as words, so that line breaks make no difference, to the
    # text and to what it covers.
    texts = {}

    def add(label, text):
        texts.setdefault(" ".join(text.split()), (text.strip(), []))[1].append(label)

    add("Rust standard library, by The Rust Project Developers (see https://thanks.rust-lang.org)", standard_text("MIT"))
    add("Rust standard library (tables of Unicode)", standard_text("Unicode-3.0"))
    if "windows-gnu" in target:
        index.append("MinGW-w64 runtime: ZPL-2.1, https://www.mingw-w64.org")
        add("MinGW-w64 runtime", mingw_text())
    for crate in crates:
        name = f"{crate['name']} {crate['version']}"
        if (crate["name"], f"v{crate['version']}") not in linked:
            continue
        files = licence_files(crate)
        if crate["name"] == "two-face":
            files.update(two_face_files(crate))
        # Howl's own crates have no source: LICENSE covers them.
        if crate["source"]:
            index.append(f"{name}: {crate['license']}, {crate['repository'] or 'https://crates.io/crates/' + crate['name']}")
            if not any("/" not in path for path in files):
                authors = ", ".join(crate["authors"])
                add(f"{name}, by {authors}" if authors else name, terms(crate, crates))
        for path, text in files.items():
            add(f"{name} ({path})", text)

    print("Howl is under the MIT License: see LICENSE. It holds the third-party code\n"
          "below, under the terms that follow the list.\n")
    print("\n".join(index))
    for text, labels in texts.values():
        print(f"\n{'=' * 78}\n" + "\n".join(labels) + f"\n{'-' * 78}\n\n{text}")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
