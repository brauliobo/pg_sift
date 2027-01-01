#!/usr/bin/env python3
"""Calls of `held(x)` of sift-pg-base may only go down, per crate and in total. Each one is a relation or a snapshot from a struct field or a function that no type shows to be set, so the
query can fail there. Give the field or the result a type that is always set, or `Option<&T>`, and pass the reference on.

  scripts/check/rust-held.py                    the gate, against scripts/check/rust-held.baseline
  scripts/check/rust-held.py --update-baseline  lower the rows
  scripts/check/rust-held.py --selftest
"""

from collections import Counter
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rust_ratchet  # noqa: E402

BASELINE = "scripts/check/rust-held.baseline"
CALL = re.compile(r"(?m)^(?!\s*//).*?\bpg::held\(.*$")


def measure(root):
    counts = Counter()
    for path in root.glob("rust/crates/*/src/**/*.rs"):
        counts[path.relative_to(root).parts[2]] += sum(line.count("pg::held(") for line in CALL.findall(path.read_text(encoding="utf-8")))
    return +counts


def errors(root):
    path = root / BASELINE
    rows = rust_ratchet.read_rows(path) if path.is_file() else {rust_ratchet.TOTAL: (0,)}
    return [f"{e['file']}: {e['detail']}" for e in rust_ratchet.growth("held calls", measure(root), rows, 0, BASELINE)]


def selftest():
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        source = root / "rust/crates/demo/src/lib.rs"
        source.parent.mkdir(parents=True)
        (root / BASELINE).parent.mkdir(parents=True)
        source.write_text("fn a() { f(sift_pg_base::pg::held(x), sift_pg_base::pg::held(y)) }\n// pg::held(z)\n", encoding="utf-8")
        assert measure(root) == {"demo": 2}, measure(root)
        assert errors(root), "calls without a baseline fail"
        assert rust_ratchet.write_rows(root / BASELINE, "held calls", [measure(root)]) is None and not errors(root)
        source.write_text(source.read_text(encoding="utf-8") + "fn b() { g(sift_pg_base::pg::held(x)) }\n", encoding="utf-8")
        assert errors(root), "a new call fails"
        assert rust_ratchet.write_rows(root / BASELINE, "held calls", [measure(root)]), "an update does not raise a row"
    print("rust-held selftest: ok")


def main():
    if "--selftest" in sys.argv:
        return selftest()
    root = Path(__file__).resolve().parents[2]
    if "--update-baseline" in sys.argv:
        sys.exit(rust_ratchet.write_rows(root / BASELINE, "calls of pg::held per crate and in total: only lower. See rust-held.py.", [measure(root)]))
    if found := errors(root):
        print("\n".join(found))
        sys.exit("rust-held: a new held call. Use a type that is always set, or Option<&T>; do not raise the baseline.")
    print(f"rust-held: ok, {sum(measure(root).values())} calls")


if __name__ == "__main__":
    main()
