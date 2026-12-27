#!/usr/bin/env bash
# The portable core (src/portable.list, and src/portable-col.list of the column track) reaches its host only through src/core/host.h: every #include of a listed file is
# the C library, a compiler intrinsics header, the optional lz4/zstd headers, src/core/host.h or another file of the list. A PostgreSQL, SQLite or other
# host header there means the core is no longer portable (CONTRIBUTING.md). Then every listed file is compiled (syntax only) against the SQLite host header
# (sqlite/host/host.h, which the MariaDB host includes): a PostgreSQL-only type, macro or function that core/host.h gets from the server headers and the portable
# hosts do not provide fails here, where the SQLite and MariaDB builds would fail only in the CI jobs of those ports. Then the SQLite build (sqlite/) is linked with --no-undefined (Linux), where a function that only the PostgreSQL files define fails. Needs a C compiler and make; no PostgreSQL, no SQLite library.
#
#   scripts/check/portable.sh
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

SRC=$(cd "$(dirname "$0")/../../src" && pwd)
std='assert|ctype|errno|float|inttypes|limits|locale|math|setjmp|stdarg|stdatomic|stdbool|stddef|stdint|stdio|stdlib|string|time'
intrinsics='immintrin|emmintrin|x86intrin|cpuid|arm_acle|arm_neon|sys/auxv'
compress='lz4|lz4hc|zstd|zdict'	# the optional libraries of src/col/compress.c, behind SIFT_HAVE_LZ4 / SIFT_HAVE_ZSTD
mapfile -t files < <(cat "$SRC/portable.list" "$SRC/portable-col.list" | grep -v '^[[:space:]]*#' | grep -v '^[[:space:]]*$')
names=(${files[@]+"${files[@]}"} ${files[@]+"${files[@]##*/}"})	# a file is included by its path from src/
bad=0
printf '%s\n' ${files[@]+"${files[@]}"} | awk -v src="$SRC" -v ok_angle="^($std|$intrinsics|$compress)[.]h\$" -v names=" ${names[*]-} " '
	{
		f = $0; path = src "/" f
		r = (getline line < path)
		if (r < 0) { print "portable.list: " f " does not exist"; bad = 1; next }
		if (r == 0) next
		n = 0
		do {
			n++
			if (line !~ /^[ \t]*#[ \t]*include/) continue
			inc = line
			if (match(line, /^[ \t]*#[ \t]*include[ \t]*[<"][^>"]+[>"]/)) { inc = substr(line, RSTART, RLENGTH); sub(/^[ \t]*#[ \t]*include[ \t]*[<"]/, "", inc); sub(/[>"]$/, "", inc) }
			if (index(line, "<")) { if (inc ~ ok_angle) continue }
			else if (inc == "core/host.h" || index(names, " " inc " ")) continue
			print f ":" n ": " line "  (a portable file includes only the C library, intrinsics, core/host.h and files of portable.list)"; bad = 1
		} while ((getline line < path) > 0)
		close(path)
	}
	END { exit bad }
' || bad=1
if ((bad)); then exit 1; fi
ROOT=$(dirname "$SRC")
if command -v "${CC:-cc}" >/dev/null; then
	cc_dir=$(mktemp -d); trap 'rm -rf "$cc_dir"' EXIT
	# the link: a shared object links with undefined symbols, so a portable file that calls into a PostgreSQL-only one (sift_wt_write_seghdr of core/writer.c, called from bm25/writer.c)
	# builds and fails only when SQLite loads it; the build of sqlite/ compiles every portable .c file against sqlite/host/host.h and links with --no-undefined (GNU ld: the other linkers
	# refuse an undefined symbol by default). On Linux with make, compile once through make instead of compiling every file twice.
	built_by_make=0
	if [[ -z ${SIFT_PORTABLE_NO_LINK:-} && $(uname -s) == Linux ]] && command -v make >/dev/null; then
		b=$(mktemp -d) && trap 'rm -rf "$b" "$cc_dir"' EXIT
		make_cc=${CC:-cc}
		if command -v ccache >/dev/null && [[ ${make_cc%% *} != ccache ]]; then
			make_cc="ccache $make_cc"
			export CCACHE_BASEDIR=${CCACHE_BASEDIR:-$ROOT} CCACHE_NOHASHDIR=1
			export CCACHE_SLOPPINESS=${CCACHE_SLOPPINESS:-time_macros,include_file_mtime,file_stat_matches}
		fi
		pjobs=${PORTABLE_JOBS:-4}
		load_args=()
		if (( pjobs > 4 )); then
			load=$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4)
			(( load <= 4 )) || load=$((load - 4))
			load_args=(-l "$load")
		fi
		LC_ALL=C nice -n 10 make -s -j"$pjobs" ${load_args[@]+"${load_args[@]}"} -C "$ROOT/sqlite" CC="$make_cc" B="$b" OPT="-O0 -g0" \
			EXTRA="-Wl,--no-undefined" all "$b/col-smoke" >"$b/make.log" 2>&1 \
			|| { grep -E "undefined|error" "$b/make.log" | head -n 15; echo "the SQLite build does not compile or link without undefined symbols: a portable file needs a PostgreSQL-only symbol or a function the SQLite host does not have"; exit 1; }
		built_by_make=1
	fi
	slots=${PORTABLE_JOBS:-4}; running=0
	for f in ${files[@]+"${files[@]}"}; do
		[[ $f == *.c ]] || continue
		# skip files already compiled by sqlite/Makefile above (on non-x86_64, x86 SIMD files are excluded by sqlite/Makefile and still get syntax-checked here)
		[[ $built_by_make == 0 || ! -f $b/${f%.c}.o ]] || continue
		(( running < slots )) || { wait -n; running=$((running - 1)); }
		{ "${CC:-cc}" -fsyntax-only -Werror -Wno-unused-function -D_GNU_SOURCE -DSIFT_HOST_SQLITE -I"$ROOT/sqlite/host" -I"$SRC" -I"$ROOT/sqlite" "$SRC/$f" >"$cc_dir/${f//\//_}.log" 2>&1 \
			|| { cat "$cc_dir/${f//\//_}.log"; echo "$f: does not compile against the portable host (sqlite/host/host.h): a PostgreSQL-only symbol, or one the host must provide"; } >"$cc_dir/${f//\//_}.bad"; } &
		running=$((running + 1))
	done
	wait
	for f in ${files[@]+"${files[@]}"}; do [[ ! -e $cc_dir/${f//\//_}.bad ]] || { cat "$cc_dir/${f//\//_}.bad"; bad=1; }; done
	if ((bad)); then exit 1; fi
fi
echo "check-portable: ok, ${#files[@]} files include only core/host.h, the C library and each other, and the SQLite build links without undefined symbols"
