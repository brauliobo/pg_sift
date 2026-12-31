#!/usr/bin/env python3
"""Audit and ratchet-gate duplicate ABI/FFI definitions and wave prefixes in the src/ of sift-ffi and the sift-pg-* crates, and near copies (clones.py) in all Rust and C.

Modes:
  rust-dedup.py                Print summary counts of duplicates, wave dirs, and Rust-only no_mangle fns.
  rust-dedup.py --strict       Fail (exit 1) and list every place if any duplicate struct/const/extern or wave-prefixed dir exists,
                               or a crate orders transaction ids without sift_abi::xid.
  rust-dedup.py --diff <ref>   Integration gate: fail (exit 1) if HEAD introduces ANY new duplicate
                               struct/const/extern/helper or wave-prefixed directory compared to <ref>.
                               Fail and name both places too if the tree has more copied lines than scripts/check/clone-rows lists.
  rust-dedup.py --update       Lower the rows of clone-rows to the tree. The total never rises.
  rust-dedup.py --selftest
"""

import argparse
import collections
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parents[2]
_HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
import clones
from lint_file_cache import apply_nice, map_files
from pg_leaves import rust_leaves
from rust_abi_tramp import leaf_imports

TOOL_FILES = (_HERE / "rust-dedup.py", _HERE / "pg_leaves.py", _HERE / "rust_abi_tramp.py")

FFI_SRCS = tuple(f"rust/crates/{crate}/src/" for crate in ("sift-ffi", "sift-pg-runtime", "sift-pg-agg-exec", "sift-pg-agg-plan", "sift-pg-agg-abi", "sift-pg-sys", "sift-pg-base", "sift-pg-bm25", "sift-pg-col", "sift-pg-core", "sift-pg-table", "sift-pg-f1", "sift-pg-f2-storage", "sift-pg-f2-scope", "sift-pg-f2-agg", "sift-pg-f2-storage-maint", "sift-pg-f2-scope-maint", "sift-pg-agg-plan-cold"))

STRUCT_RE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)")
CONST_RE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Z][A-Z0-9_]+)\s*:")
IMPL_RE = re.compile(
    r"^\s*impl(?:<[^>]*>)?\s+(?:[A-Za-z_][A-Za-z0-9_:<>]*\s+for\s+)?([A-Za-z_][A-Za-z0-9_]*)"
)
FN_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(?:extern\s+\"C\"\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)"
)
WAVE_DIR_RE = re.compile(r"^(r3_|flip\d+_|f2[a-f]_|agg\d+_|tbc_)|_ffi$")

# A wrapped difference tested against zero, or a function that orders two u32 ids. Without the rule for the ids below 3, a frozen xmin follows half of all xids.
XID_ORDER_RE = re.compile(
    r"wrapping_sub\((?:[^()]|\([^()]*\))*\)\)?\s*(?:as i32|\.cast_signed\(\))\s*\)?\s*[<>]=?\s*0\b"
    r"|\bfn\s+(?!\w*mxid)\w*(?:precedes|follows)\w*\(\s*\w+: u32,\s*\w+: u32,?\s*\)"
)
XID_ORDER_HOME = "sift-abi/src/xid.rs"
SERIAL_COUNTERS = {"sift-col-am/src/dictcache.rs", "sift-pg-runtime/src/shm/retired.rs"}


def _scan_xid_file(rel, raw_bytes):
    if rel == XID_ORDER_HOME or rel in SERIAL_COUNTERS:
        return ()
    text = raw_bytes.decode("utf-8", errors="replace")
    return tuple(
        f"rust/crates/{rel}:{text.count(chr(10), 0, m.start()) + 1}: {' '.join(m.group().split())}"
        for m in XID_ORDER_RE.finditer(text)
    )


def local_xid_orders(file_texts):
    items = list(file_texts)
    out = []
    for hits in map_files("rust-dedup-xid", TOOL_FILES, items, _scan_xid_file):
        if hits:
            out.extend(hits)
    return out


def xid_order_selftest():
    bad = [
        "(a.wrapping_sub(b) as i32) < 0",
        "((rx.u32s_1.wrapping_sub(xmin)) as i32) > 0",
        "a.wrapping_sub(f(b)).cast_signed() <= 0",
        "pub const fn txid_precedes(id1: u32, id2: u32) -> bool {",
        "fn xid_follows(\n    a: u32,\n    b: u32,\n) -> bool {",
    ]
    good = [
        "xid_precedes(a, b)",
        "a.wrapping_sub(b) as i32 as i64",
        "fn sift_pg_mxid_precedes(a: u32, b: u32) -> bool;",
        "fn fxid_precedes(a: u64, b: u64) -> bool {",
    ]
    wrong = [t for t in bad if not local_xid_orders([("x/src/a.rs", t)])]
    wrong += [t for t in good if local_xid_orders([("x/src/a.rs", t)])]
    if wrong:
        print(f"rust-dedup: selftest of the transaction id order failed: {wrong}", file=sys.stderr)
    return bool(wrong)


def _scan_dedup_file(path, raw_bytes):
    text = raw_bytes.decode("utf-8", errors="replace")
    rel = path.split("/src/", 1)[1]
    parts = pathlib.PurePosixPath(rel).parts
    wave_dir = parts[0] if (len(parts) > 1 and WAVE_DIR_RE.search(parts[0])) else None
    structs, consts, externs = [], [], []
    if "pg_leaf_calls!" in text:
        for item in leaf_imports(text, rel, "", int):
            externs.append((item[4], path))
    in_extern = False
    depth = 0
    impl_type = None
    impl_depth = 0
    for n, line in enumerate(rust_leaves(text).splitlines(), 1):
        at = f"{path}:{n}"
        s = line.strip()
        if s.startswith(('unsafe extern "C" {', 'extern "C" {')):
            in_extern = True
            depth = s.count("{") - s.count("}")
            if depth <= 0:
                in_extern = False
            continue
        if in_extern:
            m = FN_RE.match(line)
            if m:
                externs.append((m.group(1), at))
            depth += s.count("{") - s.count("}")
            if depth <= 0:
                in_extern = False
            continue
        if impl_type is not None:
            m = CONST_RE.match(line)
            if m:
                consts.append((f"{impl_type}::{m.group(1)}", at))
            impl_depth += s.count("{") - s.count("}")
            if impl_depth <= 0:
                impl_type = None
            continue
        im = IMPL_RE.match(line)
        if im and "{" in s:
            impl_type = im.group(1)
            impl_depth = s.count("{") - s.count("}")
            if impl_depth <= 0:
                impl_type = None
            continue
        m = STRUCT_RE.match(line)
        if m:
            structs.append((m.group(1), at))
            continue
        m = CONST_RE.match(line)
        if m:
            consts.append((m.group(1), at))
    return wave_dir, structs, consts, externs


def scan_files(file_texts):
    structs, consts, externs = (collections.defaultdict(list) for _ in range(3))
    wave_dirs = set()
    for wave_dir, f_structs, f_consts, f_externs in map_files("rust-dedup-scan", TOOL_FILES, list(file_texts), _scan_dedup_file):
        if wave_dir is not None:
            wave_dirs.add(wave_dir)
        for name, at in f_structs:
            structs[name].append(at)
        for name, at in f_consts:
            consts[name].append(at)
        for name, at in f_externs:
            externs[name].append(at)
    return structs, consts, externs, sorted(wave_dirs)


def load_worktree(root=ROOT):
    items = []
    for src in (root / prefix for prefix in FFI_SRCS):
        if src.is_dir():
            items += [(p.relative_to(root).as_posix(), p) for p in sorted(src.rglob("*.rs"))]
    return items


def load_git_ref(ref, root=ROOT):
    names = subprocess.check_output(
        ["git", "-C", str(root), "ls-tree", "-r", "--name-only", ref, *FFI_SRCS],
        text=True,
    ).splitlines()
    rs_names = [n for n in names if n.endswith(".rs")]
    if not rs_names:
        return []
    proc = subprocess.Popen(
        ["git", "-C", str(root), "cat-file", "--batch"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    inp = "".join(f"{ref}:{n}\n" for n in rs_names).encode()
    out, _ = proc.communicate(inp)
    pos = 0
    items = []
    for n in rs_names:
        nl = out.index(b"\n", pos)
        size = int(out[pos:nl].decode().split()[2])
        data = out[nl + 1 : nl + 1 + size].decode("utf-8", errors="replace")
        pos = nl + 1 + size + 1
        items.append((n, data))
    return items


ROWS, NOISE, SLACK = "scripts/check/clone-rows", 20, 200
UNIT = re.compile(r"^rust/crates/([^/]+)/|^([^/]+(?:/[^/]+(?=/))?)/")
Copy = collections.namedtuple("Copy", "lines at original")


def copies(root):
    """(unit, kind, name) -> its copies: all places of each clone group but the largest one"""
    found = collections.defaultdict(list)
    for kind, (first, *rest) in clones.find(root=root):
        if kind == "shape":
            continue
        for score, lines, path, line, name in rest:
            unit = UNIT.match(path)
            key = (unit[1] or unit[2].replace("/", "."), kind, " ".join(name.split()))
            found[key].append(Copy(round(score * lines), f"{path}:{line}", f"{first[2]}:{first[3]} {first[4]}"))
    return found


def read_rows(root):
    rows = collections.defaultdict(list)
    for path in sorted((root / ROWS).glob("*.tsv")):
        for row in filter(None, path.read_text(encoding="utf-8").splitlines()):
            lines, kind, name = row.split("\t")
            rows[path.stem, kind, name].append(int(lines))
    return rows


def unit_lines(places, lines=int):
    units = collections.Counter()
    for (unit, *_), values in places.items():
        units[unit] += sum(map(lines, values))
    return units


def write_rows(root, found):
    folder, units = root / ROWS, collections.defaultdict(list)
    folder.mkdir(exist_ok=True)
    for (unit, kind, name), places in sorted(found.items()):
        units[unit] += [f"{copy.lines}\t{kind}\t{name}\n" for copy in sorted(places)]
    for path in folder.glob("*.tsv"):
        if path.stem not in units:
            path.unlink()
    for unit, rows in units.items():
        (folder / f"{unit}.tsv").write_text("".join(rows), encoding="utf-8")


def clone_faults(found, rows):
    now, was = unit_lines(found, lambda copy: copy.lines), unit_lines(rows)
    if sum(now.values()) > sum(was.values()) + NOISE:
        new = [(copy, key) for key, places in found.items() for copy in sorted(places, reverse=True)[:max(0, len(places) - len(rows.get(key, ())))]]
        yield (f"{sum(now.values()):,} copied lines, the limit is {sum(was.values()):,}. Keep one version of each new copy, make it serve both callers, and delete the other:")
        yield from (f"  {kind} {name} ({copy.lines} lines) {copy.at} is a copy of {copy.original}" for copy, (_, kind, name) in sorted(new, reverse=True)[:40])
        return
    for unit in sorted(was):
        if was[unit] - now[unit] > SLACK:
            yield f"{unit}: {was[unit] - now[unit]:,} fewer copied lines: record them in this commit with scripts/check/rust-dedup.py --update"


def check_clones(root, update):
    found, rows = copies(root), read_rows(root)
    if update and (not rows or sum(unit_lines(found, lambda copy: copy.lines).values()) <= sum(unit_lines(rows).values())):
        write_rows(root, found)
        rows = read_rows(root)
    faults = list(clone_faults(found, rows))
    print(f"rust-dedup: {sum(unit_lines(found, lambda copy: copy.lines).values()):,} copied lines in {sum(map(len, found.values())):,} places")
    print("\n".join(faults), file=sys.stderr if faults else sys.stdout, end="\n" if faults else "")
    return int(bool(faults))


SAMPLE = """pub fn {name}(rows: &[Row], limit: u32) -> Result<u64, Error> {{
    let mut total = 0;
    for row in rows {{
        if row.kind == KIND_DEAD || row.weight > limit {{
            continue;
        }}
        total += row.weight * scale_of(row.unit);
        note_row(row.id, total);
    }}
    if total == 0 {{
        return Err(empty_input(limit));
    }}
    store_total(limit, total)?;
    Ok(total)
}}
"""
C_SHAPED = """pub unsafe extern "C" fn total_c(rows: *const Row, n: usize, limit: u32, out: *mut u64) -> i32 {
    unsafe {
        if rows.is_null() {
            return 0;
        }
        let mut sum: u64 = 0;
        let mut i = 0usize;
        while i < n {
            let r = &*rows.add(i);
            i += 1;
            if (*r).kind == KIND_DEAD || (*r).weight > limit {
                continue;
            }
            sum = sum.wrapping_add((*r).weight as u64 * scale_of((*r).unit));
            note_row((*r).id, sum);
        }
        if sum == 0 {
            return empty_input(limit);
        }
        store_total(limit, sum);
        *out = sum;
        1
    }
}
"""
OTHER = """pub fn open_file(path: &Path) -> Option<File> {
    let name = path.name()?;
    match lookup(name) {
        Entry::Known(id) => Some(File { id, pos: 0 }),
        Entry::Missing if path.is_new() => create(name).map(|id| File { id, pos: HEADER }),
        _ => None,
    }
}
"""


def cache_selftest(root):
    old_cache = os.environ.get("SIFT_LINT_CACHE")
    old_nc = os.environ.get("SIFT_LINT_NOCACHE")
    old_ci = os.environ.get("CI")
    cache = root / "cache"
    os.environ["SIFT_LINT_CACHE"] = str(cache)
    os.environ.pop("SIFT_LINT_NOCACHE", None)
    os.environ.pop("CI", None)
    try:
        r1 = clones.lex([("a.rs", OTHER)])
        r2 = clones.lex([("a.rs", OTHER)])
        assert r1 == r2
        packs = list((cache / "files").glob("clones-lex-*.pack"))
        assert len(packs) == 1
        assert not list((cache / "files").glob("*.tmp"))
    finally:
        for k, v in (("SIFT_LINT_CACHE", old_cache), ("SIFT_LINT_NOCACHE", old_nc), ("CI", old_ci)):
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v


def selftest():
    old_cache = os.environ.get("SIFT_LINT_CACHE")
    with tempfile.TemporaryDirectory(dir="/dev/shm" if os.path.isdir("/dev/shm") else None) as folder:
        root = pathlib.Path(folder)
        os.environ["SIFT_LINT_CACHE"] = str(root / ".cache")
        try:
            cache_selftest(root)
            subprocess.run(["git", "init", "-q", root], check=True)
            def put(crate, text):
                path = root / f"rust/crates/{crate}/src/lib.rs"
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
            (root / ROWS).mkdir(parents=True)
            put("a", SAMPLE.format(name="total") + OTHER)
            assert not copies(root), "different functions are copies"
            cached = clones.lex_files([("a.rs", OTHER + "pub const LIMIT: u32 = 7;\n")])
            assert all(cached) and {type(row) for rows in cached for row in rows} == {tuple}, "the cache depends on the module that wrote it"
            write_rows(root, copies(root))
            for crate, text, name in (("b", C_SHAPED, "total_c"), ("c", re.sub(r"\b(rows?|total|limit)\b", r"my_\1", SAMPLE.format(name="sum_of")), "sum_of")):
                put(crate, text)
                found = copies(root)
                assert found, f"{name} is not found"
                put(crate, text + text.replace(name, name + "_again"))
                faults = "\n".join(clone_faults(copies(root), read_rows(root)))
                assert f"rust/crates/{crate}/src/lib.rs:" in faults and "is a copy of rust/crates/" in faults, faults
                put(crate, "")
            put("d", SAMPLE.format(name="copied"))
            write_rows(root, copies(root))
            assert not list(clone_faults(copies(root), read_rows(root))), "a listed copy fails"
            put("d", "")
            assert not copies(root) and read_rows(root)
            write_rows(root, copies(root))
            assert not read_rows(root), "the row of a deleted copy stays"
        finally:
            if old_cache is None:
                os.environ.pop("SIFT_LINT_CACHE", None)
            else:
                os.environ["SIFT_LINT_CACHE"] = old_cache
    print("rust-dedup: selftest ok")


def dup_count(places):
    return sum(len(v) - 1 for v in places.values())


def main():
    apply_nice(10)
    ap = argparse.ArgumentParser()
    ap.add_argument("--strict", action="store_true", help="Fail if any duplicate or wave dir remains")
    ap.add_argument("--diff", metavar="REF", help="Fail if worktree adds any duplicate/wave dir vs REF")
    ap.add_argument("--update", action="store_true", help="Lower the rows of the copied lines to the tree")
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--root", default=None)
    args = ap.parse_args()
    if args.selftest:
        return xid_order_selftest() or selftest()
    root = pathlib.Path(args.root).resolve() if args.root else ROOT
    if args.update:
        return check_clones(root, True)

    s_cur, c_cur, e_cur, w_cur = scan_files(load_worktree(root))
    print(
        f"rust-dedup: dup_structs={dup_count(s_cur)} dup_consts={dup_count(c_cur)} "
        f"dup_externs={dup_count(e_cur)} wave_dirs={len(w_cur)}"
    )

    if args.diff:
        s_ref, c_ref, e_ref, w_ref = scan_files(load_git_ref(args.diff, root))
        regressions = []
        for label, cur, ref in [
            ("struct", s_cur, s_ref),
            ("const", c_cur, c_ref),
            ("extern", e_cur, e_ref),
        ]:
            for name, places in sorted(cur.items()):
                old = len(ref.get(name, ()))
                if len(places) > max(1, old):
                    regressions.append(f"  new duplicate {label}: {name} ({old} -> {len(places)}): {', '.join(places)}")
        for d in sorted(set(w_cur) - set(w_ref)):
            regressions.append(f"  new wave-prefixed dir: {d}")
        if regressions:
            print(f"rust-dedup: FAIL ({len(regressions)} regression(s) vs {args.diff}):", file=sys.stderr)
            for line in regressions[:40]:
                print(line, file=sys.stderr)
            if len(regressions) > 40:
                print(f"  ... and {len(regressions) - 40} more", file=sys.stderr)
            return 1
        print(
            f"rust-dedup: PASS vs {args.diff} "
            f"(delta structs={dup_count(s_cur)-dup_count(s_ref):+d}, "
            f"consts={dup_count(c_cur)-dup_count(c_ref):+d}, "
            f"externs={dup_count(e_cur)-dup_count(e_ref):+d}, "
            f"wave_dirs={len(w_cur)-len(w_ref):+d})"
        )
        return 0

    if args.strict:
        failed = check_clones(root, False)
        total = dup_count(s_cur) + dup_count(c_cur) + dup_count(e_cur) + len(w_cur)
        if total > 0:
            print("rust-dedup: STRICT FAIL: keep one definition of each name and import it in the other places", file=sys.stderr)
            for label, places in (("struct", s_cur), ("const", c_cur), ("extern", e_cur)):
                for name, at in sorted(places.items()):
                    if len(at) > 1:
                        print(f"  {label} {name}: {', '.join(at)}", file=sys.stderr)
            for d in w_cur:
                print(f"  wave-prefixed dir: {d}", file=sys.stderr)
            return 1
        crates = root / "rust/crates"
        orders = local_xid_orders(
            (p.relative_to(crates).as_posix(), p) for p in sorted(crates.glob("*/src/**/*.rs"))
        )
        if orders:
            print("rust-dedup: order transaction ids with sift_abi::xid: a local comparison is wrong for frozen ids", file=sys.stderr)
            print("\n".join(orders), file=sys.stderr)
            failed = 1
        return failed
    return 0


if __name__ == "__main__":
    sys.exit(main())
