#!/usr/bin/env python3
"""Every public function of rust/crates/sift-pg-sys/src/pg ports a macro or inline function of PostgreSQL, and tests/macros.rs compares it with the C one.

    pg-ports.py             exit 1 and name the ports without a comparison
    pg-ports.py --selftest
"""
import re
import sys
from pathlib import Path

CRATE = Path(__file__).resolve().parents[2] / "rust/crates/sift-pg-sys"
FUNCTION = re.compile(r"((?:^ *(?:///|#\[)[^\n]*\n)*)^pub (?:const )?(?:unsafe )?fn (\w+)", re.M)
TABLE = re.compile(r"^(?!macro_rules)\w+! \{\n(.*?)^\}", re.M | re.S)
ENTRY = re.compile(r"^    (\w+)(?:, (\w+))?(?:<\w+>)?(?:\(|:| ->)", re.M)


def ports(source):
    found = {name for attributes, name in FUNCTION.findall(source) if "doc(hidden)" not in attributes}
    return found | {name for table in TABLE.findall(source) for pair in ENTRY.findall(table) for name in pair if name}


def uncompared(source, test):
    return sorted(name for name in ports(source) if not re.search(rf"\bc::{name}\b|\bc_{name}\b", test))


def selftest():
    source = "pub unsafe fn A(x: u8) {}\n#[doc(hidden)]\npub fn B() {}\nfn C() {}\nby_value! {\n    D, E: u8;\n}\nof_live! {\n    F(x: u8) -> u8 => x;\n}\n"
    assert uncompared(source, "c::A(1) c_D(2)") == ["E", "F"], uncompared(source, "c::A(1) c_D(2)")
    print("pg-ports: selftest ok")


if "--selftest" in sys.argv:
    sys.exit(selftest())
missing = uncompared("\n".join(p.read_text() for p in sorted((CRATE / "src/pg").glob("*.rs")) if p.stem != "selftest"), (CRATE / "tests/macros.rs").read_text())
for name in missing:
    print(f"pg-ports: {name} is not compared with C: add it to tests/macros.c and tests/macros.rs of sift-pg-sys, or call a function of the server instead of porting it")
sys.exit(bool(missing) or print("pg-ports: ok"))
