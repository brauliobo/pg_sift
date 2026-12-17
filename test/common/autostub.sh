#!/usr/bin/env bash
# The stubs of the server symbols a standalone harness reaches and never runs (test/unit AUTOSTUB, test/fuzz f2granule), from the undefined references of a failed link (LOG):
#   OUT.c       a function that names itself on stderr and traps, and a variable of the server (its global state: PG_exception_stack, error_context_stack, the memory contexts, the
#               buffer pool) as zeroed bytes of its size in the server, as the server holds it before it is set
#   OUT.vars.c  a variable of sift, of the type its header declares, zeroed
# Refuses to stub internal functions shared via a same-directory *_int.h split header (unless the test object itself mocks that defining file).
# A trapping function in place of a variable would be read as data or jumped through.
#   test/common/autostub.sh LOG OUT.c
set -euo pipefail
log=$1 out=$2 vars=${2%.c}.vars.c
src=$(cd "$(dirname "$0")/../../src" && pwd)

python3 -I - "$log" "$src" "$out" <<'PY'
import glob, os, re, subprocess, sys

log_path, src_root, out_path = sys.argv[1], sys.argv[2], sys.argv[3]
target = os.path.basename(out_path[:-8] if out_path.endswith(".stubs.c") else out_path)
test_obj = out_path[:-8] + ".o" if out_path.endswith(".stubs.c") else ""

refs = {}  # dir -> {sym: caller_rel}
cur_src = None
for line in open(log_path, errors="replace"):
    m_src = re.search(r"src/([A-Za-z0-9_/.-]+\.[ch]):", line)
    if m_src:
        cur_src = m_src.group(1)
    else:
        m_obj = re.search(r"/(?:obj|lib)/([A-Za-z0-9_/.-]+)\.o:", line)
        if m_obj:
            cur_src = m_obj.group(1) + ".c"
        elif ".o:" in line:
            cur_src = None
    m_sym = re.search(r"undefined (?:reference to [`']|symbol: )([A-Za-z0-9_]+)", line)
    if m_sym and cur_src:
        refs.setdefault(os.path.dirname(cur_src), {}).setdefault(m_sym.group(1), cur_src)

def nonstatic_defs(path):
    lines = open(path, errors="replace").read().splitlines()
    found = set()
    for i in range(1, len(lines)):
        m = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)\(", lines[i])
        if m and lines[i - 1].strip() and not lines[i - 1].rstrip().endswith((";", ",", "{", "}", "\\")):
            if not lines[i - 1].lstrip().startswith("static"):
                found.add(m.group(1))
    return found

mocked = None
def test_defined_syms():
    global mocked
    if mocked is None:
        mocked = set()
        if test_obj and os.path.exists(test_obj):
            p = subprocess.run(["nm", "--defined-only", test_obj], capture_output=True, text=True)
            for l in p.stdout.splitlines():
                parts = l.split()
                if len(parts) == 3 and parts[1] in ("T", "W"):
                    mocked.add(parts[2])
    return mocked

bad = []
for d, sym_map in sorted(refs.items()):
    hdrs = sorted(glob.glob(os.path.join(src_root, d, "*_int.h")))
    if not hdrs:
        continue
    hdr_of = {}
    for h in hdrs:
        rel_h = os.path.relpath(h, src_root)
        txt = open(h, errors="replace").read()
        for m in re.finditer(r"\bextern\b[^;]*?\b([A-Za-z_][A-Za-z0-9_]*)\s*\(", txt):
            hdr_of.setdefault(m.group(1), rel_h)
    hits = sorted(set(sym_map) & set(hdr_of))
    if not hits:
        continue
    def_of = {}
    file_defs = {}
    for c in sorted(glob.glob(os.path.join(src_root, d, "*.c"))):
        rel_c = os.path.relpath(c, src_root)
        fdefs = nonstatic_defs(c)
        file_defs[rel_c] = fdefs
        for fn in fdefs:
            def_of.setdefault(fn, rel_c)
    for s in hits:
        def_c = def_of.get(s)
        if not def_c:
            continue
        if file_defs[def_c] & test_defined_syms():
            continue
        bad.append((s, def_c, hdr_of[s], sym_map[s]))

if bad:
    sys.stderr.write(f"autostub: refusing to stub internal split-source symbol(s) for {target}:\n")
    for s, def_c, hdr, caller in bad:
        sys.stderr.write(f"  {s} (defined in src/{def_c}, declared in src/{hdr}, referenced by src/{caller})\n")
    sys.stderr.write(
        "Add the defining source file(s) to this binary's source list "
        "(e.g. F2SRC, F2_CUBE_READ, or LIB_<target>), not to the stub list.\n"
    )
    sys.exit(1)
PY

syms=$(grep -o "undefined reference to \`[A-Za-z0-9_]*'" "$log" | sed "s/.*\`//; s/'//" | sort -u)
data=$(nm -D -S --defined-only "$(pg_config --bindir)/postgres" | awk 'NF == 4 && $3 ~ /^[BDRbdrV]$/ { print $4, $2 }')
echo 'extern long write(int, const void *, unsigned long);' >"$out"
echo '#include "postgres.h"' >"$vars"
for s in $syms; do
	size=$(awk -v s="$s" '$1 == s { print $2 }' <<<"$data")
	decl=$(grep -rHE --include='*.h' "^extern [^(]*\\b$s\\b *(\\[[^]]*\\])* *;" "$src" | head -1 || true)
	header=${decl%%:*}
	tls=$(grep -oE '\b(_Thread_local|__thread)\b' <<<"${decl#*:}" | head -1 || true)
	if [[ -n $size ]]; then
		echo "unsigned char $s[0x$size] __attribute__((aligned(16)));" >>"$out"
	elif [[ -n $header ]]; then
		printf '#include "%s"\n%s__typeof__(%s) %s;\n' "${header#"$src"/}" "${tls:+$tls }" "$s" "$s" >>"$vars"
	else
		echo "void $s(void) { write(2, \"autostub: $s reached\\n\", sizeof(\"autostub: $s reached\\n\") - 1); __builtin_trap(); }" >>"$out"
	fi
done
