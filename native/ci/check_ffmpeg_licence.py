#!/usr/bin/env python3
"""Independent check that FFmpeg library files are one LGPL build without GPL or non-free parts.

This is the second guard beside splice-media's runtime check (tests/licence.rs). It does not
go through Splice's code: it reads the library files themselves. Every FFmpeg library embeds
"lib<name> license: <licence>" and its configure line, so the check is:

* each of the required libraries is present;
* each one's licence string equals "LGPL version 2.1 or later";
* no library contains "--enable-gpl", "--enable-version3" or "--enable-nonfree" (they only occur in the configure
  line);
* all libraries carry the same configure line (a mixed set from two builds fails).

Usage:
  check_ffmpeg_licence.py DIR_OR_FILE...            scan library files
  check_ffmpeg_licence.py --binary EXE [DIR...]     on Linux, scan the FFmpeg libraries EXE
                                                    actually resolves (ldd), plus any DIRs
  check_ffmpeg_licence.py --built DIR DIR...        on Linux, every program and test built in the
                                                    first DIR (target/debug, target/release)
                                                    resolves its FFmpeg inside the others
                                                    ($FFMPEG_DIR/lib), which are searched first;
                                                    programs an earlier build with another FFmpeg
                                                    left there are named and not judged, unless CI
                                                    is set: nothing is left there in a clean build
  check_ffmpeg_licence.py --self-test               check the checker on synthetic files

Exit status 0 when clean, 1 with a list of violations otherwise.
"""
import glob
import json
import os
import re
import subprocess
import sys
import tempfile

LIBS = ("avcodec", "avformat", "avutil", "swscale", "swresample")
OPTIONAL = ("avfilter", "avdevice", "postproc")
NAME = re.compile(r"^(?:lib)?(%s)(?:-splice)?(?:[-.][0-9][0-9.]*)?(?:\.so(?:\.[0-9]+)*|\.dll|\.dylib)$" % "|".join(LIBS + OPTIONAL))
CONFIG = re.compile(rb"--prefix=[^\x00]*")


def library_name(path):
    m = NAME.match(os.path.basename(path))
    return m.group(1) if m else None


def find_libraries(paths):
    found = {}
    for p in paths:
        if os.path.isdir(p):
            for root, _, files in os.walk(p):
                for f in sorted(files):
                    full = os.path.join(root, f)
                    if library_name(f) and not os.path.islink(full):
                        found.setdefault(os.path.realpath(full), library_name(f))
        elif library_name(p):
            found.setdefault(os.path.realpath(p), library_name(p))
    return found


def ldd_libraries(binary, env=None):
    out = subprocess.run(["ldd", binary], capture_output=True, text=True, check=True, env=env).stdout
    found = {}
    for line in out.splitlines():
        m = re.search(r"=>\s*(\S+)", line)
        if m and library_name(os.path.basename(m.group(1))):
            path = os.path.realpath(m.group(1))
            found[path] = library_name(os.path.basename(m.group(1)))
        elif "not found" in line and library_name(line.split()[0]):
            raise SystemExit(f"{binary}: {line.strip()}")
    return found


def built_programs(target):
    """The programs and tests under a Cargo profile folder: of those made from one main source
    (the first in the dependency file beside each), the newest, for older builds' stay there."""
    newest = {}
    for root, dirs, files in os.walk(target):
        dirs[:] = [d for d in dirs if d not in ("incremental", "tmp", "lib")]
        for f in files:
            path = os.path.join(root, f)
            if os.path.islink(path) or not os.access(path, os.X_OK) or re.search(r"\.(so|rlib|o)\b", f):
                continue
            with open(path, "rb") as h:
                if h.read(4) != b"\x7fELF":
                    continue
            name = path
            if os.path.exists(path + ".d"):
                with open(path + ".d", encoding="utf-8") as h:
                    source = h.readline().partition(": ")[2].split(" ")[0].strip()
                # A program and its own unit tests have one source: only the tests' has a hash.
                name = (source, bool(re.search(r"-[0-9a-f]{16}$", f)))
            if name not in newest or os.path.getmtime(path) > os.path.getmtime(newest[name]):
                newest[name] = path
    return sorted(newest.values())


def leftovers(target, inside):
    """Which programs under a Cargo profile folder an earlier build left there: made with a build of
    a dependency that is there no more, or with an ffmpeg-sys-next set up for another FFmpeg than
    the one in `inside`. By Cargo's own records (a unit's fingerprint, and those of what it was
    made with); a program without one is not among them, and so is judged."""
    units = {}
    records = os.path.join("build", "*", "*", "fingerprint", "*.json")
    # Built with --target (<target>/<triple>/debug), the build scripts and macros a program was made
    # with have theirs in <target>/debug.
    profile = os.path.abspath(target)
    host = os.path.join(os.path.dirname(os.path.dirname(profile)), os.path.basename(profile))
    for path in [p for d in (host, profile) for p in glob.glob(os.path.join(glob.escape(d), records))]:
        try:
            with open(path, encoding="utf-8") as h, open(path[:-len(".json")], encoding="utf-8") as own:
                key = int.from_bytes(bytes.fromhex(own.read().strip()), "little")
                units[key] = (os.path.dirname(os.path.dirname(path)), [d[-1] for d in json.load(h)["deps"]])
        except (OSError, ValueError, KeyError):
            continue
    old = {}

    def is_old(key):
        if key not in old:
            old[key] = False
            folder, deps = units.get(key, (None, []))
            old[key] = folder is None or other_ffmpeg(folder) or any([is_old(d) for d in deps])
        return old[key]

    def other_ffmpeg(folder):
        stdout = os.path.join(folder, "run", "stdout")
        if os.path.basename(os.path.dirname(folder)) != "ffmpeg-sys-next" or not os.path.exists(stdout):
            return False
        with open(stdout, encoding="utf-8", errors="replace") as h:
            named = re.findall(r"rustc-link-search=(?:native=)?(.+)", h.read())
        return not any(os.path.realpath(d.strip()) in inside for d in named)

    found = set()
    for key, (folder, _) in units.items():
        if is_old(key):
            for f in glob.glob(os.path.join(glob.escape(folder), "out", "*")):
                found.add((os.stat(f).st_dev, os.stat(f).st_ino))
    return found


def not_judged(programs, left, ci):
    """Those of `programs` among the leftovers `left`; in CI (`ci`), which builds in an empty folder,
    none: there the link itself went wrong."""
    return [p for p in programs if not ci and (os.stat(p).st_dev, os.stat(p).st_ino) in left]


def linked_outside(programs, inside):
    """What each program finds outside the folders `inside`, though they are searched first, and
    how many link FFmpeg."""
    inside = [os.path.realpath(d) for d in inside]
    env = dict(os.environ, LD_LIBRARY_PATH=os.pathsep.join(inside))
    violations, linked = [], 0
    for p in programs:
        found = ldd_libraries(p, env)
        linked += bool(found)
        violations += [f"{p}: {lib} from {path}" for path, lib in sorted(found.items())
                       if not any(path.startswith(d + os.sep) for d in inside)]
    return violations, linked


def check(found, required=LIBS):
    violations = []
    present = set(found.values())
    for lib in required:
        if lib not in present:
            violations.append(f"lib{lib} not found")
    configs = {}
    for path, lib in sorted(found.items()):
        data = open(path, "rb").read()
        m = re.search(rb"lib" + lib.encode() + rb" license: ([^\x00]*)", data)
        licence = m.group(1).decode(errors="replace") if m else None
        if licence is None:
            violations.append(f"{path}: no licence string")
        elif licence != "LGPL version 2.1 or later":
            violations.append(f"{path}: licensed {licence!r}")
        for flag in (b"--enable-gpl", b"--enable-version3", b"--enable-nonfree"):
            if flag in data:
                violations.append(f"{path}: configured with {flag.decode()}")
        c = CONFIG.search(data)
        if c is None:
            violations.append(f"{path}: missing configure line")
        configs[path] = c.group(0) if c else None
        print(f"{lib:12} {licence!r:32} {path}")
    distinct = {c for c in configs.values()}
    if len(distinct) > 1:
        violations.append("the libraries come from different builds (configure lines differ): "
                          + ", ".join(os.path.basename(p) for p in configs))
    return violations


def self_test():
    def lib(d, name, licence, config):
        with open(os.path.join(d, f"lib{name}.so.1"), "wb") as f:
            f.write(b"\x00junk\x00lib" + name.encode() + b" license: " + licence + b"\x00" + config + b"\x00")

    lgpl, gpl = b"LGPL version 2.1 or later", b"GPL version 2 or later"
    cfg = b"--prefix=/x --enable-shared"
    with tempfile.TemporaryDirectory() as d:
        for n in LIBS:
            lib(d, n, lgpl, cfg)
        assert check(find_libraries([d])) == [], "clean set"
        lib(d, "avformat", b"LGPL version 3 or later", cfg + b" --enable-version3")
        v = check(find_libraries([d]))
        assert any("licensed" in m for m in v) and any("--enable-version3" in m for m in v), v
        lib(d, "avformat", gpl, b"--prefix=/usr --enable-gpl --enable-shared")
        v = check(find_libraries([d]))
        assert any("licensed" in m for m in v) and any("--enable-gpl" in m for m in v), v
        assert any("different builds" in m for m in v), v
        lib(d, "avformat", lgpl, cfg + b" --enable-nonfree")
        assert any("--enable-nonfree" in m for m in check(find_libraries([d]))), "nonfree"
        os.remove(os.path.join(d, "libswscale.so.1"))
        lib(d, "avformat", lgpl, cfg)
        assert check(find_libraries([d])) == ["libswscale not found"], "missing library"
    with tempfile.TemporaryDirectory() as d:
        for at, (name, source) in enumerate([("a-0123456789abcdef", "a.rs"), ("a-0123456789abcde0", "a.rs"),
                                             ("a-0123456789abcde1", "b.rs"), ("a", "a.rs")]):
            path = os.path.join(d, name)
            with open(path, "wb") as f:
                f.write(b"\x7fELF")
            os.chmod(path, 0o755)
            os.utime(path, (at, at))
            with open(path + ".d", "w", encoding="utf-8") as f:
                f.write(f"{path}: {source} other.rs\n")
        if os.name == "posix":
            assert [os.path.basename(p) for p in built_programs(d)] == ["a", "a-0123456789abcde0", "a-0123456789abcde1"]
    with tempfile.TemporaryDirectory() as d:
        def unit(package, key, deps, lib_dir=None, profile="debug"):
            folder = os.path.join(d, profile, "build", package, str(key))
            for sub in ("fingerprint", "out", "run"):
                os.makedirs(os.path.join(folder, sub))
            with open(os.path.join(folder, "fingerprint", "u"), "w", encoding="utf-8") as f:
                f.write(key.to_bytes(8, "little").hex())
            with open(os.path.join(folder, "fingerprint", "u.json"), "w", encoding="utf-8") as f:
                json.dump({"deps": [[0, "dep", False, k] for k in deps]}, f)
            if lib_dir:
                with open(os.path.join(folder, "run", "stdout"), "w", encoding="utf-8") as f:
                    f.write(f"cargo:rustc-link-search=native={lib_dir}\n")
            program = os.path.join(folder, "out", "program")
            open(program, "w", encoding="utf-8").close()
            return os.stat(program).st_dev, os.stat(program).st_ino

        unit("ffmpeg-sys-next", 1, [], "/given/lib")
        others = unit("ffmpeg-sys-next", 2, [], "/usr/lib")
        unit("media", 3, [1])
        media = unit("media", 4, [2])
        unit("app", 5, [3])
        app, gone = unit("app", 6, [4]), unit("app", 7, [99])
        given = [os.path.realpath("/given/lib")]
        assert leftovers(os.path.join(d, "debug"), given) == {others, media, app, gone}
        both = [os.path.join(d, "debug", "build", "app", key, "out", "program") for key in ("5", "6")]
        assert not_judged(both, {others, media, app, gone}, None) == both[1:]
        assert not_judged(both, {others, media, app, gone}, "true") == []
        # Built for a named target, with a macro of the host's.
        unit("macro", 8, [])
        unit("ffmpeg-sys-next", 9, [8], "/given/lib", "triple/debug")
        unit("app", 10, [8, 9], None, "triple/debug")
        old = unit("app", 11, [8, 98], None, "triple/debug")
        assert leftovers(os.path.join(d, "triple", "debug"), given) & {old, unit("app", 12, [9], None, "triple/debug")} == {old}
        assert len(leftovers(os.path.join(d, "triple", "debug"), given) - {others, media, app, gone}) == 1
    for name, lib_ in [("avcodec-62.dll", "avcodec"), ("libavutil.so.60.26.103", "avutil"), ("swscale-9.dll", "swscale"),
                       ("libavformat.dylib", "avformat"), ("libavcodec.a", None), ("avcodec.lib", None)]:
        assert library_name(name) == lib_, name
    print("self-test passed")


def main(argv):
    if argv == ["--self-test"]:
        self_test()
        return 0
    if argv[:1] == ["--built"]:
        programs = built_programs(argv[1])
        # (`debug/splice` is a hard link to the one in the build folder.)
        old = not_judged(programs, leftovers(argv[1], [os.path.realpath(d) for d in argv[2:]]), os.environ.get("CI"))
        for p in linked_outside(old, argv[2:])[0]:
            print(f"left by an earlier build, not judged: {p}")
        violations, linked = linked_outside([p for p in programs if p not in old], argv[2:])
        for v in violations:
            print(f"VIOLATION: {v}", file=sys.stderr)
        print(f"{linked} programs link FFmpeg, {len(violations)} libraries from elsewhere")
        return 1 if violations or not linked else 0
    found = {}
    if argv[:1] == ["--binary"]:
        found.update(ldd_libraries(argv[1]))
        argv = argv[2:]
    found.update(find_libraries(argv))
    if not found:
        print("no FFmpeg libraries found", file=sys.stderr)
        return 1
    violations = check(found)
    for v in violations:
        print(f"VIOLATION: {v}", file=sys.stderr)
    return 1 if violations else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
