"""Prints Splice's version: native/Cargo.toml's [workspace.package] version, the single source
for the programs (CARGO_PKG_VERSION), the Windows installer and the Linux packages.

    python3 native/packaging/version.py            # 0.2.0-alpha.1
    python3 native/packaging/version.py --check-tag v0.2.0-alpha.1   # fails unless the tag matches
"""

import sys
import tomllib
from pathlib import Path

NATIVE = Path(__file__).resolve().parents[1]


def version() -> str:
    return tomllib.loads((NATIVE / "Cargo.toml").read_text())["workspace"]["package"]["version"]


def main(argv: list[str]) -> int:
    v = version()
    if len(argv) == 2 and argv[0] == "--check-tag":
        tag = argv[1].removeprefix("refs/tags/")
        if tag != f"v{v}":
            print(f"version: tag {tag} does not match the workspace version {v} (expected v{v})", file=sys.stderr)
            return 1
    print(v)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
