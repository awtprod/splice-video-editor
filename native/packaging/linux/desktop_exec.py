"""Splits a desktop entry's Exec value into arguments as the Desktop Entry Specification says
(string escapes, then quoted arguments, %% and field codes), independently of
desktop-integration.sh, so the smoke test can check and run what a launcher would.

    python3 desktop_exec.py ENTRY.desktop [FILE]    prints one argument per line (%f -> FILE)
"""

import sys


def unescape_string(v: str) -> str:
    out, i = [], 0
    while i < len(v):
        c = v[i]
        if c == "\\" and i + 1 < len(v):
            i += 1
            out.append({"s": " ", "n": "\n", "t": "\t", "r": "\r"}.get(v[i], v[i]))
        else:
            out.append(c)
        i += 1
    return "".join(out)


def split_exec(v: str, file: str | None) -> list[str]:
    v = unescape_string(v)
    args, cur, i, quoted, started = [], [], 0, False, False
    while i < len(v):
        c = v[i]
        if quoted:
            if c == "\\" and i + 1 < len(v) and v[i + 1] in '"`$\\':
                cur.append(v[i + 1])
                i += 1
            elif c == '"':
                quoted = False
            elif c == "%" and v[i + 1 : i + 2] == "%":
                cur.append("%")
                i += 1
            else:
                cur.append(c)
        elif c == '"':
            quoted, started = True, True
        elif c == " ":
            if started or cur:
                args.append("".join(cur))
            cur, started = [], False
        elif c == "%" and i + 1 < len(v):
            code = v[i + 1]
            i += 1
            if code == "%":
                cur.append("%")
            elif code in "fFuU" and file is not None:
                cur.append(file)
                started = True
        else:
            cur.append(c)
        i += 1
    if quoted:
        raise ValueError(f"unterminated quote in {v!r}")
    if started or cur:
        args.append("".join(cur))
    return args


def main() -> None:
    entry = sys.argv[1]
    file = sys.argv[2] if len(sys.argv) > 2 else None
    exec_value = next(l[5:] for l in open(entry, encoding="utf-8").read().splitlines() if l.startswith("Exec="))
    for a in split_exec(exec_value, file):
        print(a)


if __name__ == "__main__":
    main()
