#!/usr/bin/env python3
"""Audit and ratchet-gate duplicate ABI/FFI definitions and wave prefixes in the src/ of sift-ffi and the sift-pg-* crates.

Modes:
  rust-dedup.py                Print summary counts of duplicates, wave dirs, and Rust-only no_mangle fns.
  rust-dedup.py --strict       Fail (exit 1) and list every place if any duplicate struct/const/extern or wave-prefixed dir exists.
  rust-dedup.py --diff <ref>   Integration gate: fail (exit 1) if HEAD introduces ANY new duplicate
                               struct/const/extern/helper or wave-prefixed directory compared to <ref>.
"""

import argparse
import collections
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from pg_leaves import rust_leaves
from rust_abi_tramp import leaf_imports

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


def scan_files(file_texts):
    structs, consts, externs = (collections.defaultdict(list) for _ in range(3))
    wave_dirs = set()

    for path, text in file_texts:
        rel = path.split("/src/", 1)[1]
        parts = pathlib.PurePosixPath(rel).parts
        if len(parts) > 1 and WAVE_DIR_RE.search(parts[0]):
            wave_dirs.add(parts[0])
        if "pg_leaf_calls!" in text:
            for item in leaf_imports(text, rel, "", int):
                externs[item[4]].append(path)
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
                    externs[m.group(1)].append(at)
                depth += s.count("{") - s.count("}")
                if depth <= 0:
                    in_extern = False
                continue
            if impl_type is not None:
                m = CONST_RE.match(line)
                if m:
                    consts[f"{impl_type}::{m.group(1)}"].append(at)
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
                structs[m.group(1)].append(at)
                continue
            m = CONST_RE.match(line)
            if m:
                consts[m.group(1)].append(at)

    return structs, consts, externs, sorted(wave_dirs)


def load_worktree():
    items = []
    for src in (ROOT / prefix for prefix in FFI_SRCS):
        items += [(p.relative_to(ROOT).as_posix(), p.read_text(errors="replace")) for p in sorted(src.rglob("*.rs"))]
    return items


def load_git_ref(ref):
    names = subprocess.check_output(
        ["git", "-C", str(ROOT), "ls-tree", "-r", "--name-only", ref, *FFI_SRCS],
        text=True,
    ).splitlines()
    rs_names = [n for n in names if n.endswith(".rs")]
    if not rs_names:
        return []
    proc = subprocess.Popen(
        ["git", "-C", str(ROOT), "cat-file", "--batch"],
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


def dup_count(places):
    return sum(len(v) - 1 for v in places.values())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--strict", action="store_true", help="Fail if any duplicate or wave dir remains")
    ap.add_argument("--diff", metavar="REF", help="Fail if worktree adds any duplicate/wave dir vs REF")
    args = ap.parse_args()

    s_cur, c_cur, e_cur, w_cur = scan_files(load_worktree())
    print(
        f"rust-dedup: dup_structs={dup_count(s_cur)} dup_consts={dup_count(c_cur)} "
        f"dup_externs={dup_count(e_cur)} wave_dirs={len(w_cur)}"
    )

    if args.diff:
        s_ref, c_ref, e_ref, w_ref = scan_files(load_git_ref(args.diff))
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
    return 0


if __name__ == "__main__":
    sys.exit(main())
