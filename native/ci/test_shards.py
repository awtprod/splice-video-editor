#!/usr/bin/env python3
"""Runs one shard of the native tests, and checks that the shards together are all of them.

  test_shards.py run SHARD      cargo test for what ci/test-shards.txt gives that shard
  test_shards.py list SHARD     the names of its tests (cargo test -- --list)
  test_shards.py check          every crate and test file is in exactly one shard, and the
                                workflow's test jobs run every shard
  test_shards.py --self-test    check the checker on made-up workspaces
"""

import json
import re
import subprocess
import sys
from pathlib import Path

NATIVE = Path(__file__).resolve().parent.parent
SHARDS = NATIVE / "ci" / "test-shards.txt"
WORKFLOW = NATIVE.parent / ".github" / "workflows" / "native.yml"
JOBS = ("linux-tests", "windows-tests")
UNIT = "unit"


def read(text):
    """The shards: {shard: [(crate, None for all of it or a list of its parts)]}."""
    shards, shard = {}, None
    for line in text.splitlines():
        line = line.split("#")[0].strip()
        if not line:
            continue
        if m := re.fullmatch(r"\[([\w-]+)\]", line):
            shard = shards.setdefault(m[1], [])
            continue
        if shard is None:
            sys.exit(f"{SHARDS.name}: {line!r} is before the first [shard]")
        crate, colon, parts = line.partition(":")
        if colon:
            shard.append((crate.strip(), parts.split()))
        else:
            shard += [(c, None) for c in line.split()]
    return shards


def workspace():
    """{crate: (its test targets, the files in its tests/, whether an example is a test)}, and the
    folders with a crate that is no member."""
    out = subprocess.run(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
        cwd=NATIVE, stdout=subprocess.PIPE, check=True,
    ).stdout
    crates = {}
    for p in json.loads(out)["packages"]:
        folder = Path(p["manifest_path"]).parent
        targets = [t for t in p["targets"] if t["test"]]
        crates[p["name"]] = (
            {t["name"] for t in targets if "test" in t["kind"]},
            {f.stem for f in folder.glob("tests/*.rs")} | {f.parent.name for f in folder.glob("tests/*/main.rs")},
            any("example" in t["kind"] for t in targets),
        )
    strangers = {f.parent.name for f in NATIVE.glob("*/Cargo.toml")} - set(crates)
    return crates, strangers


def problems(shards, crates, strangers, workflow):
    found = [f"{name} is not a member of the workspace: none of its tests run" for name in sorted(strangers)]
    seen = {}
    for shard, entries in shards.items():
        for crate, parts in entries:
            if crate not in crates:
                found.append(f"[{shard}] names {crate}, which is no crate of the workspace")
                continue
            tests, _, _ = crates[crate]
            for part in [UNIT, *sorted(tests)] if parts is None else parts:
                if part != UNIT and part not in tests:
                    found.append(f"[{shard}] names {crate}/{part}, which is no test file")
                seen.setdefault((crate, part), []).append(shard)
    for crate, (tests, files, examples) in sorted(crates.items()):
        for part in [UNIT, *sorted(tests)]:
            where = seen.get((crate, part), [])
            if not where:
                found.append(f"{crate}/{part} is in no shard: it would not run (add it to ci/{SHARDS.name})")
            elif len(where) > 1:
                found.append(f"{crate}/{part} is in {len(where)} shards: {', '.join(where)}")
        for f in sorted(files - tests):
            found.append(f"{crate}/tests/{f} is a file Cargo runs no tests of")
        split = any(c == crate and parts is not None for entries in shards.values() for c, parts in entries)
        if examples and split:
            found.append(f"{crate} has an example that is a test, which a crate split over shards does not run")
    for job in JOBS:
        block = re.search(rf"(?ms)^  {job}:\n(.*?)(?=^  [\w-]+:\n|\Z)", workflow)
        row = block and re.search(r"(?m)^ +shard: \[([^\]]*)\]$", block[1])
        runs = {s.strip() for s in row[1].split(",")} if row else set()
        if runs != set(shards):
            found.append(f"the workflow's {job} runs the shards {sorted(runs)}, not {sorted(shards)}")
    return found


def commands(entries):
    """The cargo test commands of a shard (what comes before `--`)."""
    whole = [a for crate, parts in entries if parts is None for a in ("-p", crate)]
    out = [whole] if whole else []
    split = {}
    for crate, parts in entries:
        if parts is not None:
            split.setdefault(crate, []).extend(parts)
    for crate, parts in split.items():
        tests = [a for part in parts if part != UNIT for a in ("--test", part)]
        unit = ["--lib", "--bins"] if UNIT in parts else []
        out.append(["-p", crate, *unit, *tests])
        if unit:
            # Cargo runs the documentation's examples only by themselves.
            out.append(["-p", crate, "--doc"])
    return out


def run(shard, *args):
    shards = read(SHARDS.read_text(encoding="utf-8"))
    if shard not in shards:
        sys.exit(f"no shard {shard!r} (there are {', '.join(shards)})")
    failed = 0
    for what in commands(shards[shard]):
        command = ["cargo", "test", "--locked", *what, "--", *args]
        print("$", " ".join(command), flush=True)
        failed |= subprocess.run(command, cwd=NATIVE).returncode != 0
    return int(failed)


def check():
    crates, strangers = workspace()
    shards = read(SHARDS.read_text(encoding="utf-8"))
    found = problems(shards, crates, strangers, WORKFLOW.read_text(encoding="utf-8"))
    for line in found:
        print(f"::error::{line}")
    if not found:
        tests = sum(len(t) for t, _, _ in crates.values())
        print(f"{len(crates)} crates with {tests} test files, each in one of {len(shards)} shards")
    return int(bool(found))


def self_test():
    crates = {"a": ({"x", "y"}, {"x", "y"}, False), "b": ({"z"}, {"z"}, True)}
    text = "[one]\na: unit x  # note\n[two]\na: y\nb\n"
    flow = "jobs:\n" + "".join(f"  {j}:\n    matrix:\n        shard: [one, two]\n    steps:\n" for j in JOBS)

    def said(shards=text, crates=crates, strangers=(), flow=flow):
        return problems(read(shards), crates, set(strangers), flow)

    assert said() == [], said()
    cases = {
        "a new test file": (dict(crates={**crates, "a": ({"x", "y", "w"}, {"x", "y", "w"}, False)}), "a/w is in no"),
        "a new crate": (dict(crates={**crates, "c": (set(), set(), False)}), "c/unit is in no"),
        "a crate outside the workspace": (dict(strangers=["d"]), "d is not a member"),
        "a test file turned off": (dict(crates={**crates, "a": ({"x", "y"}, {"x", "y", "w"}, False)}), "a/tests/w"),
        "a test file taken out": (dict(shards=text.replace("a: y\n", "")), "a/y is in no"),
        "the unit tests taken out": (dict(shards=text.replace("unit ", "")), "a/unit is in no"),
        "a test file in two shards": (dict(shards=text.replace("unit x", "unit x y")), "a/y is in 2"),
        "a misspelt test file": (dict(shards=text.replace("a: y", "a: y yy")), "names a/yy"),
        "a crate that is gone": (dict(shards=text + "c\n"), "names c"),
        "an example in a split crate": (dict(shards=text.replace("b\n", "b: unit z\n")), "b has an example"),
        "a shard no job runs": (dict(flow=flow.replace("one, two", "one", 1)), f"{JOBS[0]} runs"),
        "a job that is gone": (dict(flow=flow.replace(f"  {JOBS[1]}:", "  other:")), f"{JOBS[1]} runs"),
    }
    for name, (change, want) in cases.items():
        got = said(**change)
        assert len(got) == 1 and want in got[0], (name, got)
    assert commands(read(text)["one"]) == [["-p", "a", "--lib", "--bins", "--test", "x"], ["-p", "a", "--doc"]]
    assert commands(read(text)["two"]) == [["-p", "b"], ["-p", "a", "--test", "y"]]
    print(f"self-test passed: {len(cases)} faults found")
    return 0


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["run", shard]:
            sys.exit(run(shard, "--nocapture"))
        case ["list", shard]:
            sys.exit(run(shard, "--list"))
        case ["check"]:
            sys.exit(check())
        case ["--self-test"]:
            sys.exit(self_test())
    sys.exit(__doc__)
