#!/usr/bin/env python3
"""The product only shrinks: code lines (no blank lines, comments, tests or generated files) of each crate and each top directory of the C, against scripts/check/rust-loc.d.

  scripts/check/rust-loc.py [--base REV]          the gate, then the totals and their difference to REV
  scripts/check/rust-loc.py --update              lower the rows that are over 200 lines too high; a row rises only for code that lines removed elsewhere pay for: any lines for Rust, only C for C
  scripts/check/rust-loc.py --raise UNIT "why"    raise one row; the reason stays in its file
  scripts/check/rust-loc.py --selftest

A row is one file: the number of lines, then one line "+LINES<tab>reason" for each raise."""
import argparse
from collections import Counter
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROWS, SLACK = "scripts/check/rust-loc.d", 200
SOURCE = re.compile(r"\.(rs|c|h|inc)$")
TEST = re.compile(r"(^|/)(tests?|benches|fuzz)/|_tests?\.(rs|c)$|/tests?\.rs$")
GENERATED = re.compile(r"^include/core/bounds/(gen|resources(/\w+)?)\.h$|/(choices_gen|bounds_eval)\.h$|^rust/crates/sift-(pg-sys|vulkan)/bindings/")
C_ROOTS = ("postgres", "include", "sqlite", "mariadb")
UNIT = re.compile(rf"^rust/crates/([^/]+)/|^((?:{'|'.join(C_ROOTS)})(?!/(?:bench|tools)/)(?:/[^/]+(?=/))?)/")
COMMENT = re.compile(rb"^[ \t]*/\*(?:[^*]|\*(?!/))*\*/[ \t]*$", re.M)
CODE = re.compile(rb"^[ \t]*(?!//)\S", re.M)
WHY = ("More code than the rows allow: delete the path it replaces, in the same commit. Only a bug fix, a new feature, sift-pg-sys, sift-pg-base or code moved from another crate\n"
       'may raise a row: scripts/check/rust-loc.py --raise UNIT "why". Rust needs no raise when at least as many lines go elsewhere,\n'
       "C or Rust; C needs none only when as many lines of C go.")
LOWER = "Fewer lines: record them in this commit with scripts/check/rust-loc.py --update"


def git(root, *args, **kw):
    return subprocess.run(["git", "-C", str(root), *args], capture_output=True, check=True, **kw).stdout


def sources(root, rev):
    if rev is None:
        for path in git(root, "ls-files", "-co", "--exclude-standard", "-z").decode().split("\0"):
            if SOURCE.search(path) and (Path(root) / path).is_file():
                yield path, (Path(root) / path).read_bytes()
        return
    rows = [r.split("\t") for r in git(root, "ls-tree", "-r", "-z", rev).decode().split("\0") if SOURCE.search(r)]
    out, pos = git(root, "cat-file", "--batch", input="\n".join(meta.split()[2] for meta, _ in rows).encode()), 0
    for _, path in rows:
        start = out.index(b"\n", pos) + 1
        pos = start + int(out[pos:start].split()[2]) + 1
        yield path, out[start:pos - 1]


def count(root, rev=None):
    """code lines of each unit, and of all tests"""
    units, tests = Counter(), 0
    for path, text in sources(root, rev):
        unit = UNIT.match(path)
        if GENERATED.search(path) or not (unit or TEST.search(path)):
            continue
        lines = len(CODE.findall(COMMENT.sub(b"", text) if b"/*" in text else text))
        if TEST.search(path):
            tests += lines
        else:
            units[unit[1] or unit[2]] += lines
    return units, tests


def is_c(unit): return unit.split("/")[0] in C_ROOTS
def total(units, c): return sum(n for u, n in units.items() if is_c(u) == c)
def paid(unit, units, rows): return sum(total(units, c) - total(rows, c) for c in ({True} if is_c(unit) else {True, False})) <= 0
def row(root, unit): return Path(root) / ROWS / (unit.replace("/", ".") + ".tsv")
def read_rows(root): return Counter({p.stem.replace(".", "/"): int(p.read_text().split("\n")[0]) for p in (Path(root) / ROWS).glob("*.tsv")})


def write(root, unit, lines, reason=""):
    path = row(root, unit)
    path.parent.mkdir(parents=True, exist_ok=True)
    kept = path.read_text().splitlines()[1:] if path.exists() else []
    path.write_text("\n".join([str(lines), *kept, *([reason] if reason else [])]) + "\n")


def faults(units, rows):
    for unit in sorted(units.keys() | rows.keys()):
        now, was = units[unit], rows[unit]
        if now > was and not paid(unit, units, rows):
            yield f"{unit}: {now:,} code lines, {now - was:,} more than its row"
        elif was - now > SLACK or was and not now:
            yield f"{unit}: {now:,} code lines, {was - now:,} fewer than its row"


def update(root, units, rows):
    """only the rows over SLACK, so that commits seldom share a row; when removed lines pay for a rise, all of them, so that they pay once"""
    risen = {u for u in units if units[u] > rows[u] and paid(u, units, rows)}
    for unit in risen | {u for u in rows if rows[u] - units[u] > (0 if risen else SLACK) or not units[u]}:
        if units[unit]:
            write(root, unit, units[unit])
        else:
            row(root, unit).unlink()


def summary(now, base, name):
    parts = [("Rust product", lambda u, t: total(u, False)), ("C product", lambda u, t: total(u, True)), ("tests", lambda u, t: t)]
    return "code lines: " + ", ".join(f"{label} {f(*now):,}" + (f" ({f(*now) - f(*base):+,})" if base else "") for label, f in parts) + (f", compared with {name[:10]}" if base else "")


def selftest():
    with tempfile.TemporaryDirectory(dir="/dev/shm" if os.path.isdir("/dev/shm") else None) as root:
        def put(path, text):
            (Path(root) / path).parent.mkdir(parents=True, exist_ok=True)
            (Path(root) / path).write_text(text)
        def check(): return [f.split(":")[0] for f in faults(count(root)[0], read_rows(root))]
        git(root, "init", "-q")
        a, b = "rust/crates/a/src/lib.rs", "rust/crates/b/src/lib.rs"
        put(a, "// note\n\n/* one\n   two */\n    *p = 1;\n" + "x();\n" * 999)
        put(b, "y();\n")
        put("rust/crates/a/tests/t.rs", "t();\n" * 7)
        put("rust/crates/sift-pg-sys/bindings/pg18.rs", "z();\n" * 9)
        put("postgres/x.c", "/* a */ int v;\n// b\n")
        put("postgres/am/y.c", "int w;\n")
        put("sqlite/v.c", "int v;\n")
        put("sqlite/host/h.c", "int h;\n" * 2)
        for skipped in ("sqlite/bench/b.c", "mariadb/tools/t.c"):
            put(skipped, "int s;\n")
        units, tests = count(root)
        assert units == {"a": 1000, "b": 1, "postgres": 1, "postgres/am": 1, "sqlite": 1, "sqlite/host": 2} and tests == 7, (units, tests)
        git(root, "add", ".")
        assert count(root, git(root, "write-tree").decode().strip()) == (units, tests)
        for unit in units:
            write(root, unit, units[unit])
        assert check() == []
        put(b, "y();\n" * 2)
        assert check() == ["b"], "new code passes"
        update(root, count(root)[0], read_rows(root))
        assert check() == ["b"], "--update raised a row"
        put(a, "x();\n" * 900)
        assert check() == [], "moved code needs a raise"
        put(a, "x();\n" * 700)
        assert check() == ["a"], "a large drop is not recorded"
        update(root, count(root)[0], read_rows(root))
        assert read_rows(root)["a"] == 700 and read_rows(root)["b"] == 2
        write(root, "a", 1000)
        put(b, "y();\n" * 250)
        update(root, count(root)[0], read_rows(root))
        assert check() == [] and read_rows(root)["a"] == 700 and read_rows(root)["b"] == 250
        put("postgres/am/y.c", "int w;\n" * 2)
        assert check() == ["postgres/am"], "Rust pays for C"
        raise_row(root, "postgres/am", "fix a crash")
        assert check() == [] and row(root, "postgres/am").read_text() == "2\n+1\tfix a crash\n"
        put(a, "x();\n" * 650)
        update(root, count(root)[0], read_rows(root))
        assert read_rows(root)["a"] == 700, "a small drop is recorded"
        put(a, "x();\n" * 700)
        put("postgres/am/y.c", "")
        put(b, "y();\n" * 252)
        assert check() == ["postgres/am"], "C does not pay for Rust"
        update(root, count(root)[0], read_rows(root))
        assert check() == [] and read_rows(root)["b"] == 252
        put(b, "y();\n" * 253)
        assert check() == ["b"], "removed C pays twice"
        put("sqlite/host/h.c", "int h;\n")
        assert check() == [], "removed SQLite code does not pay for Rust"
        (Path(root) / b).unlink()
        assert check() == ["b"], "a deleted crate keeps its row"
        update(root, count(root)[0], read_rows(root))
        assert check() == [] and not row(root, "b").exists()
    print("rust-loc: selftest ok")


def raise_row(root, unit, reason):
    now, was = count(root)[0][unit], read_rows(root)[unit]
    if now <= was or not reason.strip():
        sys.exit(f"rust-loc: {unit} has {now:,} code lines and a row of {was:,}: a raise needs more lines and a reason")
    write(root, unit, now, f"+{now - was}\t{' '.join(reason.split())}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--base")
    parser.add_argument("--update", action="store_true")
    parser.add_argument("--raise", nargs=2, dest="lift", metavar=("UNIT", "REASON"))
    parser.add_argument("--selftest", action="store_true")
    args, root = parser.parse_args(), Path(__file__).resolve().parents[2]
    if args.selftest:
        return selftest()
    if args.lift:
        raise_row(root, *args.lift)
    now = count(root)
    if args.update:
        update(root, now[0], read_rows(root))
    found = list(faults(now[0], read_rows(root)))
    advice = [text for word, text in ((" more than", WHY), (" fewer than", LOWER)) if any(word in f for f in found)]
    print("\n".join([*found, *advice, summary(now, args.base and count(root, args.base), args.base)]))
    return bool(found)


if __name__ == "__main__":
    sys.exit(main())
