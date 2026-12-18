#!/usr/bin/env bash
# Offline checks for scripts/check/alternate-inventory.py, scripts/check/alternates.sh and scripts/check/probe-alternates.sh.
# Builds a nested Git fixture (main a, alternate a_1, ordinary mains a_2 and a_10b, plus dual-format and F2-only tests)
# and verifies recursive SQL-first resolution, base-tree deletion checks, and separate orphan allow reporting.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
TMP_ROOT=$(mktemp -d "${TMPDIR:-/dev/shm}/alternate-probes.XXXXXX")
trap 'rm -rf "$TMP_ROOT"' EXIT

bad=0
fail() { echo "FAIL: $*" >&2; bad=1; }

g() { git -C "$1" -c user.name=t -c user.email=t@example.com "${@:2}"; }

make_fixture() {
	local dir=$1
	mkdir -p "$dir/test/sql/sub" "$dir/test/expected/sub" \
		"$dir/test/sql/col/f2" "$dir/test/expected/col/f2" \
		"$dir/scripts/check" "$dir/scripts/ci"
	g "$dir" init -q
	printf 'SELECT 1;\n' >"$dir/test/sql/sub/a.sql"
	printf 'one\ntwo\n' >"$dir/test/expected/sub/a.out"
	printf 'one\nTWO\n' >"$dir/test/expected/sub/a_1.out"
	printf 'SELECT 2;\n' >"$dir/test/sql/sub/a_2.sql"
	printf 'ordinary a_2\n' >"$dir/test/expected/sub/a_2.out"
	printf 'SELECT 10;\n' >"$dir/test/sql/sub/a_10b.sql"
	printf 'ordinary a_10b\n' >"$dir/test/expected/sub/a_10b.out"
	printf 'SELECT 3;\n' >"$dir/test/sql/sub/b.sql"
	printf 'b-main\n' >"$dir/test/expected/sub/b.out"
	printf 'b-alt\n' >"$dir/test/expected/sub/b_1.out"
	printf 'SELECT 4;\n' >"$dir/test/sql/col/f2/c.sql"
	printf 'c-main\n' >"$dir/test/expected/col/f2/c.out"
	printf 'c-alt\n' >"$dir/test/expected/col/f2/c_1.out"
	printf 'installcheck-col/f2/*\n' >"$dir/scripts/ci/format1-skip.txt"
	g "$dir" add .
	g "$dir" commit -qm base
}

# 1. probe-alternates.sh make: remove only true alternates, preserve ordinary a_2 and a_10b, exact bases
T1="$TMP_ROOT/t1"
make_fixture "$T1"
if ! out=$(cd "$T1" && "$REPO/scripts/check/probe-alternates.sh" make 2>&1); then
	fail "make_probe failed: $out"
else
	deleted=$(g "$T1" diff-tree --no-commit-id --name-only -r HEAD probe-alternates | LC_ALL=C sort | tr '\n' ' ')
	want_del="test/expected/col/f2/c_1.out test/expected/sub/a_1.out test/expected/sub/b_1.out "
	[[ $deleted == "$want_del" ]] || fail "make_probe deleted [$deleted], want [$want_del]"
	body=$(g "$T1" log -1 --format=%b probe-alternates | sed -n 's/^tests: //p')
	[[ $body == "col/f2/c sub/a sub/b" ]] || fail "make_probe tests body [$body], want [col/f2/c sub/a sub/b]"
fi

# 2. alternates.sh: recursive exact SQL names, base-tree deletion of ordinary a_2, and separate orphan allow check
T2="$TMP_ROOT/t2"
make_fixture "$T2"
base2=$(g "$T2" rev-parse HEAD)
# Changing sub/a.out and its true alternate sub/a_1.out must not complain about ordinary sub/a_2.out
printf 'one\ntwo-v2\n' >"$T2/test/expected/sub/a.out"
printf 'one\nTWO-v2\n' >"$T2/test/expected/sub/a_1.out"
g "$T2" commit -qam 'update a and a_1'
# Delete ordinary test sub/a_2 (sql + expected) while sub/a.out remains: must not require a removed record
g "$T2" rm -q test/sql/sub/a_2.sql test/expected/sub/a_2.out
g "$T2" commit -qm 'drop ordinary a_2'
# Record valid hunks for the three true alternates so stale() is clean
(cd "$T2" && "$REPO/scripts/check/alternates.sh" --accept --on 17 test/expected/sub/a_1.out test/expected/sub/b_1.out test/expected/col/f2/c_1.out >/dev/null)
g "$T2" add scripts/check/alternates.allow
g "$T2" commit -qm 'accept hunks'
if ! out=$(cd "$T2" && NEUTRAL_BASE="$base2" "$REPO/scripts/check/alternates.sh" 2>&1); then
	fail "alternates.sh rejected ordinary a_2 deletion or a/a_1 update: $out"
fi
# Deleting a true alternate without a removed record must fail
base2b=$(g "$T2" rev-parse HEAD)
g "$T2" rm -q test/expected/sub/b_1.out
g "$T2" commit -qm 'drop true alternate b_1'
if out=$(cd "$T2" && NEUTRAL_BASE="$base2b" "$REPO/scripts/check/alternates.sh" 2>&1); then
	fail "alternates.sh accepted unrecorded deletion of true alternate sub/b_1.out"
elif [[ $out != *"test/expected/sub/b_1.out was deleted"* ]]; then
	fail "alternates.sh missing expected message for deleted sub/b_1.out: $out"
fi
g "$T2" reset -q --hard "$base2b"
# Add an orphan live entry (4 columns) to alternates.allow: --orphans must flag it and exit non-zero,
# while default alternates.sh still exits 0 and warns separately.
printf 'test/expected/sub/ghost_2.out\t0000000000000000000000000000000000000000\t19\tghost line\n' >>"$T2/scripts/check/alternates.allow"
if out=$(cd "$T2" && "$REPO/scripts/check/alternates.sh" --orphans 2>&1); then
	fail "alternates.sh --orphans accepted an orphan allow entry: $out"
elif [[ $out != *"test/expected/sub/ghost_2.out"* ]]; then
	fail "alternates.sh --orphans output did not name ghost_2.out: $out"
fi
if ! out=$(cd "$T2" && "$REPO/scripts/check/alternates.sh" 2>&1); then
	fail "default alternates.sh failed on orphan allow entry instead of flagging separately: $out"
elif [[ $out != *"test/expected/sub/ghost_2.out"* ]]; then
	fail "default alternates.sh did not warn about orphan ghost_2.out: $out"
fi

# 3. Offline collect: nested direct & batch across shards, unrelated artifacts ignored, parent dirs created
write_diff() {
	local main=$1 alt=$2 dst=$3
	mkdir -p "$(dirname "$dst")"
	diff -u "$main" "$alt" >"$dst" || true
}

T3="$TMP_ROOT/t3"
make_fixture "$T3"
(cd "$T3" && "$REPO/scripts/check/probe-alternates.sh" make >/dev/null) || fail "t3 make_probe failed"

OUT3="$TMP_ROOT/out3"
mkdir -p "$OUT3/job-logs/17-f2" \
	"$OUT3/raw/pg_sift-test-logs-pg17-f2-fast-1/lane1/regress/sub__a" \
	"$OUT3/raw/pg_sift-test-logs-pg17-f2-fast-2/logs" \
	"$OUT3/raw/pg_sift-test-logs-pg18-f2-quick-1/logs" \
	"$OUT3/raw/pg_sift-test-logs-pg18-f2-quick-2/logs" \
	"$OUT3/raw/sift-bin-pg18-x86_64-testing" \
	"$OUT3/raw/pg_sift-cassert-logs-pg18-f2-1"

echo "binary" >"$OUT3/raw/sift-bin-pg18-x86_64-testing/sift-bin.tar.zst"
echo "cassert" >"$OUT3/raw/pg_sift-cassert-logs-pg18-f2-1/log.txt"
printf 'ci: installcheck-sub/a                            FAIL     1s lane main\n' >"$OUT3/job-logs/17-f2/shard1.log"
printf 'ci: PASS installcheck-col/f2/c 1 s (main)\n' >"$OUT3/job-logs/17-f2/shard2.log"
write_diff "$T3/test/expected/sub/a.out" "$T3/test/expected/sub/a_1.out" \
	"$OUT3/raw/pg_sift-test-logs-pg17-f2-fast-1/lane1/regress/sub__a/regression.diffs"
printf 'not ok 1 - sub/b 10 ms\n' >"$OUT3/raw/pg_sift-test-logs-pg17-f2-fast-2/logs/installcheck-batch1.log"
printf 'ok 1 - sub/a 5 ms\nok 2 - sub/b 5 ms # SKIP env\n' >"$OUT3/raw/pg_sift-test-logs-pg18-f2-quick-1/logs/installcheck-batch1.log"
printf 'not ok 1 - sub/a 5 ms\n' >"$OUT3/raw/pg_sift-test-logs-pg18-f2-quick-2/logs/installcheck-batch2.log"

if ! out3=$(cd "$T3" && "$REPO/scripts/check/probe-alternates.sh" collect --offline "$OUT3" 2>&1); then
	fail "collect --offline failed: $out3"
else
	[[ -f "$OUT3/actual/17-f2/sub/a.out" ]] || fail "collect did not create nested actual/17-f2/sub/a.out"
	cmp -s "$OUT3/actual/17-f2/sub/a.out" "$T3/test/expected/sub/a_1.out" || fail "patched actual/17-f2/sub/a.out does not match sub/a_1.out"
	grep -qx 'installcheck-sub/a FAIL' "$OUT3/ran/17-f2" || fail "missing direct nested sub/a FAIL in ran/17-f2"
	grep -qx 'installcheck-col/f2/c PASS' "$OUT3/ran/17-f2" || fail "missing shard 2 col/f2/c PASS in ran/17-f2"
	grep -qx 'installcheck-sub/b FAIL' "$OUT3/ran/17-f2" || fail "missing batch sub/b FAIL in ran/17-f2"
	grep -qx 'installcheck-sub/a CONFLICT' "$OUT3/ran/18-f2" || fail "missing contradictory sub/a CONFLICT in ran/18-f2"
	grep -qx 'installcheck-sub/b SKIP' "$OUT3/ran/18-f2" || fail "missing skipped sub/b SKIP in ran/18-f2"
fi

# 4. Real repo check: ordinary outputs agg/flat_rewrites_consolidated_2 and compat/format_20_21 are not alternates,
# and orphan col/unique_include_2.out is flagged separately.
alts=$(cd "$REPO" && python3 -I scripts/check/alternate-inventory.py alternates --rev HEAD)
[[ $alts != *"test/expected/agg/flat_rewrites_consolidated_2.out"* ]] || fail "real repo misclassified agg/flat_rewrites_consolidated_2.out"
[[ $alts != *"test/expected/compat/format_20_21.out"* ]] || fail "real repo misclassified compat/format_20_21.out"
if orph=$(cd "$REPO" && scripts/check/alternates.sh --orphans 2>&1); then
	: # if col/unique_include_2.out is later retired, --orphans exits 0
else
	[[ $orph == *"test/expected/col/unique_include_2.out"* ]] || fail "unexpected orphan output: $orph"
fi

(( bad )) || echo "alternate-probes: ok"
exit "$bad"
