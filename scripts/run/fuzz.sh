#!/usr/bin/env bash
# Fuzzers and randomized property harnesses under ASan/UBSan (test/fuzz/README.md).
#
#   scripts/run/fuzz.sh [--scale N] [--seed N] [--budget SEC] [TARGET...]
#   scripts/run/fuzz.sh --build-only DIR
#
# Targets (default: all): canary codec blob kernels analyze query sql colchunk bm25 shred f2granule colwide gquant (bm25-raw is opt-in).
# Standalone harnesses run under ASan/UBSan. SQL and query replay run against a pgtest cluster, with the ASan canary first.
# SIFT_QUICK=1 runs one scale-1 pass: 100 codec and 5,000 analyzer iterations, 50,000 kernel calls, every seventh BM25 grid entry,
# and two seconds per coverage-guided target. Full defaults to scale 10: 3,000 codec and 200,000 analyzer iterations, two million
# kernel calls, the entire grid, and 60 seconds per coverage-guided target. Blob/query use 2,000 iterations and SQL uses 100 per scale.
# Both tiers exercise every target, supported SIMD level, generated seed corpus and fixed finding. --scale changes the per-pass
# scale, --seed sets the initial seed, and --budget repeats seeded targets at scale 1 until the wall budget expires.
# FZ_SECS, FZ_COLWIDE_N, FZ_GQUANT_N, FZ_KERNELS_MILLIONS, FZ_GRID_STRIDE, FZ_CODEC_ITERS and FZ_ANALYZE_ITERS override the defaults.
# FZ_SKIP and test/fuzz/ubsan.supp list known findings (FZ_SKIP= and FZ_NO_SUPP=1 run strict).
# FZ_JOBS bounds concurrent targets (default: available cores); FZ_PREBUILT points to harnesses from --build-only.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
source "$REPO/scripts/build/ccache-env.sh"
TMP=${SIFT_TMP:-/tmp/sift-arch}
OUT=$TMP/fuzz
HARNESS_KEY=$({ pg_config --version --configure --includedir-server --pkglibdir && printf '%s\n' "${CC:-}"; } |
	"$REPO/scripts/build/sha256.sh" | cut -c1-16)
CORES=$(nproc 2>/dev/null || sysctl -n hw.ncpu)
SCALE=10 SEED=1 BUDGET=0 JOBS=${FZ_JOBS:-$CORES} BUILD_ONLY=
if [[ ${SIFT_QUICK:-} == 1 ]]; then
	SCALE=1
	: "${FZ_SECS:=2}" "${FZ_GQUANT_N:=10}" "${FZ_KERNELS_MILLIONS:=0.05}" "${FZ_GRID_STRIDE:=7}" "${FZ_CODEC_ITERS:=100}" "${FZ_ANALYZE_ITERS:=5000}"
fi
SAN='-O1 -g -fno-omit-frame-pointer -fsanitize=address,undefined -fno-sanitize-recover=all'
# no fake stack frames under gcc, whose ASan frames misalign the AVX-512 locals on them (test/common/rules.mk)
[[ $(${CC:-cc} -dM -E -x c /dev/null) == *__clang__* ]] || SAN+=' --param=asan-use-after-return=0'
while [[ ${1:-} == --* ]]; do
	case $1 in --scale) SCALE=$2 ;; --seed) SEED=$2 ;; --budget) BUDGET=$2 ;; --build-only) BUILD_ONLY=$2 ;; *) sed -n '2,16p' "$0"; exit 1 ;; esac
	shift 2
done
TARGETS=(canary codec blob kernels analyze query sql colchunk bm25 shred f2granule colwide gquant)
(( $# == 0 )) || TARGETS=("$@")
BIN=${BUILD_ONLY:-${FZ_PREBUILT:-$OUT}}
(( JOBS >= 1 )) || { echo 'FZ_JOBS must be positive' >&2; exit 2; }
(( BUDGET == 0 )) || SCALE=1

q() { psql -X -v ON_ERROR_STOP=1 -qAt "$@"; }
asan_server() { [[ $(cat "$SIFT_ROOT/.flavor" 2>/dev/null) == asan* ]]; }
build() { SIFT_MAKE_JOBS=${SIFT_MAKE_JOBS:-$((JOBS < 4 ? JOBS : 4))} sift_make 4 "$REPO" -s "$@" >"$OUT/build.log" 2>&1 || { cat "$OUT/build.log"; return 1; }; }

canary() {
	pg_isready -q || { echo "SKIP: no pgtest cluster running"; return 0; }
	asan_server || { echo "SKIP: server is not the ASan flavor"; return 0; }
	gcc -Werror -shared -fPIC -fsanitize=address -I"$(pg_config --includedir-server)" -o "$OUT/asan_canary.so" \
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

build_rs_test() {
	local pkg=$1 test=$2 dst=$3 features=$4 exe target=${CARGO_TARGET_DIR:-$REPO/rust/target}
	local feat_args=()
	[[ -z $features ]] || feat_args=(--no-default-features --features "$features")
	mkdir -p "$(dirname "$dst")"
	exe=$(CARGO_NET_OFFLINE=true CARGO_TARGET_DIR="$target" cargo test \
		--manifest-path "$REPO/rust/Cargo.toml" -p "$pkg" --test "$test" \
		--profile sift-opt --locked --no-run --message-format=json \
		"${feat_args[@]}" 2>>"$OUT/build.log" |
		python3 -I -c 'import json,sys
for line in sys.stdin:
    m = json.loads(line)
    if m.get("reason") == "compiler-artifact" and m.get("executable"):
        print(m["executable"])')
	[[ -n $exe && -x $exe ]] || { cat "$OUT/build.log"; return 1; }
	cp "$exe" "$dst"
}

prep() {
	local lf_targets=() rs_codec=0 rs_kernels=0 rs_analyze=0 rs_colwide=0 rs_gquant=0 t
	add_lf() { local x; for x; do [[ " ${lf_targets[*]-} " == *" $x "* ]] || lf_targets+=("$x"); done; }
	for t in ${TARGETS[@]+"${TARGETS[@]}"}; do
		case $t in
			codec|blob) rs_codec=1 ;;
			kernels) rs_kernels=1 ;;
			colwide) rs_colwide=1 ;;
			gquant) rs_gquant=1 ;;
			analyze) rs_analyze=1 ;;
			query) add_lf "$BIN/lf/tools/query" ;;
			colchunk|bm25|shred|f2granule|bm25-raw) add_lf "$BIN/lf/${t%-raw}" ;;
			canary|sql) ;;
			*) echo "unknown fuzz target: $t" >&2; return 2 ;;
		esac
	done
	[[ ${#lf_targets[@]} == 0 ]] || build -C "$REPO/test/fuzz" OUT="$BIN/lf" ${lf_targets[@]+"${lf_targets[@]}"}
	(( ! rs_codec )) || build_rs_test sift-ffi codec_fuzz "$BIN/lf/tools/codec-fuzz" "host-pg pg${PG_MAJOR:-18} testing"
	(( ! rs_kernels )) || build_rs_test sift-ffi kernels_fuzz "$BIN/lf/tools/kernels-test" "host-pg pg${PG_MAJOR:-18} testing"
	(( ! rs_analyze )) || build_rs_test sift-bm25 analyze_fuzz "$BIN/lf/tools/analyze" ""
	(( ! rs_colwide )) || build_rs_test sift-f1-col colwide_fuzz "$BIN/lf/tools/colwide-test" ""
	(( ! rs_gquant )) || build_rs_test sift-ffi gquant_fuzz "$BIN/lf/tools/gquant-test" "host-pg pg${PG_MAJOR:-18} testing"
}

codec() { SIFT_CODEC_ITERS="${FZ_CODEC_ITERS:-$((300 * SCALE))}" "$BIN/lf/tools/codec-fuzz" codec_test --exact --nocapture; }

blob() {
	local driver="$BIN/lf/tools/codec-fuzz"
	SIFT_CODEC_SEED=1 SIFT_CODEC_ONLY=10 "$driver" codec_fuzz --exact --nocapture | grep -F '0 accepted, 1 rejected, 0 failures'
	SIFT_CODEC_SEED="$SEED" SIFT_CODEC_BLOBS="$((2000 * SCALE))" "$driver" codec_fuzz --exact --nocapture
}

kernels() { SIFT_KERNELS_MILLIONS="${FZ_KERNELS_MILLIONS:-$(awk -v s="$SCALE" 'BEGIN { print s / 5 }')}" SIFT_GRID_STRIDE="${FZ_GRID_STRIDE:-1}" "$BIN/lf/tools/kernels-test" --nocapture; }

# the portable value code of the wide leaf types (128-bit lanes, interval totals, numeric images): random and boundary tests, FZ_COLWIDE_N scales them
colwide() { SIFT_COLWIDE_N="${FZ_COLWIDE_N:-$SCALE}" "$BIN/lf/tools/colwide-test" --nocapture; }

# the quantized keys of a compact chunk: every decoder level against the scalar one, on sound and damaged blobs
gquant() { SIFT_GQUANT_N="${FZ_GQUANT_N:-$SCALE}" "$BIN/lf/tools/gquant-test" --nocapture; }

analyze() { SIFT_ANALYZE_ITERS="${FZ_ANALYZE_ITERS:-$((20000 * SCALE))}" SIFT_ANALYZE_SEED="$SEED" "$BIN/lf/tools/analyze" --nocapture; }

# cp_new DIR FILE...: each FILE that exists and DIR does not hold yet copied into it (cp -n of coreutils 9.4 warns and fails on a file it skips)
cp_new() {
	local dst=$1 f
	shift
	for f; do
		[[ ! -e $f || -e $dst/${f##*/} ]] || cp "$f" "$dst/"
	done
}

# libfuzz TARGET [NAME [SECS]]: a test/fuzz target for 6 s per scale step (FZ_SECS, else SECS: that many seconds instead; the seeds and the inputs of the fixed findings run first either way); a kept corpus in $OUT/lf-NAME (default TARGET), crash files in $OUT/lf-NAME/artifacts.
# FZ_SLICE=M keeps only the seeds and fixed findings whose mode byte (the first) is M
libfuzz() {
	local t=$1 d=$OUT/lf-${2:-$1} secs=${FZ_SECS:-${3:-$((6 * SCALE))}} known=${FZ_SKIP-} supp="$REPO/test/fuzz/ubsan.supp" lsupp="$REPO/test/fuzz/lsan.supp" f
	[[ -z ${FZ_NO_SUPP:-} ]] || { supp=/dev/null; lsupp=/dev/null; }
	rm -rf "$d/seeds" && mkdir -p "$d/corpus" "$d/artifacts"
	FZ_GEN="$d/seeds" "$BIN/lf/$t" >/dev/null 2>&1 || { echo "no seeds"; return 1; }
	cp_new "$d/seeds" "$REPO/test/fuzz/regress/$t"-*		# the inputs of the fixed findings run first
	if [[ -n ${FZ_SLICE-} ]]; then
		for f in "$d"/seeds/*; do (( $(od -An -tu1 -N1 "$f") == FZ_SLICE )) || rm "$f"; done
	fi
	compgen -G "$d/seeds/*" >/dev/null || { echo "no seeds of mode ${FZ_SLICE-}"; return 1; }
	cp_new "$d/corpus" "$d"/seeds/*
	env FZ_SKIP="$known" ${FZ_MODE:+FZ_MODE=$FZ_MODE} UBSAN_OPTIONS="suppressions=$supp:print_stacktrace=1" \
		LSAN_OPTIONS="suppressions=$lsupp" \
		"$BIN/lf/$t" -max_total_time="$secs" -seed="$SEED" -timeout=10 -rss_limit_mb=4096 -artifact_prefix="$d/artifacts/" "$d/corpus" 2>&1 |
		grep -v -E '^(#[0-9]+\s+(NEW|REDUCE|pulse)|MS:|stat::|\s*$|"|#+ )'
}

# sliced TARGET NMODES: one run for each mode of a target of several (its mode byte), each on the seeds of its mode and a share of the time, so that the
# many seeds of one mode never crowd out the few of another
sliced() {
	local t=$1 n=$2 m rc=0 secs=${FZ_SECS:-$((6 * SCALE))}
	for ((m = 0; m < n; m++)); do
		echo "-- $t mode $m"
		FZ_SECS= FZ_MODE=$m FZ_SLICE=$m libfuzz "$t" "$t-$m" $(( secs / n > 0 ? secs / n : 1 )) || { rc=$?; echo "FAIL $t mode $m (rc=$rc)"; }
	done
	return $rc
}

colchunk() { sliced colchunk 7; }
shred() { libfuzz shred; }
# the Format 2 granules (and their filters, vectors and addresses at every SIMD level), deletion vectors, column delta records, scope cube sections, part images, scope objects,
# day blocks and entity-month sections (test/fuzz/c/f2granule.c, f2sec.c)
f2granule() { sliced f2granule 9; }
# the checked blobs only: sift_blob_check must keep every cursor inside the blob (the unverified query path is bm25-raw)
bm25() { FZ_MODE=1 libfuzz bm25; }
bm25-raw() { FZ_MODE='' libfuzz bm25 bm25-raw; }

query() {
	python3 -I "$REPO/tools/query/gen.py" --mode fuzz -n $((2000 * SCALE)) --seed "$SEED" -o "$OUT/queries.copy" &&
		"$BIN/lf/tools/query" "$OUT/queries.copy" &&
		{ ! pg_isready -q || q -v file="$OUT/queries.copy" -f "$REPO/tools/query/fuzz.sql"; }
}

sql() {
	pg_isready -q || { echo "SKIP: no pgtest cluster running"; return 0; }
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

if [[ -n $BUILD_ONLY ]]; then
	OUT=$(mktemp -d)
	trap 'rm -rf "$OUT"' EXIT
	BIN=$OUT
	prep
	while IFS= read -r exe; do
		rel=${exe#"$BIN"/}
		mkdir -p "$BUILD_ONLY/$(dirname "$rel")"
		cp "$exe" "$BUILD_ONLY/$rel"
	done < <(find "$BIN" -type f -perm -100)
	exit
fi

pg_env=$("$REPO/scripts/pgtest.sh" env)
eval "$pg_env"
# LeakSanitizer is Linux only: ASan on macOS stops at start when asked for it
ASAN_OPTIONS=detect_leaks=$([[ $(uname -s) == Linux ]] && echo 1 || echo 0)
export ASAN_OPTIONS PGOPTIONS='-c client_min_messages=warning'
mkdir -p "$OUT"
if [[ -n ${FZ_PREBUILT:-} ]]; then
	[[ -d $FZ_PREBUILT ]] || { echo "fuzz: prebuilt harnesses missing ($FZ_PREBUILT): fuzz build failed" >&2; exit 1; }
else
	prep
fi
status=0

one() {
	local t=$1 rc=0
	PGDATABASE="sift_fuzz_${t}" "$t" >"$OUT/log/$t" 2>&1 || rc=$?
	echo "$rc" >"$OUT/log/$t.rc"
}
report() {
	local t
	for t in "$@"; do
		echo "== fuzz $t (seed $SEED)"
		if [[ $(<"$OUT/log/$t.rc") == 0 ]]; then
			tail -25 "$OUT/log/$t"
			echo "PASS fuzz $t"
		else
			cat "$OUT/log/$t"
			echo "FAIL fuzz $t"
			status=1
		fi
	done
}
run() {
	local t n=0 slot pid pids=()
	rm -rf "$OUT/log" && mkdir -p "$OUT/log"
	if [[ " $* " == *' canary '* ]]; then
		one canary
	fi
	for t in "$@"; do
		[[ $t != canary ]] || continue
		slot=$((n++ % JOBS))
		[[ ! -v pids[slot] ]] || wait "${pids[slot]}"
		one "$t" &
		pids[slot]=$!
	done
	for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid"; done
	report "$@"
}
if pg_isready -q; then
	for t in ${TARGETS[@]+"${TARGETS[@]}"}; do
		case $t in
			canary|query|sql)
				db=sift_fuzz_$t
				psql -X -qAt -d postgres -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" -c "CREATE DATABASE $db"
				PGDATABASE=$db q -c 'CREATE EXTENSION pg_sift'
				;;
		esac
	done
fi
deadline=$((SECONDS + BUDGET))
run ${TARGETS[@]+"${TARGETS[@]}"}
seeded=()
for t in ${TARGETS[@]+"${TARGETS[@]}"}; do
	case $t in blob|analyze|query|sql|colchunk|bm25|bm25-raw|shred|f2granule) seeded+=("$t") ;; esac
done
while (( ${#seeded[@]} && SECONDS < deadline && status == 0 )); do
	SEED=$((SEED + 1))
	run ${seeded[@]+"${seeded[@]}"}
done
if asan_server; then
	"$REPO/scripts/pgtest.sh" sanitizer-report || { echo "FAIL server sanitizer reports"; status=1; }
fi
exit $status
