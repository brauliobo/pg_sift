#!/usr/bin/env python3
"""Fail when one constant has several values: a copy of a constant that drifted from its owner.

Compares the integer, float, byte-string and array constants of rust/crates/*/src, function-local ones too, the
discriminants of Rust enums, and the #defines and enumerators of postgres/ and include/:

  same-name    one name, different values (Rust constants, or the variants of enums of one name)
  mirror       NAME beside SIFT_NAME, in Rust or C, with another value (a PG_ prefix is dropped)
  short-name   a name of three or more words that ends a longer SIFT_ name (FLAG_X_INFO, SIFT_META_FLAG_X_INFO) and
               has none of the values of the longer names

A name of one word (SLOTS, VERSION) is left alone: it says nothing about what it copies.
ALLOW pins the exact values of names that mean different things in different modules: another value still fails.

Usage: rust-const-dup.py [--selftest]
"""

import argparse
import ast
import importlib.util
import operator
import re
import sys
import tempfile
from bisect import bisect_right
from collections import defaultdict
from pathlib import Path

sys.path[:0] = [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parents[2] / "bench/steps")]
import tmpfs  # noqa: E402,F401  (tempfile on tmpfs)

SPEC = importlib.util.spec_from_file_location("rust_abi", Path(__file__).with_name("rust-abi.py"))
abi = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(abi)

FIX = "import the owning constant (sift-abi or the abi_consts of its crate) and delete the copy"
ALLOW = {name: (values, reason) for reason, names in {
    "names local to one function or test": {
        "KEY_SHARED": (5908722711110090755, 357863276882),
        "WORK_BYTES": (1048576, 4194304),
    },
    "node, range table and join codes of one leaf, not of PostgreSQL": {
        "JT_SEMI": (4, 1),
        "NT_CONST": (2, 4),
        "NT_NULLTEST": (7, 11),
        "NT_VAR": (1, 3),
        "RTE_CTE": (6, 5),
        "RTE_GROUP": (9, 6, -1),
        "RTE_KIND_SUBQUERY": (1, 2),
        "RTE_VALUES": (5, 4),
        "TAG_CONST": (2, 4),
        "TAG_LIST": (38, 16),
        "TAG_NULL": (2, 0),
        "TAG_NULLTEST": (7, 11),
        "TAG_SETOP": (6, 9),
        "TAG_STRING": (32, 40),
        "TAG_VAR": (1, 3),
    },
    "states and codes of separate protocols": {
        "CELL_NULL": (0, 1),
        "CELL_VALUE": (1, 0),
        "CMP_GT": (5, 4),
        "CMP_LT": (1, 2),
        "ERR_INVALID_PARAM": (2, 4, 8),
        "EXC_CLS_SHORT_STR": (2048, 4),
        "EXC_CLS_WIDE_BLOB": (1024, 2),
        "GUC_UNIT_MB": (67108864, 2),
        "PHASE_SCAN": (2, 1),
        "PHASE_WRITE": (5, 2),
        "STR_NULL": (4294967295, 3),
        "XID_COMMITTED": (1, 2),
    },
    "the operators of a projection sort, not those of an aggregate filter": {
        "SPO_EQ": (0, 2),
        "SPO_GE": (5, 3),
        "SPO_LE": (3, 1),
        "SPO_LT": (2, 0),
        "SPO_NE": (1, 5),
    },
    "Format 1 beside Format 2, or a part flag beside a meta page flag": {
        "DV_BITMAP": (1, 2),
        "F21_COPART_HYBRID": (4, 4096),
        "F21_DYN_JSONB": (2, 1024),
        "FORMAT_MAJOR": (1, 2),
    },
    "layouts of different records": {
        "MAX_XID_OFF": (24, 32),
        "MIN_XID_OFF": (16, 24),
        "DICT_BLOCK": (32, 64),
        "DIR_HDR_SIZE": (48, 32),
        "FRAME_ROWS": (1, 256),
        "META_READS": (3, 624),
        "META_SIZE": (704, 432),
        "OPAQUE_GEN_OFF": (8, 8184),
        "PAGE_OPAQUE_SIZE": (16, 32),
        "REC_HDR_SIZE": (8, 32),
    },
    "limits and costs of separate engines": {
        "DIST_MIN_BUDGET": (32768, 8192),
        "DIST_MIN_CAP": (256, 64),
        "DIST_NO_PART": (4294967295, 18446744073709551615),
        "GPU_LOCAL_BATCH_BYTES": (16777216, 134217728),
        "HYB_TABLE_ROW": (0.2, 0.01),
        "MAX_COLS": (256, 1024),
        "MAX_DEPTH": (64, 1024),
        "MAX_GROUPS": (256, 64),
        "MORSEL_MAX": (16, 8),
        "OPEN_OPS": (40000.0, 7000.0),
        "PAR_MIN_GAIN": (0.15, 0.78),
        "SPILL_PARTS": (256, 16),
        "SPILL_STAGE_BYTES": (32768, 8192),
    },
}.items() for name, values in names.items()}

CONST_RE = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Z][A-Z0-9_]*)\s*:\s*"
                      r"([^=;\[]+|&?(?:'static )?\[[^\]]*\])\s*=\s*((?:[^;\[]|\[[^\]]*\])+);")
ENUM_RE = re.compile(r"\benum\s+(\w+)\s*\{")
IMPL_RE = re.compile(r"\bimpl(?:<[^>]*>)?\s+(?:[\w:<>]+\s+for\s+)?(?:\w+::)*(\w+)(?:<[^>]*>)?\s*\{")
SQLSTATE_RE = re.compile(r'\b\w*(?:sqlstate|errcode)\(\s*\*?b"([0-9A-Z]{5})"\s*\)')
BYTES_RE = re.compile(r'[*&]?\s*b?"((?:\\.|[^"\\])*)"', re.S)
ARRAY_RE = re.compile(r"&?\s*\[(.*)\]", re.S)
ELEMENT_RE = re.compile(r"&?(?:'static )?\[\s*(\w+)")
PREFIX_RE = re.compile(r"^(?:SIFT_|PG_)")
C_CAST_RE = re.compile(r"\(\s*(?:const\s+)?(?:unsigned|signed|int|long|char|short|double|float|bool|u?int(?:8|16|32|64)(?:_t)?|"
                       r"size_t|Size|Datum|Oid|BlockNumber|TransactionId|Cost|Sift\w+)(?:\s+(?:int|long|char))*\s*\)")
C_DEFINE_RE = re.compile(r"^[ \t]*#[ \t]*define[ \t]+([A-Z][A-Z0-9_]*)[ \t]+(\S.*)$", re.M)
C_ENUM_RE = re.compile(r"\benum\b(?:\s+\w+)?\s*\{([^{}]*)\}")
C_OPS = {ast.Add: operator.add, ast.Sub: operator.sub, ast.Mult: operator.mul, ast.FloorDiv: operator.floordiv,
         ast.Div: operator.truediv, ast.LShift: operator.lshift, ast.RShift: operator.rshift, ast.BitOr: operator.or_,
         ast.BitAnd: operator.and_, ast.BitXor: operator.xor, ast.USub: operator.neg, ast.Invert: operator.invert,
         ast.UAdd: operator.pos}


def sqlstate(code):
    return sum(((ord(ch) - ord("0")) & 0x3F) << (6 * i) for i, ch in enumerate(code))


def plain(expr):
    expr = SQLSTATE_RE.sub(lambda m: str(sqlstate(m.group(1))), re.sub(r"\s+", " ", expr.strip()))
    return re.sub(r"b'([^'\\])'", lambda m: str(ord(m.group(1))), expr)


def rust_files(root):
    for path in sorted((root / "rust/crates").glob("*/src/**/*.rs")):
        yield path.relative_to(root).as_posix(), abi.strip_rs(path.read_text(encoding="utf-8"))


def scan_rust(root):
    """[(place, qualified name, value)] of every constant and discriminant that has a value."""
    consts, aliases, enums, variants = [], [], [], []
    for rel, text in rust_files(root):
        crate, newlines = rel.split("/")[2], [m.start() for m in re.finditer("\n", text)]
        line = lambda pos: bisect_right(newlines, pos) + 1
        impls = [(m.end() - 1, abi.find_balanced(text, m.end() - 1), m.group(1)) for m in IMPL_RE.finditer(text)]
        for m in CONST_RE.finditer(text):
            owner = next((name for start, end, name in impls if start < m.start() < end), None)
            kind = m.group(2).strip()
            kind = kind.split("::")[-1] if re.fullmatch(r"[\w:]+", kind) else kind
            consts.append((rel, crate, line(m.start(1)), owner, m.group(1), kind, plain(m.group(3)), []))
        aliases += [(crate, rel, m.group(1), m.group(2).strip()) for m in abi.RS_TYPE_ALIAS_RE.finditer(text)]
        enums += [(crate, rel, m.group(2), m.group(1)) for m in abi.RS_ENUM_RE.finditer(text)]
        for m in ENUM_RE.finditer(text):
            body = re.sub(r"#\[[^\]]*\]", "", text[m.end():abi.find_balanced(text, m.end() - 1)])
            if "=" in body:
                variants.append((rel, crate, line(m.start()), m.group(1), abi.split_top(body)))
    values, _, lookup, layout, _ = abi.resolve_all_rust(consts, aliases, [], enums)
    found = []
    for i, (rel, crate, at, owner, name, kind, expr, _) in enumerate(consts):
        value = values.get(i)
        if value is None and (m := BYTES_RE.fullmatch(expr)):
            value = m.group(1).removesuffix("\\0")
        elif value is None and (m := ARRAY_RE.fullmatch(expr)) and (e := ELEMENT_RE.match(kind)):
            items = [abi.eval_rust_expr(x, e.group(1), lookup(crate, rel), layout(crate, rel)) for x in abi.split_top(m.group(1))]
            value = None if None in items or ";" in m.group(1) else tuple(items)
        if value is not None:
            found.append((f"{rel}:{at}", f"{owner}::{name}" if owner else name, value))
    for rel, crate, at, enum, items in variants:
        value = -1
        for item in items:
            name, _, expr = item.partition("=")
            value = abi.eval_rust_expr(plain(expr), "i64", lookup(crate, rel), layout(crate, rel)) if expr else value + 1
            if value is None:
                break
            found.append((f"{rel}:{at}", f"{enum}::{name.strip()}", value))
    return found


def c_text(expr):
    expr = re.sub(r"'(\\?[^']+)'", lambda m: str(ord(m.group(1).encode().decode("unicode_escape"))), expr)
    expr = C_CAST_RE.sub("", re.sub(r"\bU?INT\d+(?:CONST|_C)\s*\(", "(", expr))
    expr = re.sub(r"\b(0[xX][0-9a-fA-F]+|\d+)[uUlL]+\b", r"\1", expr)
    return expr if re.search(r"\d\.\d", expr) else expr.replace("/", "//")


def scan_c(root):
    macros, bodies, values = {}, [], {}
    for path in sorted(p for base in ("include", "postgres") for p in (root / base).rglob("*.[ch]")):
        text = abi.strip_c(re.sub(r"\\\n", " ", path.read_text(encoding="utf-8")))
        rel = path.relative_to(root).as_posix()
        macros.update({m.group(1): (rel, m.group(2)) for m in C_DEFINE_RE.finditer(text)})
        bodies += [(rel, re.sub(r"(?m)^\s*#.*$", "", m.group(1))) for m in C_ENUM_RE.finditer(text)]

    def walk(node, depth):
        if isinstance(node, ast.Constant) and isinstance(node.value, (int, float, str)):
            return node.value
        if isinstance(node, ast.Name):
            return look(node.id, depth + 1)
        args = [walk(x, depth) for x in ((node.operand,) if isinstance(node, ast.UnaryOp) else
                                         (node.left, node.right) if isinstance(node, ast.BinOp) else ())]
        if not args or any(a is None or isinstance(a, str) for a in args) or type(node.op) not in C_OPS:
            return None
        try:
            return C_OPS[type(node.op)](*args)
        except (ArithmeticError, TypeError, ValueError):
            return None

    def evaluate(expr, depth=0):
        try:
            return walk(ast.parse(c_text(expr).strip(), mode="eval").body, depth)
        except (SyntaxError, ValueError):
            return None

    def look(name, depth):
        if name in values:
            return values[name][1]
        return evaluate(macros[name][1], depth) if name in macros and depth < 12 else None

    for rel, body in bodies:
        value = -1
        for item in filter(None, (x.strip() for x in body.split(","))):
            name, _, expr = item.partition("=")
            value = evaluate(expr) if expr else value + 1 if value is not None else None
            if value is not None and re.fullmatch(r"[A-Z]\w*", name.strip()):
                values[name.strip()] = (rel, value)
    values.update({name: (rel, v) for name, (rel, expr) in macros.items() if (v := evaluate(expr)) is not None})
    return [(rel, name, value) for name, (rel, value) in values.items()]


def same(a, b):
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        if isinstance(a, float) or isinstance(b, float):
            return a == b or abs(a - b) <= 1e-6 * max(abs(a), abs(b))
        return a == b or (min(a, b) < 0 and (a - b) % 2 ** 32 == 0)
    return a == b


def distinct(values):
    kept = []
    for v in values:
        if not any(same(v, k) for k in kept):
            kept.append(v)
    return kept


def check(rust, c, allow):
    """[(rule, name, [(place, name, value)])], and the names of allow that no conflict needs."""
    groups, by_name = defaultdict(list), defaultdict(list)
    for item in rust + c:
        base = PREFIX_RE.sub("", item[1])
        by_name[item[1]].append(item)
        if "_" in base or "::" in base:
            groups[base].append(item)
    longer = defaultdict(set)
    for name in (n for n in by_name if n.startswith("SIFT_")):
        words = name.split("_")
        for i in range(2, len(words) - 2):
            longer["_".join(words[i:])].add(name)
    found, used = [], set()

    def report(rule, name, items):
        values = distinct(v for _, _, v in items)
        pinned = allow.get(name, ((), ""))[0]
        if name in allow and all(any(same(v, p) for p in pinned) for v in values):
            used.add(name)
        else:
            found.append((rule, name, items))

    rust_names = {name for _, name, _ in rust}
    for name, items in groups.items():
        if len(distinct(v for _, _, v in items)) > 1 and any(n in rust_names for _, n, _ in items):
            report("same-name" if len({n for _, n, _ in items}) == 1 else "mirror", name, items)
    for name in sorted(rust_names):
        owners = [item for n in longer.get(name, ()) for item in by_name[n]]
        if owners and not any(same(v, o) for _, _, v in by_name[name] for _, _, o in owners):
            report("short-name", name, by_name[name] + owners)
    return found, sorted(set(allow) - used)


def selftest():
    rs = lambda *items: [("a.rs:1", n, v) for n, v in items]
    cases = (
        ("same value twice", rs(("A_B", 4), ("A_B", 4)), [], {}, []),
        ("float beside integer", rs(("A_B", 4.0), ("A_B", 4)), [], {}, []),
        ("signed beside unsigned", rs(("A_B", -3), ("A_B", 2 ** 32 - 3)), [], {}, []),
        ("drifted copy", rs(("F8_WINS", 8), ("F8_WINS", 4)), [], {}, ["same-name"]),
        ("drifted bytes", rs(("A_SEP", "x"), ("A_SEP", "y")), [], {}, ["same-name"]),
        ("drifted array", rs(("A_OPS", (0, 1)), ("A_OPS", (1, 0))), [], {}, ["same-name"]),
        ("one word", rs(("SLOTS", 8), ("SLOTS", 16)), [], {}, []),
        ("drifted variant", rs(("Kind::Int", 0), ("Kind::Int", 1)), [], {}, ["same-name"]),
        ("mirror in Rust", rs(("COLZ_NAN", 4), ("SIFT_COLZ_NAN", 2)), [], {}, ["mirror"]),
        ("mirror of C", rs(("PDIM_TS_DAY", 15)), [("v2.h", "SIFT_PDIM_TS_DAY", 5)], {}, ["mirror"]),
        ("C alone", [], [("a.h", "X_Y", 1), ("b.h", "SIFT_X_Y", 2)], {}, []),
        ("short name", rs(("FLAG_Q_INFO", 2), ("SIFT_META_FLAG_Q_INFO", 64)), [], {}, ["short-name"]),
        ("short name, right value", rs(("FLAG_Q_INFO", 64), ("SIFT_META_FLAG_Q_INFO", 64)), [], {}, []),
        ("allowed", rs(("A_B", 1), ("A_B", 2)), [], {"A_B": ((1, 2), "why")}, []),
        ("allowed, third value", rs(("A_B", 1), ("A_B", 3)), [], {"A_B": ((1, 2), "why")}, ["same-name"]),
    )
    bad = [name for name, rust, c, allow, want in cases if [f[0] for f in check(rust, c, allow)[0]] != want]
    if check(rs(("A_B", 1)), [], {"A_B": ((1, 2), "why")})[1] != ["A_B"]:
        bad.append("stale entry")
    bad += selftest_scan()
    for name in bad:
        print(f"rust-const-dup selftest: FAIL {name}")
    print(f"rust-const-dup selftest: {'FAILED' if bad else 'ok'}")
    return bool(bad)


def selftest_scan():
    rust = ('pub const A_FLAG: u32 = 1 << 3;\nconst KIND: u8 = b\'r\';\nconst STATE: u32 = pg_sqlstate(b"22023");\n'
            'fn f() {\n    const LOCAL: u64 = A_FLAG as u64 | 1;\n}\nconst HEX: &[u8] = b"0f";\nconst OPS: [u8; 2] = [1, 2];\n'
            "enum Kind {\n    A = 2,\n    B,\n}\n")
    header = "#define SIFT_A_FLAG (UINT32_C(1) << 3) /* c */\nenum E\n{\n\tSIFT_E_A = 2,\n\tSIFT_E_B\n};\n"
    want = {"A_FLAG": 8, "KIND": 114, "STATE": 50856066, "LOCAL": 9, "HEX": "0f", "OPS": (1, 2), "Kind::A": 2,
            "Kind::B": 3, "SIFT_A_FLAG": 8, "SIFT_E_A": 2, "SIFT_E_B": 3}
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for rel, text in (("rust/crates/x/src/lib.rs", rust), ("include/x.h", header)):
            (root / rel).parent.mkdir(parents=True)
            (root / rel).write_text(text, encoding="utf-8")
        got = {name: value for _, name, value in scan_rust(root) + scan_c(root)}
    return [f"scan of {name}: {got.get(name)!r}, not {value!r}" for name, value in want.items() if got.get(name) != value]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--selftest", action="store_true")
    if ap.parse_args().selftest:
        return selftest()
    root = Path(__file__).resolve().parents[2]
    rust, c = scan_rust(root), scan_c(root)
    found, stale = check(rust, c, ALLOW)
    for rule, name, items in sorted(found):
        print(f"{rule}: {name} has different values; {FIX}")
        for value in distinct(v for _, _, v in items):
            places = [f"{place} {n}" for place, n, v in items if same(v, value)]
            print(f"    {value!r}: {', '.join(places[:4])}{f' and {len(places) - 4} more' if len(places) > 4 else ''}")
    for name in stale:
        print(f"stale: {name} has one value now; remove it from ALLOW")
    print(f"rust-const-dup: {len(found)} conflict(s), {len(stale)} stale ({len(rust)} Rust values, {len(c)} C values)")
    return bool(found or stale)


if __name__ == "__main__":
    sys.exit(main())
