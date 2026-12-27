#!/usr/bin/env bash
# The stubs of the server symbols a standalone harness reaches and never runs (test/unit AUTOSTUB, test/fuzz f2granule), from the undefined references of a failed link (LOG):
#   OUT.c       a function that names itself on stderr and traps, and a variable of the server (its global state: PG_exception_stack, error_context_stack, the memory contexts, the
#               buffer pool) as zeroed bytes of its size in the server, as the server holds it before it is set
#   OUT.vars.c  a variable of sift, of the type its header declares, zeroed
# Refuses to generate a trapping stub for any symbol defined in this tree (src/, test/unit/lib/, or test fixtures).
# A trapping function in place of a variable would be read as data or jumped through.
#   test/common/autostub.sh [--index INDEX] LOG OUT.c
#   test/common/autostub.sh --build-index INDEX
set -euo pipefail
mode=stub
index=${AUTOSTUB_INDEX:-}
case ${1:-} in
--build-index)
	mode=index
	index=$2
	log='' out='' vars=''
	;;
--index)
	index=$2
	log=$3 out=$4 vars=${4%.c}.vars.c
	;;
*)
	log=$1 out=$2 vars=${2%.c}.vars.c
	;;
esac
root=$(cd "$(dirname "$0")/../.." && pwd)
pg_bin=$("${PG_CONFIG:-pg_config}" --bindir)/postgres

python3 -I - "$mode" "$index" "$log" "$root" "$out" "$vars" "$pg_bin" <<'PY'
import json, os, re, subprocess, sys

mode, index_path, log_path, root, out_path, vars_path, pg_bin = sys.argv[1:8]
header_roots = (
    os.path.join(root, "include"),
    os.path.join(root, "postgres", "include"),
)
c_roots = (
    os.path.join(root, "postgres"),
    os.path.join(root, "test", "unit", "lib"),
)

ext_re = re.compile(r"^extern [^(\n]*\b([A-Za-z_][A-Za-z0-9_]*)\b *(?:\[[^]]*\])* *;", re.MULTILINE)
tls_re = re.compile(r"\b(_Thread_local|__thread)\b")
main_re = re.compile(r"(?m)^(?:int\s+)?main\s*\(")
pg_two_line_re = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)\s*\(")
single_line_re = re.compile(r"^(?:[A-Za-z_][A-Za-z0-9_*\s]+?)\b([A-Za-z_][A-Za-z0-9_]*)\s*\(")
skip_prefix_re = re.compile(r"^(?:static|extern|typedef)\b")
static_re = re.compile(r"\bstatic\b")
hdr_skip_re = re.compile(r"\b(?:static|extern|typedef)\b")


def find_defs_in_file(txt, need_set=None, need_re=None):
    lines = txt.splitlines()
    n = len(lines)
    found = set()
    for i, line in enumerate(lines):
        if not line or line[0] in " \t#/*}":
            continue
        if need_re is not None and not need_re.search(line):
            continue
        # PG two-line style: col-0 name(
        m = pg_two_line_re.match(line)
        if m:
            sym = m.group(1)
            if need_set is None or sym in need_set:
                j = i - 1
                while j >= 0 and not lines[j].strip():
                    j -= 1
                if j >= 0:
                    prev = lines[j].strip()
                    if prev and not prev.endswith((";", ",", "{", "}", "\\", ":")) and not prev.startswith(("#", "//", "/*", "*")):
                        hdr = " ".join(lines[max(0, j - 1):j + 1])
                        if not hdr_skip_re.search(hdr):
                            found.add(sym)
            continue
        # Single-line or multi-line header style: RetType [*]name(args...) {
        if line.rstrip().endswith(";") or skip_prefix_re.match(line):
            continue
        m2 = single_line_re.match(line)
        if m2:
            sym = m2.group(1)
            if (need_set is None or sym in need_set) and not static_re.search(line):
                # Look ahead for '{' before ';'
                tail = "\n".join(lines[i:min(n, i + 8)])
                pos_semi = tail.find(";")
                pos_brace = tail.find("{")
                if pos_brace != -1 and (pos_semi == -1 or pos_brace < pos_semi):
                    found.add(sym)
    return found


def scan_weak_traps():
    common_dir = os.path.join(root, "test", "common")
    weak_traps = []
    for f in sorted(os.listdir(common_dir)):
        if not f.endswith(".c"):
            continue
        p = os.path.join(common_dir, f)
        txt = open(p, errors="replace").read()
        for m in re.finditer(
            r"__attribute__\s*\(\(\s*weak\s*\)\)[^;{]*\b([A-Za-z_][A-Za-z0-9_]*)\s*\([^;{]*\)\s*\{([^}]*)\}",
            txt,
            re.S,
        ):
            sym, body = m.group(1), m.group(2)
            if re.search(r"\b(?:pgshim_unreached|__builtin_trap|abort)\b", body):
                weak_traps.append([f"test/common/{f}", sym])
    return weak_traps


def scan_pg_syms():
    pg_data = {}
    pg_all = set()
    nm = subprocess.run(["nm", "-D", "-S", "--defined-only", pg_bin], capture_output=True, text=True, check=True)
    for line in nm.stdout.splitlines():
        parts = line.split()
        if len(parts) == 4:
            pg_all.add(parts[3])
            if parts[2] in ("B", "D", "R", "b", "d", "r", "V"):
                pg_data[parts[3]] = parts[1]
        elif len(parts) == 3:
            pg_all.add(parts[2])
    return pg_data, pg_all


def build_index():
    weak_traps = scan_weak_traps()
    pg_data, pg_all = scan_pg_syms()

    var_decls = {}
    for hroot in header_roots:
        if not os.path.isdir(hroot):
            continue
        for cur, dirs, files in os.walk(hroot):
            dirs.sort()
            for f in sorted(files):
                if not f.endswith(".h"):
                    continue
                p = os.path.join(cur, f)
                txt = open(p, errors="replace").read()
                if "extern " not in txt:
                    continue
                rel_h = os.path.relpath(p, hroot)
                for m in ext_re.finditer(txt):
                    s = m.group(1)
                    if s not in var_decls:
                        tls_m = tls_re.search(m.group(0))
                        var_decls[s] = [rel_h, tls_m.group(1) if tls_m else ""]

    in_tree = {}
    # 1. postgres/ and test/unit/lib/ (always in-tree)
    for base in c_roots:
        if not os.path.isdir(base):
            continue
        for cur, dirs, files in os.walk(base):
            dirs.sort()
            for f in sorted(files):
                if not f.endswith(".c"):
                    continue
                p = os.path.join(cur, f)
                txt = open(p, errors="replace").read()
                rel = os.path.relpath(p, root)
                for s in find_defs_in_file(txt):
                    in_tree.setdefault(s, []).append(rel)

    # 2. Fixture .c files in test/unit/ (non-main) and test/common/cpushim.c (exclude PG server symbols)
    fixture_files = []
    unit_root = os.path.join(root, "test", "unit")
    unit_lib = os.path.abspath(os.path.join(unit_root, "lib"))
    for cur, dirs, files in os.walk(unit_root):
        dirs.sort()
        if os.path.abspath(cur) == unit_lib:
            dirs[:] = []
            continue
        for f in sorted(files):
            if f.endswith(".c"):
                fixture_files.append(os.path.join(cur, f))
    cpushim = os.path.join(root, "test", "common", "cpushim.c")
    if os.path.isfile(cpushim):
        fixture_files.append(cpushim)

    for p in fixture_files:
        txt = open(p, errors="replace").read()
        if main_re.search(txt):
            continue
        rel = os.path.relpath(p, root)
        for s in find_defs_in_file(txt):
            if s not in pg_all:
                in_tree.setdefault(s, []).append(rel)

    for s in in_tree:
        in_tree[s] = sorted(set(in_tree[s]))

    return {
        "weak_traps": weak_traps,
        "pg_data": pg_data,
        "var_decls": var_decls,
        "in_tree": in_tree,
    }


def write_index_atomic(path, data):
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    tmp = f"{path}.tmp.{os.getpid()}"
    with open(tmp, "w") as fh:
        json.dump(data, fh, separators=(",", ":"))
    os.replace(tmp, path)


if mode == "index":
    data = build_index()
    write_index_atomic(index_path, data)
    sys.exit(0)

target = os.path.basename(out_path[:-8] if out_path.endswith(".stubs.c") else out_path)

# Parse undefined symbols from GNU ld, ld.lld, mold, and Apple ld logs.
syms = set()
with open(log_path, errors="replace") as fh:
    for line in fh:
        for m in re.finditer(r"undefined (?:reference to [`']|symbol: )([A-Za-z_][A-Za-z0-9_]*)", line):
            syms.add(m.group(1))
        m_mac = re.search(r'"_([A-Za-z_][A-Za-z0-9_]*)", referenced from:', line)
        if m_mac:
            syms.add(m_mac.group(1))
syms = sorted(syms)

if index_path:
    if not os.path.isfile(index_path):
        data = build_index()
        write_index_atomic(index_path, data)
    else:
        with open(index_path) as fh:
            data = json.load(fh)
    weak_traps = data["weak_traps"]
    pg_data = data["pg_data"]
    all_var_decls = data["var_decls"]
    all_in_tree = data["in_tree"]
    var_decls = {s: tuple(all_var_decls[s]) for s in syms if s not in pg_data and s in all_var_decls}
    in_tree = {s: all_in_tree[s] for s in syms if s not in pg_data and s not in var_decls and s in all_in_tree}
else:
    weak_traps = scan_weak_traps()
    pg_data, pg_all = scan_pg_syms()
    var_decls = {}
    non_pg_data = [s for s in syms if s not in pg_data]
    if non_pg_data:
        sym_pat = re.compile(r"\b(?:" + "|".join(re.escape(s) for s in non_pg_data) + r")\b")
        for hroot in header_roots:
            if not os.path.isdir(hroot):
                continue
            for cur, dirs, files in os.walk(hroot):
                dirs.sort()
                for f in sorted(files):
                    if not f.endswith(".h"):
                        continue
                    p = os.path.join(cur, f)
                    txt = open(p, errors="replace").read()
                    if not sym_pat.search(txt):
                        continue
                    rel_h = os.path.relpath(p, hroot)
                    for m in ext_re.finditer(txt):
                        s = m.group(1)
                        if s in non_pg_data and s not in var_decls:
                            tls_m = tls_re.search(m.group(0))
                            var_decls[s] = (rel_h, tls_m.group(1) if tls_m else "")

    in_tree = {}
    fn_syms = [s for s in syms if s not in pg_data and s not in var_decls]
    if fn_syms:
        need_set = set(fn_syms)
        need_re = re.compile(r"\b(?:" + "|".join(re.escape(s) for s in fn_syms) + r")\b")
        for base in c_roots:
            if not os.path.isdir(base):
                continue
            for cur, dirs, files in os.walk(base):
                dirs.sort()
                for f in sorted(files):
                    if not f.endswith(".c"):
                        continue
                    p = os.path.join(cur, f)
                    txt = open(p, errors="replace").read()
                    if not need_re.search(txt):
                        continue
                    rel = os.path.relpath(p, root)
                    for s in find_defs_in_file(txt, need_set, need_re):
                        in_tree.setdefault(s, []).append(rel)

        fixture_files = []
        unit_root = os.path.join(root, "test", "unit")
        unit_lib = os.path.abspath(os.path.join(unit_root, "lib"))
        for cur, dirs, files in os.walk(unit_root):
            dirs.sort()
            if os.path.abspath(cur) == unit_lib:
                dirs[:] = []
                continue
            for f in sorted(files):
                if f.endswith(".c"):
                    fixture_files.append(os.path.join(cur, f))
        cpushim = os.path.join(root, "test", "common", "cpushim.c")
        if os.path.isfile(cpushim):
            fixture_files.append(cpushim)

        for p in fixture_files:
            txt = open(p, errors="replace").read()
            if not need_re.search(txt):
                continue
            if main_re.search(txt):
                continue
            rel = os.path.relpath(p, root)
            for s in find_defs_in_file(txt, need_set, need_re):
                if s not in pg_all:
                    in_tree.setdefault(s, []).append(rel)

if weak_traps:
    sys.stderr.write("autostub: refusing weak trapping stub(s) in shared test/common shims:\n")
    for rel, sym in weak_traps:
        sys.stderr.write(f"  {sym} (defined weak in {rel})\n")
    sys.stderr.write(
        "Link the defining source file instead, or declare an explicit non-weak double in the target's own stubs.c.\n"
    )
    sys.exit(1)

if in_tree:
    sys.stderr.write(f"autostub: refusing to stub in-tree symbol(s) for {target}:\n")
    for s in sorted(in_tree):
        files_str = ", ".join(sorted(set(in_tree[s])))
        sys.stderr.write(f"  {s} (defined in {files_str})\n")
    sys.stderr.write(
        "Add the defining source file(s) to this target's object list "
        "(e.g. LIB_<target>, FX_<target>, F2SRC, or shared rules.mk lists) "
        "instead of letting autostub generate a trapping stub.\n"
    )
    sys.exit(1)

with open(out_path, "w") as out_f, open(vars_path, "w") as vars_f:
    out_f.write("extern long write(int, const void *, unsigned long);\n")
    vars_f.write('#include "postgres.h"\n')
    for s in syms:
        if s in pg_data:
            out_f.write(f"unsigned char {s}[0x{pg_data[s]}] __attribute__((aligned(16)));\n")
        elif s in var_decls:
            rel_h, tls = var_decls[s]
            tls_prefix = f"{tls} " if tls else ""
            vars_f.write(f'#include "{rel_h}"\n{tls_prefix}__typeof__({s}) {s};\n')
        else:
            out_f.write(
                f'void {s}(void) {{ write(2, "autostub: {s} reached\\n", '
                f'sizeof("autostub: {s} reached\\n") - 1); __builtin_trap(); }}\n'
            )
PY
