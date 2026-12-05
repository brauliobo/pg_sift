#!/usr/bin/env bash
# The stubs of the server symbols a standalone harness reaches and never runs (test/unit AUTOSTUB, test/fuzz f2granule), from the undefined references of a failed link (LOG):
#   OUT.c       a function that names itself on stderr and traps, and a variable of the server (its global state: PG_exception_stack, error_context_stack, the memory contexts, the
#               buffer pool) as zeroed bytes of its size in the server, as the server holds it before it is set
#   OUT.vars.c  a variable of sift, of the type its header declares, zeroed
# A trapping function in place of a variable would be read as data or jumped through.
#   test/common/autostub.sh LOG OUT.c
set -euo pipefail
log=$1 out=$2 vars=${2%.c}.vars.c
syms=$(grep -o "undefined reference to \`[A-Za-z0-9_]*'" "$log" | sed "s/.*\`//; s/'//" | sort -u)
data=$(nm -D -S --defined-only "$(pg_config --bindir)/postgres" | awk 'NF == 4 && $3 ~ /^[BDRbdrV]$/ { print $4, $2 }')
src=$(cd "$(dirname "$0")/../../src" && pwd)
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
