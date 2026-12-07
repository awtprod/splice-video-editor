"""Fails when cargo-about's accepted licences (about.toml) and cargo-deny's allow list (deny.toml)
drift apart: the notices must be generated under exactly the policy CI enforces.

    python3 native/packaging/licenses/check_allowlist.py
"""

import sys
import tomllib
from pathlib import Path

NATIVE = Path(__file__).resolve().parents[2]


def main() -> int:
    deny = tomllib.loads((NATIVE / "deny.toml").read_text())["licenses"]
    about = tomllib.loads((Path(__file__).with_name("about.toml")).read_text())
    problems = []
    if sorted(deny["allow"]) != sorted(about["accepted"]):
        problems.append(f"allow lists differ: deny.toml {sorted(deny['allow'])} vs about.toml {sorted(about['accepted'])}")
    deny_exc = {e["crate"]: sorted(e["allow"]) for e in deny.get("exceptions", [])}
    about_exc = {k: sorted(v["accepted"]) for k, v in about.items() if isinstance(v, dict) and "accepted" in v}
    if deny_exc != about_exc:
        problems.append(f"per-crate exceptions differ: deny.toml {deny_exc} vs about.toml {about_exc}")
    banned = [lic for lic in about["accepted"] + sum(about_exc.values(), []) if "GPL" in lic or lic.startswith("MPL")]
    if banned:
        problems.append(f"copyleft licence accepted: {banned}")
    for p in problems:
        print("check_allowlist:", p, file=sys.stderr)
    if not problems:
        print("check_allowlist: about.toml matches deny.toml")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
