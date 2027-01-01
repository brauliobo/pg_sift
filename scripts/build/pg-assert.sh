#!/usr/bin/env bash
# PostgreSQL built from source with assertions and memory debugging, for the `assert` and `valgrind` CI lanes (docs/SAFETY.md). A
# distribution server has none of it: --enable-cassert implies MEMORY_CONTEXT_CHECKING (palloc overruns and double frees are caught at
# pfree, which ASan cannot see inside a chunk), CLOBBER_FREED_MEMORY (freed memory is overwritten, so a use after free reads garbage) and
# RANDOMIZE_ALLOCATED_MEMORY (new memory is not zero, so a missing palloc0 shows; the one of the three that needs a -D) and CATCACHE_FORCE_RELEASE (a catalog cache
# entry is freed when its last reference goes, so a syscache tuple used after ReleaseSysCache reads freed memory; also a -D). debug_discard_caches, which cassert enables as a
# setting, reloads the relcache entries (tests cache_discard, verify_relcache). The --valgrind
# variant adds USE_VALGRIND, which makes the memory contexts tell valgrind about every chunk (src/backend/utils/mmgr/memdebug.c).
#
#   scripts/build/pg-assert.sh [--valgrind] [--inject] [--major 17|18|19]     builds when missing and prints the prefix on stdout (make pg-assert)
#
# --inject: a prefix of its own (<version>-assert-inject) built with --enable-injection-points, with the injection_points test module installed (the TAP tests that stop a
# worker at a named point of its code, no sleeps: test/t/*inject*)
#
# ICU is built in (the locale tests, the "en-x-icu" collation and the nondeterministic ones need it), and LZ4 (the fixture of bm25/build_eff).
# The pinned minors are the ones of the distribution server this was written against (18.7; 17.11 for the 17 branch, 19.0 for the 19 one), the tarball is
# checked against the sha256 below. Prefix: $SIFT_PG_CACHE (default ${XDG_CACHE_HOME:-~/.cache}/sift/pg)/<version>-assert[-valgrind][-inject]-<recipe>; the
# tarballs are kept in $SIFT_PG_CACHE/src. A build takes about five minutes (nice, 4 jobs, the install and the contrib modules too); it is not repeated while the recipe (version,
# flags) is the same, and concurrent callers wait for each other. The prefix has the pgxs tree, pg_regress, the TAP perl modules, the
# contrib modules the tests use and share/valgrind.supp (src/tools/valgrind.supp of the same tree). Needs: curl, bzip2, gcc, make, flex, bison, perl.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
source "$(dirname "$0")/ccache-env.sh"

declare -A VERSION=([19]=19.0 [18]=18.7 [17]=17.11)
declare -A SHA256=([18.7]=441dfae4280cae3e0425e5f876f80559fb0731c140f1aae22b3e5a54d0411bfd [17.11]=dd27f2b3c59e73ed14aa3324901242bf69a032a6347805f274e6260322d42979 [19.0]=a89fd70efbad6a08c7dbed8d4872e3af30170d9e5ca9dc7906523be95b4e692d)
CONTRIB="amcheck pg_walinspect pg_buffercache dblink pg_visibility pageinspect pg_surgery pgstattuple pg_stat_statements fuzzystrmatch file_fdw"

VALGRIND=${PG_ASSERT_VALGRIND:-}
INJECT=${PG_ASSERT_INJECT:-}
MAJOR=${PG_ASSERT_MAJOR:-}
while (( $# )); do
	case $1 in
		--valgrind) VALGRIND=1 ;;
		--inject) INJECT=1 ;;
		--major) MAJOR=$2; shift ;;
		*) sed -n '2,15p' "$0"; exit 1 ;;
	esac
	shift
done
# the major of the server on PATH, if any (a builder without one gets 18)
[[ -n $MAJOR ]] || MAJOR=$( { pg_config --version 2>/dev/null || true; } | sed -n 's/^PostgreSQL \([0-9][0-9]*\).*/\1/p')
[[ -n ${VERSION[${MAJOR:-0}]:-} ]] || MAJOR=18
V=${PG_ASSERT_VERSION:-${VERSION[$MAJOR]}}
SUM=${PG_ASSERT_SHA256:-${SHA256[$V]:-}}
[[ -n $SUM ]] || { echo "pg-assert: no sha256 for PostgreSQL $V (PG_ASSERT_SHA256)" >&2; exit 1; }

CACHE=${SIFT_PG_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/sift/pg}
CPP="-DRANDOMIZE_ALLOCATED_MEMORY -DCATCACHE_FORCE_RELEASE${VALGRIND:+ -DUSE_VALGRIND}"
CFLAGS_="-O1 -ggdb -fno-omit-frame-pointer"
# RANDOMIZE_ALLOCATED_MEMORY writes its pattern byte by byte, 70% of the time of a test that plans many statements (every catalog scan allocates about 27 kB): the patch copies the same bytes in blocks
FILL_PATCH=$(cd "$(dirname "$0")" && pwd)/pg-assert-fill.patch
RECIPE="$V sha256=$SUM cassert debug tap icu lz4 CPPFLAGS=[$CPP] CFLAGS=[$CFLAGS_] contrib=[$CONTRIB]${INJECT:+ injection-points} fill=$("$(dirname "$0")/sha256.sh" "$FILL_PATCH" | cut -c1-64)"
# a recipe has a prefix of its own: a server another checkout runs from an older one stays
PREFIX=$CACHE/$V-assert${VALGRIND:+-valgrind}${INJECT:+-inject}-$("$(dirname "$0")/sha256.sh" <<<"$RECIPE" | cut -c1-8)

mkdir -p "$CACHE/src"
exec 9>"$CACHE/.lock"
flock 9
if [[ $(cat "$PREFIX/.recipe" 2>/dev/null) == "$RECIPE" ]]; then echo "$PREFIX"; exit 0; fi

[[ -z $VALGRIND ]] || [[ -e /usr/include/valgrind/memcheck.h || -e /usr/local/include/valgrind/memcheck.h ]] ||
	{ echo "pg-assert: valgrind/memcheck.h not found (install the valgrind development files)" >&2; exit 1; }
TARBALL=$CACHE/src/postgresql-$V.tar.bz2
if ! echo "$SUM  $TARBALL" | "$(dirname "$0")/sha256.sh" -c --quiet 2>/dev/null; then
	curl -fsSL -o "$TARBALL" "https://ftp.postgresql.org/pub/source/v$V/postgresql-$V.tar.bz2"
	echo "$SUM  $TARBALL" | "$(dirname "$0")/sha256.sh" -c --quiet
fi

WORK=$(mktemp -d "${SIFT_TMP:-/tmp}/sift-pg-assert-XXXXXX")
trap 'rm -rf "$WORK"' EXIT
{
	tar -xjf "$TARBALL" -C "$WORK"
	cd "$WORK/postgresql-$V"
	patch -s -F0 -p1 <"$FILL_PATCH"
	# IPC::Run, which --enable-tap-tests needs, comes from the cache scripts/run/tap.sh fills
	export PERL5LIB="${XDG_CACHE_HOME:-$HOME/.cache}/sift/perl5${PERL5LIB:+:$PERL5LIB}"
	rm -rf "$PREFIX"
	CPPFLAGS="$CPP" CFLAGS="$CFLAGS_" ./configure --prefix="$PREFIX" --enable-cassert --enable-debug --enable-tap-tests ${INJECT:+--enable-injection-points} \
		--with-icu --with-lz4 --without-readline --without-zlib >configure.log 2>&1 || { tail -n 20 configure.log; exit 1; }
	sift_make 4 "$PWD" -s >make.log 2>&1 || { tail -n 30 make.log; exit 1; }
	sift_make 4 "$PWD" -s install >/dev/null
	for c in $CONTRIB; do sift_make 4 "$PWD" -s -C "contrib/$c" install >/dev/null; done
	[[ -z $INJECT ]] || sift_make 4 "$PWD" -s -C src/test/modules/injection_points install >/dev/null
	install -D -m 644 src/tools/valgrind.supp "$PREFIX/share/valgrind.supp"
} >&2
echo "$RECIPE" >"$PREFIX/.recipe"
echo "$PREFIX"
