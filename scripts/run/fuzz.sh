#!/usr/bin/env bash
# Fuzzers and randomized property harnesses under ASan/UBSan (test/fuzz/README.md).
#
#   scripts/run/fuzz.sh [--scale N] [--seed N] [--budget SEC] [TARGET...]
#
# Targets (default: all): canary codec blob kernels analyze query sql colchunk bm25 shred colwide gquant bench_on (bm25-raw is opt-in). Standalone
# harnesses are built sanitized into $SIFT_TMP/fuzz; "query" also replays its
# corpus through the server, "sql" fuzzes parse_query/tokenize in the server.
# Server-side targets run against the scripts/pgtest.sh cluster, which should
# be the ASan flavor (SANITIZE=1 scripts/pgtest.sh install; start). --scale
# multiplies the iteration counts of every target (default 10: about 3.5
# minutes without the server sanitizer). --budget runs scale-1 passes
# (about 25 s) until SEC seconds have passed, seeded targets with a new seed
# each pass. The standalone harnesses run with LeakSanitizer (their palloc stubs free at exit, test/common/pgshim.c),
# the server with the leak gate of scripts/mem/leakcheck.sh. colchunk, bm25 and shred are the coverage-guided targets of test/fuzz (libFuzzer
# under clang, else the portable driver): the decoders of the column chunks, of the term blobs and of the shredder, from seeds the
# writers make, for 6 s per --scale step (60 s at the default), with the findings recorded in the design notes skipped by
# FZ_SKIP / test/fuzz/ubsan.supp until they are fixed (FZ_SKIP= and FZ_NO_SUPP=1 run strict); bm25-raw is the query path on bytes
# nobody verified (clean since 2.0.2). FZ_SECS sets the seconds of each coverage-guided target, FZ_KERNELS_MILLIONS the millions of random calls of the kernels
# target and FZ_GRID_STRIDE runs every Nth combination of its exhaustive BM25 grid, FZ_CODEC_ITERS and
# FZ_ANALYZE_ITERS the iterations of those two (scripts/ci.sh quick: 2, 0.05, 7, 100 and 5000). Every harness is built once, before the first pass;
# the standalone ones run FZ_JOBS (default 4) at a time while the server ones (canary query sql) run one after the other. Exit 1 on any finding.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
eval "$("$REPO/scripts/pgtest.sh" env)"
# LeakSanitizer is Linux only: ASan on macOS stops at start when asked for it
export PGDATABASE=sift_fuzz PGOPTIONS='-c client_min_messages=warning' ASAN_OPTIONS=detect_leaks=$([[ $(uname -s) == Linux ]] && echo 1 || echo 0)
TMP=${SIFT_TMP:-/tmp/sift-arch}
OUT=$TMP/fuzz
HARNESS_KEY=$({ pg_config --version --configure --includedir-server --pkglibdir && printf '%s\n' "${CC:-}"; } |
	"$REPO/scripts/build/sha256.sh" | cut -c1-16)
SCALE=10 SEED=1 BUDGET=0 JOBS=${FZ_JOBS:-4}
SERVER=' canary query sql '
SAN='-O1 -g -fno-omit-frame-pointer -fsanitize=address,undefined -fno-sanitize-recover=all'
while [[ ${1:-} == --* ]]; do
	case $1 in --scale) SCALE=$2 ;; --seed) SEED=$2 ;; --budget) BUDGET=$2 ;; *) sed -n '2,16p' "$0"; exit 1 ;; esac
	shift 2
done
TARGETS=("${@:-canary codec blob kernels analyze query sql colchunk bm25 shred colwide gquant bench_on}")
(( BUDGET == 0 )) || SCALE=1

q() { psql -X -v ON_ERROR_STOP=1 -qAt "$@"; }
asan_server() { [[ $(cat "$SIFT_ROOT/.flavor" 2>/dev/null) == asan* ]]; }
build() { nice make -s -j4 "$@" >"$OUT/build.log" 2>&1 || { cat "$OUT/build.log"; return 1; }; }

canary() {
	asan_server || { echo "SKIP: server is not the ASan flavor"; return 0; }
	gcc -shared -fPIC -fsanitize=address -I"$(pg_config --includedir-server)" -o "$OUT/asan_canary.so" \
		"$REPO/test/fuzz/asan_canary.c" || return 1
	local old f moved=0
	old=$(ls "$TMP"/sanitizer 2>/dev/null || true)
	"$REPO/scripts/mem/leakcheck.sh" expect 1 'terminated by signal 6'	# the aborted backend is logged by the postmaster
	q -c "CREATE OR REPLACE FUNCTION sift_asan_canary(int) RETURNS void AS '$OUT/asan_canary.so' LANGUAGE C STRICT" \
		-c "SELECT sift_asan_canary(64)" >/dev/null 2>&1 && { echo "canary call survived"; return 1; }
	until q -c "SELECT 1" >/dev/null 2>&1; do sleep 0.5; done
	# only the report of the canary leaves the directory: one the targets before it left stays for the final sanitizer-report; its name no longer
	# starts with asan., which the leak scan reads wherever it finds it
	mkdir -p "$OUT/canary"
	for f in "$TMP"/sanitizer/asan.*; do
		grep -qxF "${f##*/}" <<<"$old" || { mv "$f" "$OUT/canary/canary.${f##*/}" && moved=1; }
	done
	(( moved )) && grep -q 'heap-buffer-overflow' "$OUT"/canary/canary.asan.* || { echo "no ASan report"; return 1; }
	echo "ASan aborted the backend and reported the overflow"
}

# prep TARGET: the build of the harness of TARGET, once before the passes (the standalone ones run in parallel on what it built)
prep() {
	case $1 in
		codec|blob) CFLAGS="$SAN" build -C "$REPO/tools/codec" OUT="$OUT/codec" "$OUT/codec/test" "$OUT/codec/fuzz" ;;
		kernels|colwide|gquant) build -C "$REPO/tools/$1" SANITIZE=1 OUT="$OUT/$1" "$OUT/$1/test" ;;
		analyze|query) build -C "$REPO/tools/$1" SANITIZE=1 HARNESS="$OUT/$1-$HARNESS_KEY" ;;
		colchunk|bm25|shred) build -C "$REPO/test/fuzz" OUT="$OUT/lf" "$OUT/lf/$1" ;;
		bm25-raw) prep bm25 ;;
	esac
}

codec() { "$OUT/codec/test" "${FZ_CODEC_ITERS:-$((300 * SCALE))}"; }

blob() { "$OUT/codec/fuzz" -s "$SEED" -n $((2000 * SCALE)); }

kernels() { "$OUT/kernels/test" "${FZ_KERNELS_MILLIONS:-$(awk -v s="$SCALE" 'BEGIN { print s / 5 }')}" "${FZ_GRID_STRIDE:-1}"; }

# the portable value code of the wide leaf types (128-bit lanes, interval totals, numeric images): random and boundary tests, FZ_COLWIDE_N scales them
colwide() { "$OUT/colwide/test" "${FZ_COLWIDE_N:-$SCALE}"; }

# the quantized keys of a compact chunk: every decoder level against the scalar one, on sound and damaged blobs
gquant() { "$OUT/gquant/test" "${FZ_GQUANT_N:-$SCALE}"; }

# the header-only structures (core/u64set.h, table/f2/lock/touched.c, table/f1/keyidx.h) against the scans they replace, under ASan and UBSan (test/bench_on)
bench_on() { "$REPO/test/bench_on/run.sh"; }

analyze() { "$OUT/analyze-$HARNESS_KEY" fuzz "${FZ_ANALYZE_ITERS:-$((20000 * SCALE))}" "$SEED"; }

# libfuzz TARGET [NAME]: a test/fuzz target for 6 s per scale step (FZ_SECS: that many seconds instead; the seeds and the inputs of the fixed findings run first either way); a kept corpus in $OUT/lf-NAME (default TARGET), crash files in $OUT/lf-NAME/artifacts
libfuzz() {
	local t=$1 d=$OUT/lf-${2:-$1} known=${FZ_SKIP-} supp="$REPO/test/fuzz/ubsan.supp"
	[[ -z ${FZ_NO_SUPP:-} ]] || supp=/dev/null
	rm -rf "$d/seeds" && mkdir -p "$d/corpus" "$d/artifacts"
	FZ_GEN="$d/seeds" "$OUT/lf/$t" >/dev/null 2>&1 && cp -n "$d"/seeds/* "$d/corpus/" || { echo "no seeds"; return 1; }
	find "$REPO/test/fuzz/regress" -name "$t-*" -exec cp -n {} "$d/corpus/" \;		# the inputs of the fixed findings run first
	env FZ_SKIP="$known" ${FZ_MODE:+FZ_MODE=$FZ_MODE} UBSAN_OPTIONS="suppressions=$supp:print_stacktrace=1" \
		"$OUT/lf/$t" -max_total_time=${FZ_SECS:-$((6 * SCALE))} -seed="$SEED" -timeout=10 -rss_limit_mb=4096 -artifact_prefix="$d/artifacts/" "$d/corpus" 2>&1 |
		grep -v -E '^(#[0-9]+\s+(NEW|REDUCE|pulse)|MS:|stat::|\s*$|"|#+ )'
}

colchunk() { libfuzz colchunk; }
shred() { libfuzz shred; }
# the checked blobs only: sift_blob_check must keep every cursor inside the blob (the unverified query path is bm25-raw)
bm25() { FZ_MODE=1 libfuzz bm25; }
bm25-raw() { FZ_MODE= libfuzz bm25 bm25-raw; }

query() {
	python3 -I "$REPO/tools/query/gen.py" --mode fuzz -n $((2000 * SCALE)) --seed "$SEED" -o "$OUT/queries.copy" &&
		"$OUT/query-$HARNESS_KEY" "$OUT/queries.copy" && q -v file="$OUT/queries.copy" -f "$REPO/tools/query/fuzz.sql"
}

sql() {
	local log=$TMP/postgres.log off
	off=$(wc -c <"$log" | tr -d ' ')
	q -v sift_ref_lib=1 -f "$REPO/test/sql/bm25/reference.sql" -f "$REPO/test/diff/harness.sql" -f "$REPO/test/fuzz/schema.sql" \
		-c "TRUNCATE sift_fuzz.findings" -c "SELECT sift_diff.build(0.$SEED, 50, 300)" >/dev/null || return 1
	if ! q -c "SELECT * FROM sift_fuzz.run(0.$SEED, $((100 * SCALE)))"; then
		echo "server error; last input: $(tail -c +"$off" "$log" | grep -a 'sift_fuzz input' | tail -1)"
		return 1
	fi
	q -P format=aligned -c "SELECT kind, left(input, 100) AS input, detail FROM sift_fuzz.findings ORDER BY kind LIMIT 20"
	# parser disagreements are grammar questions for the spec, reported but not fatal
	(( $(q -c "SELECT count(*) FROM sift_fuzz.findings WHERE kind <> 'disagree'") == 0 ))
}

mkdir -p "$OUT"
psql -X -qAt -d postgres -c "DROP DATABASE IF EXISTS sift_fuzz WITH (FORCE)" -c "CREATE DATABASE sift_fuzz"
q -c "CREATE EXTENSION pg_sift"
status=0 ready=() deadline=$((SECONDS + BUDGET))
for t in ${TARGETS[*]}; do
	if prep "$t"; then ready+=("$t"); else echo "FAIL fuzz $t: build"; status=1; fi
done
one() { local rc=0; "$1" >"$OUT/log/$1" 2>&1 || rc=$?; echo "$rc" >"$OUT/log/$1.rc"; }
server() { local t; for t in "$@"; do [[ $SERVER != *" $t "* ]] || one "$t"; done; }
# run TARGET...: one pass, the output of each target in the order given
run() {
	local t n=0
	rm -rf "$OUT/log" && mkdir -p "$OUT/log"
	server "$@" &
	for t in "$@"; do
		[[ $SERVER != *" $t "* ]] || continue
		(( n++ < JOBS )) || wait -n
		one "$t" &
	done
	wait
	for t in "$@"; do
		echo "== fuzz $t (seed $SEED)"
		tail -25 "$OUT/log/$t"
		if [[ $(<"$OUT/log/$t.rc") == 0 ]]; then echo "PASS fuzz $t"; else echo "FAIL fuzz $t"; status=1; fi
	done
}
(( ${#ready[@]} == 0 )) || run "${ready[@]}"
seeded=$(printf '%s\n' "${ready[@]}" | grep -x -E 'blob|analyze|query|sql|colchunk|bm25|shred' || true)
while [[ -n $seeded ]] && (( SECONDS < deadline && status == 0 )); do
	SEED=$((SEED + 1))
	run $seeded
done
if asan_server; then
	"$REPO/scripts/pgtest.sh" sanitizer-report || { echo "FAIL server sanitizer reports"; status=1; }
fi
exit $status
