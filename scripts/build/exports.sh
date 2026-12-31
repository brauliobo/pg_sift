#!/usr/bin/env bash
# exports.sh ARCHIVE OUT MAJOR: the link options that export the Rust entry points of ARCHIVE and hide every other symbol of it, as the response file OUT (its symbol list is OUT.symbols).
# `#[pg_entry]` defines a symbol sift.export.NAME for each C symbol NAME that PostgreSQL looks up by name: nothing references NAME, so the linker needs -u to take it from the archive.
# The archive holds the struct layouts of one PostgreSQL major, and names it in the symbol sift.pg.MAJOR: another one is refused here, before it can crash a server.
#   exports.sh --selftest
set -euo pipefail
export LC_ALL=C

link_options() {
	local archive=$1 out=$2 major=$3 built list=$2.symbols names=(-gP --defined-only) prefix='' t
	[[ $(uname) != Darwin ]] || { names=(-gUP --no-llvm-bc); prefix=_; }
	t=$(mktemp -d); trap "rm -rf '$t'" RETURN
	"${NM:-nm}" "${names[@]}" "$archive" 2>"$t/err" | awk 'NF >= 2 { print $1 }' | sort -u >"$t/all" || { cat "$t/err" >&2; return 1; }
	built=$(sed -n "s/^${prefix}sift\.pg\.//p" "$t/all" | xargs)
	[[ $built == "$major" ]] || { echo "exports: $archive was built for PostgreSQL ${built:-(unknown)}, not $major: build one for each major" >&2; return 1; }
	sed -n "s/^${prefix}sift\.export\./$prefix/p" "$t/all" | sort -u >"$t/entries"
	comm -23 "$t/entries" "$t/all" >"$t/undefined"
	[[ ! -s $t/undefined ]] || { sed 's/^/exports: marked but not defined: /' "$t/undefined" >&2; return 1; }
	{ echo "${prefix}_R*"; comm -23 "$t/all" "$t/entries" | grep -v "^${prefix}_R" || :; } >"$t/hidden"
	if [[ $(uname) == Darwin ]]; then
		cp "$t/hidden" "$list"
		echo "-Wl,-unexported_symbols_list,$list" >"$t/options"
	else
		{ echo '{ local:'; sed 's/$/;/; /\*;$/!s/\(.*\);/"\1";/' "$t/hidden"; echo '};'; } >"$list"
		printf '%s\n' -Wl,--undefined-version "-Wl,--version-script=$list" >"$t/options"
	fi
	sed 's/^/-Wl,-u,/' "$t/entries" >>"$t/options"
	mv "$t/options" "$out"
}

selftest() {
	local t cc=${CC:-cc} exported=(-D --defined-only); t=$(mktemp -d); trap "rm -rf '$t'" EXIT
	[[ $(uname) != Darwin ]] || exported=(-gU)
	printf '%s\n' '#define STR2(x) #x' '#define STR(x) STR2(x)' '#define MARK(n) char mark_##n __asm__(STR(__USER_LABEL_PREFIX__) "sift.export." #n) = 0;' >"$t/mark.h"
	printf '#include "mark.h"\nchar major __asm__(STR(__USER_LABEL_PREFIX__) "sift.pg.18") = 0;\n' >"$t/major.c"
	printf '#include "mark.h"\nint sift_entry(void) { return 1; }\nMARK(sift_entry)\n' >"$t/entry.c"
	printf 'int sift_internal(void) { return 2; }\n' >"$t/internal.c"
	printf 'extern int sift_internal(void);\nint c_entry(void) { return sift_internal(); }\n' >"$t/c.c"
	printf '#include "mark.h"\nMARK(sift_absent)\n' >"$t/absent.c"
	(cd "$t" && $cc -fPIC -c entry.c internal.c c.c absent.c major.c && ar rcs ok.a entry.o internal.o major.o && ar rcs bad.a absent.o major.o && ar rcs old.a entry.o internal.o)
	link_options "$t/ok.a" "$t/ok.rsp" 18
	$cc -shared -fPIC -o "$t/ok.so" "$t/c.o" "$t/ok.a" "@$t/ok.rsp"
	[[ $(nm "${exported[@]}" "$t/ok.so" | awk '{ sub(/^_/, "", $NF); print $NF }' | grep -E '^(c_|sift)' | sort | xargs) == 'c_entry sift_entry' ]] ||
		{ echo 'exports selftest: the library must export its C symbols and the marked entry, nothing else'; nm "${exported[@]}" "$t/ok.so"; return 1; }
	! link_options "$t/bad.a" "$t/bad.rsp" 18 2>/dev/null || { echo 'exports selftest: a marker without its symbol was accepted'; return 1; }
	! link_options "$t/ok.a" "$t/other.rsp" 17 2>/dev/null || { echo 'exports selftest: an archive for PostgreSQL 18 was accepted for 17'; return 1; }
	! link_options "$t/old.a" "$t/old.rsp" 18 2>/dev/null || { echo 'exports selftest: an archive that names no major was accepted'; return 1; }
	echo 'exports selftest: ok'
}

case ${1:-} in
	--selftest) selftest ;;
	*) link_options "${1:?usage: exports.sh ARCHIVE OUT MAJOR}" "${2:?usage: exports.sh ARCHIVE OUT MAJOR}" "${3:?usage: exports.sh ARCHIVE OUT MAJOR}" ;;
esac
