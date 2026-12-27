#!/usr/bin/env bash
# src/areas.mk keeps a single build include definition (SIFT_INCDIRS and SIFT_INC) across PGXS, unit and host builds, without an unused SIFT_DIRS variable. Seconds, no server.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
T=$(mktemp -d "$([[ -d /dev/shm ]] && echo /dev/shm || echo "${TMPDIR:-/tmp}")/include-paths.XXXXXX") || exit 1
trap 'rm -rf "$T"' EXIT
bad=0
fail() { echo "FAIL: $*"; bad=1; }

eval_vars() {
	local dir=$1 var=$2
	shift 2
	make --no-print-directory -C "$REPO/$dir" -s "$@" \
		--eval="print-include-paths:; @printf 'SIFT_INCDIRS=%s\nSIFT_INC=%s\nFLAGS=%s\n' \"\$(SIFT_INCDIRS)\" \"\$(SIFT_INC)\" \"\$($var)\"" \
		print-include-paths
}

check_build() {
	local name=$1 dir=$2 var=$3 want_incdir=$4 want_inc=$5 want_flag=$6 target=$7
	shift 7
	local vars dry incdir inc flags
	vars=$(eval_vars "$dir" "$var" "$@") || { fail "$name: make variable probe failed"; return; }
	incdir=$(sed -n 's/^SIFT_INCDIRS=//p' <<<"$vars")
	inc=$(sed -n 's/^SIFT_INC=//p' <<<"$vars")
	flags=$(sed -n 's/^FLAGS=//p' <<<"$vars")
	[[ $incdir == "$want_incdir" ]] || fail "$name: SIFT_INCDIRS='$incdir' (want '$want_incdir')"
	[[ $inc == "$want_inc" ]] || fail "$name: SIFT_INC='$inc' (want '$want_inc')"
	[[ " $flags " == *" $want_flag "* ]] || fail "$name: $var missing '$want_flag': $flags"
	dry=$(make --no-print-directory -C "$REPO/$dir" -n -B "$@" "$target") || { fail "$name: dry build failed for $target"; return; }
	[[ " $dry " == *" $want_flag "* ]] || fail "$name: dry build missing '$want_flag': $dry"
	local want_re=${want_flag//./\\.}
	if grep -qE "(^|[[:space:]])${want_re}/[A-Za-z0-9_]+" <<<"$dry"; then
		fail "$name: dry build adds per-area include under $want_flag: $dry"
	fi
}

check_build pgxs . PG_CPPFLAGS \
	"include postgres/include shaders" "-I./include -I./postgres/include -I./shaders" "-I./include" \
	"$T/pgxs/postgres/rt/hooks.o" \
	SIFT_CCACHE=0 SIFT_BUILD_DIR="$T/pgxs"

check_build unit test/unit CFLAGS \
	"include postgres/include shaders" "-I../common/../../include -I../common/../../postgres/include -I../common/../../shaders" "-I../common/../../include" \
	"$T/unit/plain/core/bounds" \
	CCACHE= OUT="$T/unit"

check_build sqlite sqlite CFLAGS \
	"include postgres/include shaders" "-I../include -I../postgres/include -I../shaders" "-I../include" \
	"$T/sqlite/host/stubs.o" \
	B="$T/sqlite"

check_build mariadb mariadb CFLAGS \
	"include postgres/include shaders" "-I$REPO/include -I$REPO/postgres/include -I$REPO/shaders" "-I$REPO/include" \
	"$T/mariadb/sqhost/stubs.o" \
	OUT="$T/mariadb"

sift_dirs_refs=$(git -C "$REPO" grep -n -w SIFT_DIRS -- ':(exclude)scripts/test/include-paths.sh' || true)
[[ -z $sift_dirs_refs ]] || fail "SIFT_DIRS is still referenced: $sift_dirs_refs"

(( bad )) || echo "include-paths: ok"
exit "$bad"
