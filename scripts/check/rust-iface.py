#!/usr/bin/env python3
"""C-style interfaces of the Rust crates may only go down. Counts per crate, over rust/crates/*/src/**/*.rs without sift-pg-sys. sift-pg-base, where Rust
meets PostgreSQL, may rise in a count that does not rise for all crates together (rust_ratchet.py):

  extern_c    functions defined with extern "C"
  raw_ptr     functions with a raw pointer in a parameter or in the result
  many_args   functions with 8 parameters or more
  out_param   functions with a *mut or &mut parameter named out, out_* or *_out

  scripts/check/rust-iface.py                    the gate, against scripts/check/rust-iface.baseline
  scripts/check/rust-iface.py --update-baseline  lower baseline rows
  scripts/check/rust-iface.py --report           print the counts of this tree
  scripts/check/rust-iface.py --selftest
"""

from collections import Counter
from multiprocessing import Pool
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rust_ratchet import lower, over  # noqa: E402

BASELINE = "scripts/check/rust-iface.baseline"
VERSION = "# rust interface baseline v1"
KINDS = ("extern_c", "raw_ptr", "many_args", "out_param")
MAX_ARGS = 7
ADVICE = {
    "extern_c": 'make it a plain Rust function; only an address PostgreSQL or C calls needs extern "C"',
    "raw_ptr": "pass a reference, a slice or a type that owns the pointer",
    "many_args": "group the parameters in a struct and make the function its method",
    "out_param": "return the value: a struct, a tuple, Option or Result",
}
NOISE = re.compile(r"""//[^\n]*|/\*.*?\*/|(?<!\w)[bc]?r(\#*)".*?"\1|(?<!\w)[bc]?"(?:[^"\\]|\\.)*"|'(?:[^'\\\n]|\\[^\n]{1,8}?)'""", re.S)
FN = re.compile(r'\b(extern\s+"C"\s+)?fn\s+\w+\s*')
OUT = re.compile(r"\b(?:out|out_\w+|\w+_out)\s*:\s*(?:\*\s*mut\b|&\s*(?:'\w+\s+)?mut\b)")
RAW = re.compile(r"\*\s*(?:mut|const)\b")
OPEN, CLOSE = "([{<", ")]}>"


def sources(root):
    """Every crate but sift-pg-sys, which declares PostgreSQL's own interface."""
    return sorted(path for path in root.glob("rust/crates/*/src/**/*.rs") if "/sift-pg-sys/" not in path.as_posix())


def strip_noise(text):
    return NOISE.sub(lambda m: m[0] if m[0] == '"C"' else "\n" * m[0].count("\n") + '""', text)


def group_end(text, start):
    depth = 0
    for i in range(start, len(text)):
        if text[i] in OPEN:
            depth += 1
        elif text[i] in CLOSE and text[i - 1:i + 1] != "->" and text[i - 1:i + 1] != "=>":
            depth -= 1
            if depth == 0:
                return i + 1
    return len(text)


def split_args(params):
    args, depth, start = [], 0, 0
    for i, ch in enumerate(params):
        if ch in OPEN:
            depth += 1
        elif ch in CLOSE and params[i - 1:i + 1] != "->":
            depth -= 1
        elif ch == "," and depth == 0:
            args.append(params[start:i])
            start = i + 1
    return [arg for arg in args + [params[start:]] if arg.strip()]


def count(text):
    text, found = strip_noise(text), Counter()
    for m in FN.finditer(text):
        at = group_end(text, m.end()) if text[m.end():m.end() + 1] == "<" else m.end()
        at += len(text[at:]) - len(text[at:].lstrip()) if text[at:at + 1].isspace() else 0
        if text[at:at + 1] != "(":
            continue
        end = group_end(text, at)
        params = text[at + 1:end - 1]
        result = re.match(r"\s*->([^{;]*)", text[end:end + 400])
        found["extern_c"] += bool(m[1])
        found["raw_ptr"] += bool(RAW.search(params) or result and RAW.search(result[1]))
        found["many_args"] += len(split_args(params)) > MAX_ARGS
        found["out_param"] += bool(OUT.search(params))
    return found


def count_file(path):
    return path.parts[path.parts.index("crates") + 1], count(path.read_text())


def measure(root):
    crates = {}
    with Pool() as pool:
        for crate, found in pool.imap_unordered(count_file, sources(root), chunksize=32):
            crates.setdefault(crate, Counter()).update(found)
    return {(crate, kind): found[kind] for crate, found in crates.items() for kind in KINDS if found[kind]}


def read_baseline(path):
    lines = path.read_text().splitlines()
    if lines[:1] != [VERSION]:
        sys.exit(f"{path}: the first line must be {VERSION!r}")
    return {(crate, kind): int(n) for crate, kind, n in (line.split() for line in lines[1:])}


def write_baseline(path, rows):
    path.write_text("\n".join([VERSION, *(f"{crate} {kind} {n}" for (crate, kind), n in sorted(rows.items()) if n)]) + "\n")


def of_kind(rows, kind):
    return {crate: n for (crate, k), n in rows.items() if k == kind}


def grown(now, base):
    return [f"{crate}: {kind} {limit} -> {n}: {ADVICE[kind]}"
            for kind in KINDS for crate, limit, n in over(of_kind(now, kind), of_kind(base, kind))]


def lowered(now, base):
    return {(crate, kind): n for kind in KINDS for crate, n in lower(of_kind(now, kind), of_kind(base, kind)).items()}


def selftest():
    cases = [
        ("pub fn plain(a: &str, b: u32) -> u32 { 0 }", {}),
        ('pub unsafe extern "C" fn cb(p: *mut u8) {}', {"extern_c": 1, "raw_ptr": 1}),
        ("fn ret() -> *const u8 { x() }", {"raw_ptr": 1}),
        ("fn body(a: u8) { let p: *mut u8 = q; }", {}),
        ("fn seven(a: A, b: B, c: C, d: D, e: E, f: F, g: G,) {}", {}),
        ("fn eight(a: A, b: B, c: C, d: D, e: E, f: F, g: G, h: H) {}", {"many_args": 1}),
        ("fn nested(a: Map<K, V>, b: (u8, u8, u8), c: [u8; 4], d: fn(u8, u8) -> u8, e: F<A, B>) {}", {}),
        ("fn generic<F: Fn(u8, u8) -> u8>(f: F, out: &mut u8) {}", {"out_param": 1}),
        ("fn named(row_out: *mut u8) {}", {"raw_ptr": 1, "out_param": 1}),
        ("fn outer(output: &mut u8, router: &mut u8) {}", {}),
        ('// fn no(p: *mut u8)\n/* extern "C" fn no() */ const S: &str = "fn no(p: *mut u8)";', {}),
        ('const T: &CStr = c"x"; extern "C" fn after(q: u8) {} const U: &CStr = c"y";', {"extern_c": 1}),
        ('type Cb = unsafe extern "C" fn(*mut u8);', {}),
    ]
    for text, want in cases:
        got = {kind: n for kind, n in count(text).items() if n}
        assert got == want, f"{text}: {got}, not {want}"
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        src = root / "rust/crates/one/src/deep"
        src.mkdir(parents=True)
        (src / "a.rs").write_text("fn a(p: *mut u8) {}\nfn b(p: *mut u8) {}\n")
        now, path = measure(root), root / "base"
        assert now == {("one", "raw_ptr"): 2}
        assert grown(now, now) == [] and len(grown(now, {})) == 1 and len(grown(now, {("one", "raw_ptr"): 1})) == 1
        assert lowered(now, {("one", "raw_ptr"): 1}) == {("one", "raw_ptr"): 1}
        edge = {("one", "raw_ptr"): 1, ("sift-pg-base", "raw_ptr"): 1}
        assert grown(edge, now) == [] and lowered(edge, now) == edge, "the edge rises when the total does not"
        assert len(grown({**now, ("sift-pg-base", "raw_ptr"): 1}, now)) == 1
        write_baseline(path, lowered(now, {("one", "raw_ptr"): 5, ("two", "raw_ptr"): 3}))
        assert read_baseline(path) == now
    print("rust-iface: selftest passed")


def report(now):
    print("crate".ljust(28), *(kind.rjust(10) for kind in KINDS))
    crates = sorted({crate for crate, _ in now})
    for crate in crates:
        print(crate.ljust(28), *(str(now.get((crate, kind), 0)).rjust(10) for kind in KINDS))
    print("total".ljust(28), *(str(sum(now.get((crate, kind), 0) for crate in crates)).rjust(10) for kind in KINDS))


def main():
    option = sys.argv[1] if len(sys.argv) > 1 else ""
    if option == "--selftest":
        return selftest()
    root = Path(__file__).resolve().parents[2]
    now, path = measure(root), root / BASELINE
    if option == "--report":
        return report(now)
    base = read_baseline(path)
    if option == "--update-baseline":
        return write_baseline(path, lowered(now, base))
    errors = grown(now, base)
    if errors:
        print("\n".join(errors))
        sys.exit("rust-iface: new C-style interfaces. Pass Rust types in the function that grew the count; do not raise the baseline.")
    print(f"rust-iface: ok, {sum(now.values())} C-style signatures, {sum(base.values()) - sum(now.values())} below the baseline")


if __name__ == "__main__":
    main()
