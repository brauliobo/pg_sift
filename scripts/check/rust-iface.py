#!/usr/bin/env python3
"""C-style interfaces of the Rust crates may only go down. Counts per crate, over rust/crates/*/src/**/*.rs without sift-pg-sys. sift-pg-base, where Rust
meets PostgreSQL, may rise in a count that does not rise for all crates together (rust_ratchet.py):

  extern_c    functions defined with extern "C"
  raw_ptr     functions with a raw pointer in a parameter or in the result
  rust_raw    ordinary Rust definitions with a raw pointer parameter or result
  many_args   functions with 8 parameters or more
  out_param   functions with a *mut or &mut parameter named out, out_* or *_out

  scripts/check/rust-iface.py                    the gate, against scripts/check/rust-iface.baseline
  scripts/check/rust-iface.py --update-baseline  lower baseline rows
  scripts/check/rust-iface.py --report           print the counts of this tree
  scripts/check/rust-iface.py --selftest
"""

import argparse
from collections import Counter
import os
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent))
from lint_file_cache import apply_nice, map_files  # noqa: E402
from rust_ratchet import lower, over  # noqa: E402

_HERE = Path(__file__).resolve().parent
TOOL_FILES = (_HERE / "rust-iface.py", _HERE / "rust_ratchet.py")

BASELINE = "scripts/check/rust-iface.baseline"
VERSION = "# rust interface baseline v1"
KINDS = ("extern_c", "raw_ptr", "many_args", "out_param", "rust_raw")
MAX_ARGS = 7
ADVICE = {
    "extern_c": 'make it a plain Rust function; only an address PostgreSQL or C calls needs extern "C"',
    "raw_ptr": "pass a reference, a slice or a type that owns the pointer",
    "rust_raw": "take a reference or an existing handle type",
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


def signatures(text):
    text = strip_noise(text)
    for m in FN.finditer(text):
        at = group_end(text, m.end()) if text[m.end():m.end() + 1] == "<" else m.end()
        at += len(text[at:]) - len(text[at:].lstrip()) if text[at:at + 1].isspace() else 0
        if text[at:at + 1] != "(":
            continue
        end = group_end(text, at)
        params = text[at + 1:end - 1]
        result = re.match(r"\s*->([^{;]*)", text[end:end + 400])
        yield m, params, result, end


def raw_parameters(text):
    for match, params, _, end in signatures(text):
        if not match[1] and RAW.search(params) and re.match(r"[^{;]*\{", match.string[end:]):
            yield match.string.count("\n", 0, match.start()) + 1, match[0].strip()


LITERAL = re.compile(r'''//[^\n]*|/\*|\b(?:br|cr|r)(?P<hash>[#]{0,255})"|(?:b|c)?"(?:\\.|[^"\\])*"|b?'(?:\\.|[^'\\\n])' ''', re.X | re.S)
FUNCTION = re.compile(r'\b(?:(extern)\s*(?:"C(?:-unwind)?"\s*)?)?fn\s+(?:r#)?(\w+)\s*(?=[<(])')
TOKEN = re.compile(r'->|[(){}\[\];<>]|\*\s*(?:mut|const)\b')
PAIRS = {'(': ')', '[': ']', '{': '}', '<': '>'}


def code(text):
    chunks = []
    pos = 0
    while match := LITERAL.search(text, pos):
        chunks.append(text[pos:match.start()])
        pos = match.end()
        if match[0] == '/*':
            depth = 1
            while depth:
                left, right = text.find('/*', pos), text.find('*/', pos)
                if right < 0:
                    raise ValueError("unterminated block comment")
                if 0 <= left < right:
                    depth += 1
                    pos = left + 2
                else:
                    depth -= 1
                    pos = right + 2
        elif match['hash'] is not None:
            end = '"' + match['hash']
            pos = text.index(end, pos) + len(end)
        chunks.append(match[0] if match[0] in ('"C"', '"C-unwind"') else ' ')
    chunks.append(text[pos:])
    return ''.join(chunks)


def raw_definitions(text):
    for fn in FUNCTION.finditer(text):
        if fn[1]:
            continue
        stack = []
        raw = False
        params = False
        for token in TOKEN.finditer(text, fn.end()):
            t = token[0]
            if not stack and t in (';', '{'):
                if raw and t == '{':
                    yield fn[2]
                break
            if t == '(' and not stack:
                params = True
            if t.startswith('*') and params:
                raw = True
            elif stack and t == stack[-1]:
                stack.pop()
            elif t in PAIRS and (t != '<' or not stack or stack[-1] == '>'):
                stack.append(PAIRS[t])


def count(text):
    found = Counter(rust_raw=sum(1 for _ in raw_definitions(code(text))))
    for m, params, result, _ in signatures(text):
        found["extern_c"] += bool(m[1])
        found["raw_ptr"] += bool(RAW.search(params) or result and RAW.search(result[1]))
        found["many_args"] += len(split_args(params)) > MAX_ARGS
        found["out_param"] += bool(OUT.search(params))
    return found


def count_file_bytes(rel, raw_bytes):
    crate = rel.split("/")[2]
    found = count(raw_bytes.decode("utf-8"))
    return crate, tuple(found[k] for k in KINDS)


def measure(root):
    items = [(p.relative_to(root).as_posix(), p) for p in sources(root)]
    crates = {}
    for crate, counts in map_files("rust-iface", TOOL_FILES, items, count_file_bytes):
        if any(counts):
            acc = crates.setdefault(crate, [0] * len(KINDS))
            for i, n in enumerate(counts):
                acc[i] += n
    return {(crate, kind): acc[i] for crate, acc in crates.items() for i, kind in enumerate(KINDS) if acc[i]}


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
        ("fn ret() -> *const u8 { x() }", {"raw_ptr": 1, "rust_raw": 1}),
        ("fn body(a: u8) { let p: *mut u8 = q; }", {}),
        ("fn seven(a: A, b: B, c: C, d: D, e: E, f: F, g: G,) {}", {}),
        ("fn eight(a: A, b: B, c: C, d: D, e: E, f: F, g: G, h: H) {}", {"many_args": 1}),
        ("fn nested(a: Map<K, V>, b: (u8, u8, u8), c: [u8; 4], d: fn(u8, u8) -> u8, e: F<A, B>) {}", {}),
        ("fn generic<F: Fn(u8, u8) -> u8>(f: F, out: &mut u8) {}", {"out_param": 1}),
        ("fn named(row_out: *mut u8) {}", {"raw_ptr": 1, "out_param": 1, "rust_raw": 1}),
        ("fn outer(output: &mut u8, router: &mut u8) {}", {}),
        ('// fn no(p: *mut u8)\n/* extern "C" fn no() */ const S: &str = "fn no(p: *mut u8)";', {}),
        ('const T: &CStr = c"x"; extern "C" fn after(q: u8) {} const U: &CStr = c"y";', {"extern_c": 1}),
        ('type Cb = unsafe extern "C" fn(*mut u8);', {}),
        ("fn take(p: *const [u8; 4]) {}", {"raw_ptr": 1, "rust_raw": 1}),
        ("fn declared(p: *const [u8; 4]);", {"raw_ptr": 1}),
        ("fn take(p: &[u8]) {}", {}),
    ]
    for text, want in cases:
        got = {kind: n for kind, n in count(text).items() if n}
        assert got == want, f"{text}: {got}, not {want}"
    sample = 'fn read<T>(p: Option<*const T>) {}\nextern "C" fn cb(p: *mut u8) {}\nfn get() -> *mut u8 {}'
    sample += '\nunsafe extern "C" { fn imported(p: *const u8); }\nfn ordinary() {}'
    assert list(raw_parameters(sample)) == [(1, "fn read")]
    old_cache = os.environ.get("SIFT_LINT_CACHE")
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        os.environ["SIFT_LINT_CACHE"] = str(root / ".cache")
        try:
            src = root / "rust/crates/one/src/deep"
            src.mkdir(parents=True)
            (src / "a.rs").write_text("fn a(p: *mut u8) {}\nfn b(p: *mut u8) {}\n")
            now, path = measure(root), root / "base"
            assert now == {("one", "raw_ptr"): 2, ("one", "rust_raw"): 2}
            assert "take a reference or an existing handle type" in grown(now, {("one", "raw_ptr"): 2})[0]
            now = {key: n for key, n in now.items() if key[1] == "raw_ptr"}
            assert grown(now, now) == [] and len(grown(now, {})) == 1 and len(grown(now, {("one", "raw_ptr"): 1})) == 1
            assert lowered(now, {("one", "raw_ptr"): 1}) == {("one", "raw_ptr"): 1}
            edge = {("one", "raw_ptr"): 1, ("sift-pg-base", "raw_ptr"): 1}
            assert grown(edge, now) == [] and lowered(edge, now) == edge, "the edge rises when the total does not"
            assert len(grown({**now, ("sift-pg-base", "raw_ptr"): 1}, now)) == 1
            write_baseline(path, lowered(now, {("one", "raw_ptr"): 5, ("two", "raw_ptr"): 3}))
            assert read_baseline(path) == now
        finally:
            if old_cache is None:
                os.environ.pop("SIFT_LINT_CACHE", None)
            else:
                os.environ["SIFT_LINT_CACHE"] = old_cache
    print("rust-iface: selftest passed")


def report(now):
    print("crate".ljust(28), *(kind.rjust(10) for kind in KINDS))
    crates = sorted({crate for crate, _ in now})
    for crate in crates:
        print(crate.ljust(28), *(str(now.get((crate, kind), 0)).rjust(10) for kind in KINDS))
    print("total".ljust(28), *(str(sum(now.get((crate, kind), 0) for crate in crates)).rjust(10) for kind in KINDS))


def main():
    apply_nice(10)
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--report", action="store_true")
    ap.add_argument("--update-baseline", action="store_true")
    ap.add_argument("--root", default=None)
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    root = Path(args.root).resolve() if args.root else Path(__file__).resolve().parents[2]
    now, path = measure(root), root / BASELINE
    if args.report:
        return report(now)
    base = read_baseline(path)
    if args.update_baseline:
        return write_baseline(path, lowered(now, base))
    errors = grown(now, base)
    for source in sorted((root / "rust/crates/sift-pg-f2-storage/src/storage/l0").rglob("*.rs")):
        for line, name in raw_parameters(source.read_text()):
            errors.append(f"{source.relative_to(root)}:{line}: {name} takes a raw pointer. "
                          "Convert it at the PostgreSQL or C boundary and pass a borrow, slice or owner through Rust.")
    if errors:
        print("\n".join(errors))
        sys.exit("rust-iface: new C-style interfaces. Pass Rust types in the function that grew the count; do not raise the baseline.")
    print(f"rust-iface: ok, {sum(now.values())} C-style signatures, {sum(base.values()) - sum(now.values())} below the baseline")


if __name__ == "__main__":
    main()
