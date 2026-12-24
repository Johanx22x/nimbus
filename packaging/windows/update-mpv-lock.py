#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Writes packaging/windows/mpv.lock, the mpv build the Windows release bundles.

The build is MSYS2's UCRT64 mpv package and the libraries it loads, taken
unchanged from the MSYS2 repository (docs/release.md). Starting from
mpv.exe, the script follows the PE import tables through the packages'
DLLs: only the DLLs mpv.exe really loads are bundled, not the whole
dependency tree. A DLL that no package ships is Windows's own; so is
opengl32.dll, which the Mesa package also ships but which must stay the
system's (the GPU driver's), or mpv would draw on the CPU.

Two packages are rebuilt from their MSYS2 source package instead (REBUILT
below), to leave out a library that circumvents encryption: libdvdread
without libdvdcss, and FFmpeg without librtmp. The walk skips those two
libraries (DROPPED). A rebuild compiles against the packages MSYS2 itself
built that package with, read from its .BUILDINFO; the lock pins those as
`sysroot` packages, with their source packages too, since their headers
are compiled in.

For every package that contributes a file, the lock pins the binary
package and its source package (`makepkg --allsource`, the exact
corresponding source) by SHA-256. When a binary package ships no licence
file, the licence files of the upstream archive inside its source package
are listed, so that the release can carry them.

Run it by hand to move to a newer build, then review the diff:

    python3 -I packaging/windows/update-mpv-lock.py --work /var/tmp/mpv-lock

It downloads every package and source package (over a gigabyte) into the
work folder, and reuses what is already there once its checksum matches.
It needs curl, bsdtar, git and objdump (binutils with PE support) on PATH.
"""

import argparse
import hashlib
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

MIRROR = "https://repo.msys2.org/mingw"
REPO = "ucrt64"
PREFIX = "mingw-w64-ucrt-x86_64-"
ROOT = PREFIX + "mpv"
ENTRY = "mpv.exe"
# Names a package ships but Windows must provide (see the module comment).
SYSTEM = {"opengl32.dll"}
# Imports the rebuilds remove, and so never bundled: libdvdcss circumvents
# DVD encryption; librtmp implements an encrypted RTMP handshake that has
# been treated as circumvention, and Nimbus never plays RTMP.
DROPPED = {"libdvdcss-2.dll", "librtmp-1.dll"}
# Packages rebuilt from their source package: name -> (build script, the
# makedepends whose headers the build needs).
REBUILT = {
    PREFIX + "libdvdread": ("build-libdvdread.sh", []),
    PREFIX + "ffmpeg": (
        "build-ffmpeg.sh",
        [PREFIX + n for n in ("vulkan-headers", "amf-headers", "ffnvcodec-headers", "dlfcn")],
    ),
}
# Packages a rebuild must not compile against (the libraries it drops).
NOT_IN_SYSROOT = {PREFIX + "libdvdcss", PREFIX + "rtmpdump"}
# The llvm-mingw UCRT toolchain the rebuilds use, pinned by SHA-256.
TOOLCHAIN = (
    "https://github.com/mstorsjo/llvm-mingw/releases/download/20261215/"
    "llvm-mingw-20261215-ucrt-ubuntu-22.04-x86_64.tar.xz",
    "7f4e94c4c3a22644d55d161c15c3c0cb4aae2373a83af87e460bb8c0af7058be",
)
LICENCE_NAME = re.compile(r"(copying|licen[cs]e|copyright|notice|authors)([._-].*)?", re.I)
INNER_ARCHIVE = re.compile(r".*\.(tar(\.(gz|xz|bz2|zst|lz|lzma))?|tgz|tbz2?|txz|zip)$")


def run(*args, **kwargs):
    return subprocess.run(args, check=True, capture_output=True, text=True, **kwargs).stdout


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def download(url, path, expected=None):
    """Downloads url to path unless a copy with the expected checksum is there."""
    if path.exists() and (expected is None or sha256(path) == expected):
        return path
    part = path.with_name(path.name + ".part")
    subprocess.run(
        ["curl", "-fsSL", "--retry", "5", "--retry-all-errors",
         "--speed-limit", "10000", "--speed-time", "60", "-o", str(part), url],
        check=True,
    )
    part.rename(path)
    if expected is not None and sha256(path) != expected:
        sys.exit(f"error: {path.name} does not match the repository's checksum")
    return path


def read_desc(text):
    fields = {}
    for match in re.finditer(r"%([A-Z0-9]+)%\n(.*?)(?:\n\n|\Z)", text, re.S):
        fields[match.group(1)] = match.group(2).split("\n")
    return fields


def load_database(work):
    """The repository's packages by name, and its DLLs by lower-case name."""
    packages = {}
    dlls = {}
    for kind in ("db", "files"):
        archive = download(f"{MIRROR}/{REPO}/{REPO}.{kind}", work / f"{REPO}.{kind}")
        folder = work / kind
        folder.mkdir(exist_ok=True)
        run("bsdtar", "-xf", str(archive), "-C", str(folder))
    for entry in sorted((work / "db").iterdir()):
        desc = read_desc((entry / "desc").read_text())
        packages[desc["NAME"][0]] = desc
        files = (work / "files" / entry.name / "files").read_text().split("\n")
        for line in files:
            match = re.fullmatch(rf"{REPO}/bin/([^/]+\.(?:dll|exe))", line, re.I)
            if match:
                dlls.setdefault(match.group(1).lower(), []).append((desc["NAME"][0], line))
    return packages, dlls


def closure(packages, root, skip=frozenset()):
    """The names of root's runtime dependencies, itself included."""
    provides = {}
    for name, desc in packages.items():
        for provided in desc.get("PROVIDES", []):
            provides.setdefault(re.split(r"[<>=]", provided)[0], name)
    seen, todo = set(), [root]
    while todo:
        name = todo.pop()
        if name in seen or name in skip:
            continue
        seen.add(name)
        for dep in packages[name].get("DEPENDS", []):
            dep = re.split(r"[<>=]", dep)[0]
            dep = dep if dep in packages else provides.get(dep)
            if dep:
                todo.append(dep)
    return seen


def imports(path):
    return [name.lower() for name in re.findall(r"DLL Name: (\S+)", run("objdump", "-p", str(path)))]


def licence_members(source, base):
    """The licence files at the top of the upstream sources in a source package.

    An upstream archive is named by its path in the source package; a git
    source, kept there as a bare repository, as `git:<path>@<commit>`, with
    the commit the package's .SRCINFO pins (a pinned tag is resolved to
    its commit).
    """
    found = []
    listing = run("bsdtar", "-tf", str(source)).split("\n")
    with tempfile.TemporaryDirectory() as tmp:
        for inner in listing:
            if not inner.startswith(base + "/") or not INNER_ARCHIVE.fullmatch(inner):
                continue
            run("bsdtar", "-xf", str(source), "-C", tmp, inner)
            for member in run("bsdtar", "-tf", str(Path(tmp) / inner)).split("\n"):
                parts = member.rstrip("/").split("/")
                if len(parts) == 2 and not member.endswith("/") and LICENCE_NAME.fullmatch(parts[1]):
                    found.append((inner, member))
        srcinfo = run("bsdtar", "-xOf", str(source), f"{base}/.SRCINFO")
        for match in re.finditer(r"source = (?:([^:\s]+)::)?git\+(\S+?)#(?:commit|tag)=(\S+)", srcinfo):
            name = match.group(1) or match.group(2).rstrip("/").split("/")[-1].removesuffix(".git")
            gitdir = f"{base}/{name}"
            if f"{gitdir}/HEAD" not in listing:
                continue
            run("bsdtar", "-xf", str(source), "-C", tmp, gitdir)
            repo = ["git", "--git-dir", str(Path(tmp) / gitdir)]
            commit = run(*repo, "rev-parse", "--verify", match.group(3) + "^{commit}").strip()
            names = run(*repo, "ls-tree", "--name-only", commit).split("\n")
            found += [(f"git:{gitdir}@{commit}", n) for n in names if LICENCE_NAME.fullmatch(n)]
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--work", type=Path, required=True, help="download folder")
    parser.add_argument("--out", type=Path, default=Path(__file__).with_name("mpv.lock"))
    args = parser.parse_args()
    work = args.work
    (work / "pkg").mkdir(parents=True, exist_ok=True)
    (work / "src").mkdir(exist_ok=True)
    (work / "bin").mkdir(exist_ok=True)

    packages, dlls = load_database(work)
    wanted = closure(packages, ROOT)

    used = {}  # package name -> [paths in it]
    system = set()
    seen, todo = set(), [ENTRY]
    while todo:
        dll = todo.pop()
        if dll in seen:
            continue
        seen.add(dll)
        if dll in DROPPED:
            continue
        if dll in SYSTEM or dll not in dlls:
            system.add(dll)
            continue
        candidates = [c for c in dlls[dll] if c[0] in wanted] or dlls[dll]
        if len(candidates) != 1:
            sys.exit(f"error: {dll} is shipped by {[c[0] for c in candidates]}; pick one")
        name, path = candidates[0]
        desc = packages[name]
        archive = download(f"{MIRROR}/{REPO}/{desc['FILENAME'][0]}",
                           work / "pkg" / desc["FILENAME"][0], desc["SHA256SUM"][0])
        run("bsdtar", "-xf", str(archive), "-C", str(work / "bin"), path)
        used.setdefault(name, []).append(path)
        todo.extend(imports(work / "bin" / path))

    lines = []
    for name in sorted(used):
        desc = packages[name]
        binary = desc["FILENAME"][0]
        source = f"{desc['BASE'][0]}-{desc['VERSION'][0]}.src.tar.zst"
        source_path = download(f"{MIRROR}/sources/{source}", work / "src" / source)
        lines.append(f"pkg {REPO}/{binary} {desc['SHA256SUM'][0]} sources/{source} {sha256(source_path)}")
        for path in sorted(used[name]):
            if name in REBUILT:
                lines.append(f"rebuild {REPO}/{binary} {path} {REBUILT[name][0]}")
            else:
                lines.append(f"file {REPO}/{binary} {path}")
        listing = run("bsdtar", "-tf", str(work / "pkg" / binary))
        if f"{REPO}/share/licenses/" not in listing:
            members = licence_members(source_path, desc["BASE"][0])
            if not members:
                sys.exit(f"error: no licence file for {name}, in the package or its source")
            for inner, member in members:
                lines.append(f"licence {REPO}/{binary} sources/{source} {inner} {member}")

    # What each rebuild compiles against: the versions its .BUILDINFO says
    # MSYS2 built it with, of its dependencies and the header packages.
    sysroot = {}
    for name, (_, headers) in REBUILT.items():
        if name not in used:
            sys.exit(f"error: {name} is to be rebuilt but mpv.exe does not load it")
        binary = work / "pkg" / packages[name]["FILENAME"][0]
        installed = set(re.findall(r"^installed = (\S+)$", run("bsdtar", "-xOf", str(binary), ".BUILDINFO"), re.M))
        names = set()
        for root in [name, *headers]:
            names |= closure(packages, root, NOT_IN_SYSROOT)
        names.discard(name)
        for dep in sorted(names):
            match = [i for i in installed if re.fullmatch(re.escape(dep) + r"-[^-]+-[^-]+-any", i)]
            if not match:
                continue  # not there when MSYS2 built it, so not needed
            sysroot[match[0] + ".pkg.tar.zst"] = dep
    for filename in sorted(sysroot):
        path = download(f"{MIRROR}/{REPO}/{filename}", work / "pkg" / filename)
        info = run("bsdtar", "-xOf", str(path), ".PKGINFO")
        base = re.search(r"^pkgbase = (\S+)$", info, re.M).group(1)
        version = re.search(r"^pkgver = (\S+)$", info, re.M).group(1)
        source = f"{base}-{version}.src.tar.zst"
        source_path = download(f"{MIRROR}/sources/{source}", work / "src" / source)
        lines.append(f"sysroot {REPO}/{filename} {sha256(path)} sources/{source} {sha256(source_path)}")
    for dll in sorted(system):
        lines.append(f"system {dll}")

    mpv = packages[ROOT]["VERSION"][0]
    header = f"""\
# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The mpv build the Windows release bundles: MSYS2's UCRT64 mpv {mpv}
# and the libraries mpv.exe loads, pinned by SHA-256 together with their
# source packages; unchanged, except libdvdread and FFmpeg, rebuilt
# without libdvdcss and librtmp (docs/release.md). Written by
# packaging/windows/update-mpv-lock.py; do not edit by hand.
#
#   mirror  <base URL>
#   pkg     <binary package> <sha256> <source package> <sha256>
#   file    <binary package> <file in it to bundle>
#   rebuild <binary package> <file> <script>   (the file is built from the
#           package's source package by packaging/windows/<script> instead)
#   sysroot <binary package> <sha256> <source package> <sha256>
#           (a package the rebuilds compile against; not bundled)
#   system  <DLL>   (a Windows DLL the bundle may import)
#   toolchain <URL> <sha256>   (the compiler for the rebuilds)
#   licence <binary package> <source package> <archive in it> <licence file in that>
#           (for a package that ships no licence file of its own; a git
#           source is named git:<bare repository>@<commit>)
mirror {MIRROR}
toolchain {TOOLCHAIN[0]} {TOOLCHAIN[1]}
"""
    args.out.write_text(header + "\n".join(lines) + "\n")
    print(f"{args.out}: mpv {mpv}, {len(used)} packages, {sum(map(len, used.values()))} files")


if __name__ == "__main__":
    main()
