"""Writes msys2-packages.lock: every MSYS2 package the Windows SDK build installs on top of the
pinned MSYS2 base (setup-msys2's installer release, checked by SHA-256 in that action), with
its exact file name, SHA-256 and URL, so the build never installs from the rolling repositories.

    python3 native/ffmpeg/msys2-lock.py BASE_PACKAGES.txt MSYS.db UCRT64.db > native/ffmpeg/msys2-packages.lock

BASE_PACKAGES.txt is the installer release's `msys2-base-x86_64-<date>.packages.txt`; the two
databases are repo.msys2.org's msys/x86_64/msys.db and mingw/ucrt64/ucrt64.db (read with the
`zstd` command). The closure is resolved from the packages action.yml asks for; packages already
in the base are not repeated. pacman -U checks the dependencies again when installing.
"""

import io
import re
import subprocess
import sys
import tarfile

WANTED = {
    "msys": ["base-devel", "gnupg", "curl", "diffutils"],
    "ucrt64": [
        "mingw-w64-ucrt-x86_64-gcc",
        "mingw-w64-ucrt-x86_64-meson",
        "mingw-w64-ucrt-x86_64-cmake",
        "mingw-w64-ucrt-x86_64-nasm",
        "mingw-w64-ucrt-x86_64-pkgconf",
    ],
}
URL = {"msys": "https://repo.msys2.org/msys/x86_64/", "ucrt64": "https://repo.msys2.org/mingw/ucrt64/"}


def read_db(path):
    raw = subprocess.run(["zstd", "-dc", path], check=True, capture_output=True).stdout
    pkgs = {}
    with tarfile.open(fileobj=io.BytesIO(raw)) as t:
        for m in t.getmembers():
            if not m.name.endswith("/desc"):
                continue
            fields, key = {}, None
            for line in t.extractfile(m).read().decode().splitlines():
                if line.startswith("%") and line.endswith("%"):
                    key = line[1:-1]
                    fields[key] = []
                elif line and key:
                    fields[key].append(line)
            pkgs[fields["NAME"][0]] = fields
    return pkgs


def name_of(spec):
    return re.split(r"[<>=]", spec, maxsplit=1)[0]


def main(base_txt, msys_db, ucrt_db):
    base = dict(line.split()[:2] for line in open(base_txt) if line.strip())
    dbs = {"msys": read_db(msys_db), "ucrt64": read_db(ucrt_db)}
    provides = {}
    for repo, pkgs in dbs.items():
        for name, f in pkgs.items():
            provides.setdefault(name, (repo, name))
            for p in f.get("PROVIDES", []):
                provides.setdefault(name_of(p), (repo, name))
    chosen, queue = {}, [(repo, n) for repo, names in WANTED.items() for n in names]
    while queue:
        _, spec = queue.pop()
        n = name_of(spec)
        if n in base or n in chosen:
            continue
        if n not in provides:
            sys.exit(f"msys2-lock: nothing provides {spec}")
        repo, pkg = provides[n]
        if pkg in base or pkg in chosen:
            continue
        f = dbs[repo][pkg]
        chosen[pkg] = (repo, f)
        queue += [(repo, d) for d in f.get("DEPENDS", [])]
    print("# MSYS2 packages for the Windows FFmpeg SDK build: native/ffmpeg/msys2-lock.py wrote this.")
    print(f"# Base: the packages of {base_txt.rsplit('/', 1)[-1]} (setup-msys2's pinned installer).")
    print("# repo filename sha256 url")
    for pkg in sorted(chosen):
        repo, f = chosen[pkg]
        fn, sha = f["FILENAME"][0], f["SHA256SUM"][0]
        print(f"{repo} {fn} {sha} {URL[repo]}{fn}")


if __name__ == "__main__":
    main(*sys.argv[1:])
