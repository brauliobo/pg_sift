#!/bin/sh
# Builds the extension and runs every test. Needs a C compiler, make and python3 whose sqlite3 module can load
# extensions and has FTS5; no root, nothing is installed.
#
#   ./test.sh                   portable-core include check (scripts/check/portable.sh), smoke test, baseline instruction check, the bounds-checked reader's unit tests (src/core/span.h), unit tests + contract tests + FTS5 differential on a synthetic corpus, the same with the scalar kernels forced
#                               (runtime switch) and with the vector-free build (make SIMD=none) (about 40 s)
#   SIFT_SANITIZE=1 ./test.sh   also the unit tests under ASan+UBSan and the thread stress test under TSan and ASan (about 3 min)
#   SIFT_ARTICLES=articles.db ./test.sh
#                               also the FTS5 differential on a real corpus (a copy is used; table articles(id, body))
#   SIFT_ARTICLES=articles.db SIFT_PG_EXPECTED=expected.tsv ./test.sh
#                               also the comparison with pg_sift's evaluator (bench/compare_pg.py documents the file)
set -e
cd "$(dirname "$0")"
if command -v ccache >/dev/null && [ "${CC%% *}" != ccache ]; then
	export CC="ccache ${CC:-cc}"
	export CCACHE_BASEDIR=${CCACHE_BASEDIR:-$PWD} CCACHE_NOHASHDIR=1
fi
../scripts/check/portable.sh
run_tests() {
	for test; do
		python3 -I "tests/$test.py" || return
	done
}
nice make -j4 isa-check span-test hash-test limit-test col-smoke
(
	python3 -I tests/smoke.py build/sift "$(cat VERSION)" &&
		run_tests sift features port2 malformed_options limit_overflow diff_fts5
) &
native=$!
SIFT_SIMD=scalar run_tests sift features port2 diff_fts5 &
forced=$!
(
	nice make -j2 SIMD=none B=build-scalar all span-test col-smoke &&
		SIFT_EXT="$PWD/build-scalar/sift" run_tests sift features
) &
scalar=$!
contract=
for part in Arguments Transactions Killed Damaged Connections Exchange; do
	python3 -I tests/contract.py $part &
	contract="$contract $!"
done
status=0
for pid in "$native" "$forced" "$scalar" $contract; do
	wait "$pid" || status=$?
done
[ "$status" -eq 0 ] || exit "$status"
if [ -n "$SIFT_SANITIZE" ]; then
	nice make -j4 asan span-test-asan
	nice make -j2 tsan &
	tsan_build=$!
	export ASAN_OPTIONS=detect_leaks=0
	for t in sift features port2; do
		SIFT_EXT="$PWD/build-asan/sift" LD_PRELOAD="$(cc -print-file-name=libasan.so) $(cc -print-file-name=libubsan.so)" python3 -I tests/$t.py
	done
	SIFT_EXT="$PWD/build-asan/sift" LD_PRELOAD="$(cc -print-file-name=libasan.so) $(cc -print-file-name=libubsan.so)" python3 -I tests/stress.py -s 8 -r 3 -p 3 &
	s1=$!
	SIFT_EXT="$PWD/build-asan/sift" LD_PRELOAD="$(cc -print-file-name=libasan.so) $(cc -print-file-name=libubsan.so)" python3 -I tests/stress.py -s 8 -c -r 3 -p 4 &
	s2=$!
	wait "$s1" && wait "$s2" && wait "$tsan_build"
	nice make -j4 tsan-run
fi
if [ -n "$SIFT_ARTICLES" ]; then
	work=$(mktemp -d)
	trap 'rm -rf "$work"' EXIT
	cp "$SIFT_ARTICLES" "$work/diff.db"
	python3 -I tests/diff_fts5.py --articles "$work/diff.db" --ascii --n 200
	if [ -n "$SIFT_PG_EXPECTED" ]; then
		python3 -I bench/build.py --engine sift --base "$SIFT_ARTICLES" --out "$work/pg.db" --opts stemmer=none
		python3 -I bench/compare_pg.py "$work/pg.db" "$SIFT_PG_EXPECTED"
	else
		echo "skipped: comparison with pg_sift (SIFT_PG_EXPECTED is not set)"
	fi
else
	echo "skipped: real corpus differential and comparison with pg_sift (SIFT_ARTICLES is not set; they need the 218k-article database of bench/)"
fi
[ -n "$SIFT_SANITIZE" ] || echo "skipped: sanitizer builds and thread stress test (SIFT_SANITIZE is not set)"
echo "all tests passed"
