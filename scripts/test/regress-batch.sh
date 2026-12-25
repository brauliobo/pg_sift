#!/usr/bin/env bash
# `scripts/pgtest.sh regress` runs a batch of tests in one pg_regress run with one leak and one leftover check, and names the guilty test when the batch fails: a batch
# of 20 tests with one that leaves a table behind, one whose output differs and one that leaves a table another test creates must each name exactly those tests,
# and a clean batch passes; a list longer than one batch runs in batches side by side and names the same test; the same holds for tests in folders (sub/a, a name past the 44 bytes of a database name); a batch of many reds is cut only until SIFT_BISECT_REDS of them are named. The tests are small fixtures in a directory of their own (SIFT_REGRESS_DIR) on a cluster of this script's own.
#
#   scripts/test/regress-batch.sh        (SIFT_PORT in 56100-56999, default 56100 + 7; SIFT_ROOT: the install of this tree, the one of scripts/pgtest.sh by default)
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/sift-regress-batch.XXXXXX")
export SIFT_ROOT=${SIFT_ROOT:-${SIFT_TMP:-/tmp/sift-arch}/root}
export SIFT_TMP=$tmp/cluster SIFT_PORT=$(( ${SIFT_PORT:-56100} + 7 )) SIFT_REGRESS_DIR=$tmp/in SIFT_TESTING=
pg=$REPO/scripts/pgtest.sh
trap '"$pg" stop >/dev/null 2>&1; rm -rf "$tmp"' EXIT
fail=0

mkdir -p "$SIFT_REGRESS_DIR/sql" "$SIFT_REGRESS_DIR/expected"
names=()
for i in $(seq -w 1 20); do names+=("t$i"); done
for t in "${names[@]}"; do
	printf 'CREATE TABLE tbl_%s (a int);\nINSERT INTO tbl_%s VALUES (1);\nSELECT a FROM tbl_%s;\nDROP TABLE tbl_%s;\n' "$t" "$t" "$t" "$t" >"$SIFT_REGRESS_DIR/sql/$t.sql"
	printf 'CREATE TABLE tbl_%s (a int);\nINSERT INTO tbl_%s VALUES (1);\nSELECT a FROM tbl_%s;\n a \n---\n 1\n(1 row)\n\nDROP TABLE tbl_%s;\n' "$t" "$t" "$t" "$t" >"$SIFT_REGRESS_DIR/expected/$t.out"
done
"$pg" start || { echo "FAIL: the cluster does not start"; exit 1; }

expect() { # LABEL WANT: the output of the run names WANT and no other test of the batch
	local label=$1 want=$2 t
	grep -q "$want" "$tmp/out" || { echo "FAIL: $label: no mention of $want"; sed 's/^/    /' "$tmp/out" | tail -n 20; fail=1; }
	for t in "${names[@]}"; do
		[[ $t == "${want#*: }" || $t == "$want" ]] && continue
		! grep -qE "(LEFTOVER|not ok - )$t( |:)" "$tmp/out" || { echo "FAIL: $label: $t is named and is not guilty"; fail=1; }
	done
}

"$pg" regress "${names[@]}" >"$tmp/out" 2>&1 || { echo "FAIL: a clean batch of 20 failed"; tail -n 20 "$tmp/out"; fail=1; }
runs=$(grep -cE "^# All ${#names[@]} tests passed\.$" "$tmp/out")
oks=$(grep -cE '^ok [0-9]+ ' "$tmp/out")
[[ $runs == 1 && $oks == ${#names[@]} ]] || { echo "FAIL: a clean batch took $runs passes ($oks ok), want 1 (${#names[@]} ok)"; fail=1; }

# t13 leaves a table behind
printf 'CREATE TABLE leaked_by_t13 (a int);\n' >>"$SIFT_REGRESS_DIR/sql/t13.sql"
printf 'CREATE TABLE leaked_by_t13 (a int);\n' >>"$SIFT_REGRESS_DIR/expected/t13.out"
"$pg" regress "${names[@]}" >"$tmp/out" 2>&1 && { echo "FAIL: a batch with a leftover passed"; fail=1; }
grep -q 'LEFTOVER t13: .*leaked_by_t13' "$tmp/out" || { echo "FAIL: the leftover is not attributed to t13"; tail -n 20 "$tmp/out"; fail=1; }
expect leftover 't13'
printf 'CREATE TABLE tbl_t13 (a int);\nINSERT INTO tbl_t13 VALUES (1);\nSELECT a FROM tbl_t13;\nDROP TABLE tbl_t13;\n' >"$SIFT_REGRESS_DIR/sql/t13.sql"
sed -i '/leaked_by_t13/d' "$SIFT_REGRESS_DIR/expected/t13.out"

# t07 prints something else than its expected output
printf 'SELECT 2 AS two;\n' >>"$SIFT_REGRESS_DIR/sql/t07.sql"
printf 'SELECT 3 AS two;\n two \n-----\n   3\n(1 row)\n\n' >>"$SIFT_REGRESS_DIR/expected/t07.out"
"$pg" regress "${names[@]}" >"$tmp/out" 2>&1 && { echo "FAIL: a batch with a diff passed"; fail=1; }
grep -q 't07' "$tmp/out" || { echo "FAIL: the diff is not attributed to t07"; tail -n 20 "$tmp/out"; fail=1; }
expect diff 't07'
grep -q 't07' "$SIFT_TMP/regress/t01/regression.diffs" || { echo "FAIL: the first pass of the failed batch lost its regression.diffs to the cuts"; fail=1; }
cuts=$("$pg" psql -d postgres -qAt -c "SELECT count(*) FROM pg_database WHERE datname LIKE 'contrib_regression_t01_%'")
[[ $cuts == 0 ]] || { echo "FAIL: the cuts of the failed batch left $cuts databases in the cluster"; fail=1; }
[[ -e $SIFT_TMP/regress/cut/t07-1.report && ! -e $SIFT_TMP/regress/cut/t01-10.report ]] || { echo "FAIL: a diff runs only the test that differs alone, not the halves of the batch: $(ls "$SIFT_TMP/regress/cut" | tr "\n" " ")"; fail=1; }
printf 'CREATE TABLE tbl_t07 (a int);\nINSERT INTO tbl_t07 VALUES (1);\nSELECT a FROM tbl_t07;\nDROP TABLE tbl_t07;\n' >"$SIFT_REGRESS_DIR/sql/t07.sql"
printf 'CREATE TABLE tbl_t07 (a int);\nINSERT INTO tbl_t07 VALUES (1);\nSELECT a FROM tbl_t07;\n a \n---\n 1\n(1 row)\n\nDROP TABLE tbl_t07;\n' >"$SIFT_REGRESS_DIR/expected/t07.out"

# t05 leaves the table t06 creates: t06 fails in the batch, and alone it passes; the leftover is t05's
printf 'CREATE TABLE tbl_t06 (a int);\n' >>"$SIFT_REGRESS_DIR/sql/t05.sql"
printf 'CREATE TABLE tbl_t06 (a int);\n' >>"$SIFT_REGRESS_DIR/expected/t05.out"
"$pg" regress "${names[@]}" >"$tmp/out" 2>&1 && { echo "FAIL: a batch with a test that leaves another's table passed"; fail=1; }
grep -q 'LEFTOVER t05: .*tbl_t06' "$tmp/out" || { echo "FAIL: the leftover is not attributed to t05"; tail -n 20 "$tmp/out"; fail=1; }
! grep -qE '^not ok - t06|LEFTOVER t06' "$tmp/out" || { echo "FAIL: t06 is blamed for the table t05 left"; fail=1; }

# six tests print something else: the cuts name SIFT_BISECT_REDS of them and stop, the batch is red, and the tests they did not run alone are listed
printf 'CREATE TABLE tbl_t05 (a int);\nINSERT INTO tbl_t05 VALUES (1);\nSELECT a FROM tbl_t05;\nDROP TABLE tbl_t05;\n' >"$SIFT_REGRESS_DIR/sql/t05.sql"
printf 'CREATE TABLE tbl_t05 (a int);\nINSERT INTO tbl_t05 VALUES (1);\nSELECT a FROM tbl_t05;\n a \n---\n 1\n(1 row)\n\nDROP TABLE tbl_t05;\n' >"$SIFT_REGRESS_DIR/expected/t05.out"
for t in t02 t04 t06 t08 t10 t12; do
	printf 'SELECT 2 AS two;\n' >>"$SIFT_REGRESS_DIR/sql/$t.sql"
	printf 'SELECT 3 AS two;\n two \n-----\n   3\n(1 row)\n\n' >>"$SIFT_REGRESS_DIR/expected/$t.out"
done
SIFT_BISECT_REDS=2 "$pg" regress "${names[@]}" >"$tmp/out" 2>&1 && { echo "FAIL: a batch with six diffs passed"; fail=1; }
named=$(grep -cE '^diff .*/expected/t[0-9]+\.out' "$tmp/out")
[[ $named == 2 ]] || { echo "FAIL: the cuts named $named tests with SIFT_BISECT_REDS=2, want 2"; tail -n 20 "$tmp/out"; fail=1; }
grep -q 'not cutting further; not run alone: ' "$tmp/out" || { echo "FAIL: the cuts that stopped do not list the tests they did not run alone"; tail -n 20 "$tmp/out"; fail=1; }
named=$("$pg" regress "${names[@]}" 2>&1 | grep -cE '^diff .*/expected/t[0-9]+\.out')
[[ $named == 4 ]] || { echo "FAIL: the cuts named $named tests at the default SIFT_BISECT_REDS, want 4"; fail=1; }
for t in t02 t04 t06 t08 t10 t12; do
	printf 'CREATE TABLE tbl_%s (a int);\nINSERT INTO tbl_%s VALUES (1);\nSELECT a FROM tbl_%s;\nDROP TABLE tbl_%s;\n' "$t" "$t" "$t" "$t" >"$SIFT_REGRESS_DIR/sql/$t.sql"
	printf 'CREATE TABLE tbl_%s (a int);\nINSERT INTO tbl_%s VALUES (1);\nSELECT a FROM tbl_%s;\n a \n---\n 1\n(1 row)\n\nDROP TABLE tbl_%s;\n' "$t" "$t" "$t" "$t" >"$SIFT_REGRESS_DIR/expected/$t.out"
done

# tests in folders: a name with / is a path under sql/ and expected/, its database and its output directory are the name as one identifier (safe_id), and a name past
# the 44 bytes a database name leaves for it (19 are contrib_regression_) is cut and ends in a hash (a test name has 52 bytes at most: pg_regress names its session pg_regress/NAME,
# and a name PostgreSQL truncates at 63 bytes prints a NOTICE in the output of the test)
long=deep/in/a/folder/with/a/long_name_for_the_database
nested=("$long" sub/a sub/b)
nested_fixture() { # TEST TABLE: the fixture of the test TEST, which creates and drops TABLE
	mkdir -p "$SIFT_REGRESS_DIR/sql/$(dirname "$1")" "$SIFT_REGRESS_DIR/expected/$(dirname "$1")"
	printf 'CREATE TABLE %s (a int);\nINSERT INTO %s VALUES (1);\nSELECT a FROM %s;\nDROP TABLE %s;\n' "$2" "$2" "$2" "$2" >"$SIFT_REGRESS_DIR/sql/$1.sql"
	printf 'CREATE TABLE %s (a int);\nINSERT INTO %s VALUES (1);\nSELECT a FROM %s;\n a \n---\n 1\n(1 row)\n\nDROP TABLE %s;\n' "$2" "$2" "$2" "$2" >"$SIFT_REGRESS_DIR/expected/$1.out"
}
n=0
for t in "${nested[@]}"; do nested_fixture "$t" "tbl_n$((++n))"; done
"$pg" regress "${nested[@]}" >"$tmp/out" 2>&1 || { echo "FAIL: a clean batch of tests in folders failed"; tail -n 20 "$tmp/out"; fail=1; }
runs=$(grep -cE "^# All ${#nested[@]} tests passed\.$" "$tmp/out")
oks=$(grep -cE '^ok [0-9]+ ' "$tmp/out")
[[ $runs == 1 && $oks == ${#nested[@]} ]] || { echo "FAIL: a clean batch of tests in folders took $runs passes ($oks ok), want 1 (${#nested[@]} ok)"; fail=1; }

# sub/b leaves a table: the leftover is sub/b's, in a batch of three and alone, and the output of the first pass is in the directory of the first test as one identifier
printf 'CREATE TABLE leaked_by_sub_b (a int);\n' >>"$SIFT_REGRESS_DIR/sql/sub/b.sql"
printf 'CREATE TABLE leaked_by_sub_b (a int);\n' >>"$SIFT_REGRESS_DIR/expected/sub/b.out"
"$pg" regress "${nested[@]}" >"$tmp/out" 2>&1 && { echo "FAIL: a batch of tests in folders with a leftover passed"; fail=1; }
grep -q 'LEFTOVER sub/b: .*leaked_by_sub_b' "$tmp/out" || { echo "FAIL: the leftover is not attributed to sub/b"; tail -n 20 "$tmp/out"; fail=1; }
! grep -qE 'LEFTOVER (sub/a|deep/)|not ok - (sub/a|deep/)' "$tmp/out" || { echo "FAIL: a test in a folder is blamed for the table sub/b left"; fail=1; }
first=$(ls "$SIFT_TMP/regress" | grep -E '^deep__in__a' | grep -v report || true)
[[ ${#first} -le 32 && -n $first ]] || { echo "FAIL: the output of the first pass is in '$first', want one directory of at most 32 bytes"; fail=1; }
dbs=$("$pg" psql -d postgres -qAt -c "SELECT count(*) FROM pg_database WHERE datname ~ '^contrib_regression_(deep|sub)' AND datname <> 'contrib_regression_$first'")
[[ $dbs == 0 ]] || { echo "FAIL: the cuts of the batch in folders left $dbs databases in the cluster"; fail=1; }

# scripts/run/leftovers.allow names the test with its folders: the sed that reads it has / in the names, in a batch of one and of three
printf 'sub/b: table leaked_by_sub_b # the fixture of test-regress-batch.sh keeps it\n' >"$tmp/allow"
SIFT_LEFTOVERS_ALLOW=$tmp/allow "$pg" regress sub/b >"$tmp/out" 2>&1 || { echo "FAIL: a leftover listed in leftovers.allow for a test in a folder failed it"; tail -n 20 "$tmp/out"; fail=1; }
SIFT_LEFTOVERS_ALLOW=$tmp/allow "$pg" regress "${nested[@]}" >"$tmp/out" 2>&1 || { echo "FAIL: a leftover listed for a test in a folder failed a batch of three"; tail -n 20 "$tmp/out"; fail=1; }
nested_fixture sub/b tbl_n3

# sub/a prints something else: it is named, with its folder, and its diffs are kept
printf 'SELECT 2 AS two;\n' >>"$SIFT_REGRESS_DIR/sql/sub/a.sql"
printf 'SELECT 3 AS two;\n two \n-----\n   3\n(1 row)\n\n' >>"$SIFT_REGRESS_DIR/expected/sub/a.out"
"$pg" regress sub/a sub/b >"$tmp/out" 2>&1 && { echo "FAIL: a batch of tests in folders with a diff passed"; fail=1; }
grep -qE '^diff .*/expected/sub/a\.out' "$tmp/out" || { echo "FAIL: the diff is not attributed to sub/a"; tail -n 20 "$tmp/out"; fail=1; }
[[ -s $SIFT_TMP/regress/sub__a/regression.diffs ]] || { echo "FAIL: the first pass of the failed batch in folders lost its regression.diffs"; fail=1; }
nested_fixture sub/a tbl_n2

# a list longer than one batch runs in batches side by side (SIFT_REGRESS_JOBS), each on a cluster of its own: a clean list passes, a diff names its test and no other, and no cluster is left
par=()
for i in $(seq -w 1 60); do par+=("p$i"); nested_fixture "p$i" "tbl_p$i"; done
SIFT_REGRESS_JOBS=3 "$pg" regress "${par[@]}" >"$tmp/out" 2>&1 || { echo "FAIL: a clean parallel list failed"; tail -n 20 "$tmp/out"; fail=1; }
grep -q 'all 60 tests passed in [0-9]* batches' "$tmp/out" || { echo "FAIL: a list of 60 did not run in parallel batches"; tail -n 5 "$tmp/out"; fail=1; }
printf 'SELECT 2 AS two;\n' >>"$SIFT_REGRESS_DIR/sql/p33.sql"
printf 'SELECT 3 AS two;\n two \n-----\n   3\n(1 row)\n\n' >>"$SIFT_REGRESS_DIR/expected/p33.out"
SIFT_REGRESS_JOBS=3 "$pg" regress "${par[@]}" >"$tmp/out" 2>&1 && { echo "FAIL: a parallel list with a diff passed"; fail=1; }
grep -qE '^diff .*/expected/p33\.out' "$tmp/out" || { echo "FAIL: the diff of the parallel list is not attributed to p33"; tail -n 20 "$tmp/out"; fail=1; }
[[ -z $(grep -E '^not ok' "$tmp/out" | grep -v ' p33 ') ]] || { echo "FAIL: the parallel list names a test that is not guilty"; grep -E '^not ok' "$tmp/out"; fail=1; }
grep -q '1 of [0-9]* batches failed' "$tmp/out" || { echo "FAIL: the parallel list does not name its failed batch"; tail -n 5 "$tmp/out"; fail=1; }
[[ -z $(find "$SIFT_TMP/par" -name postmaster.pid) ]] || { echo "FAIL: the parallel list left a cluster running"; fail=1; }
nested_fixture p33 tbl_p33

# a block of ports that holds 2 batch clusters (SIFT_PORT_MAX, the block of a lane of scripts/ci.sh) runs 2 at a time, and one that holds none runs serially on the cluster
SIFT_PORT_MAX=$(( SIFT_PORT + 2 )) SIFT_REGRESS_JOBS=3 "$pg" regress "${par[@]}" >"$tmp/out" 2>&1 || { echo "FAIL: a parallel list in a block of 2 ports failed"; tail -n 20 "$tmp/out"; fail=1; }
grep -q ' 2 at a time' "$tmp/out" || { echo "FAIL: a parallel list in a block of 2 ports did not run 2 batches at a time"; tail -n 5 "$tmp/out"; fail=1; }
SIFT_PORT_MAX=$SIFT_PORT SIFT_REGRESS_JOBS=3 "$pg" regress "${par[@]}" >"$tmp/out" 2>&1 || { echo "FAIL: a parallel list in a block of one port failed"; tail -n 20 "$tmp/out"; fail=1; }
! grep -q 'at a time' "$tmp/out" || { echo "FAIL: a parallel list in a block of one port ran batches past it"; tail -n 5 "$tmp/out"; fail=1; }

# par_abort (the EXIT trap of regress_par) under set -e stops the batch clusters under its directory when no batch was started yet and when the batches already ended
abort_case() { # LABEL PID...: par_abort with slot_of holding PID... while a batch cluster runs under $tmp/abort
	SIFT_TMP=$tmp/abort/1 SIFT_PORT=$(( SIFT_PORT + 1 )) "$pg" start >/dev/null 2>&1 || { echo "FAIL: $1: the batch cluster does not start"; fail=1; return; }
	bash -c 'set -euo pipefail; . "$1/scripts/ci/procs.sh"; eval "$(sed -n "/^par_abort() {/,/^}/p" "$1/scripts/pgtest.sh")"
		dir=$2; shift 2; slot_of=(); for p; do slot_of[$p]=1; done; par_abort' _ "$REPO" "$tmp/abort" "${@:2}" ||
		{ echo "FAIL: $1: par_abort failed under set -e"; fail=1; }
	[[ -z $(find "$tmp/abort" -name postmaster.pid) ]] || { echo "FAIL: $1: par_abort left the batch cluster running"; fail=1; SIFT_TMP=$tmp/abort/1 SIFT_PORT=$(( SIFT_PORT + 1 )) "$pg" stop >/dev/null 2>&1; }
}
abort_case 'no batch started'
true & dead=$!; wait "$dead"
abort_case 'the batches ended' "$dead"
rm -rf "$tmp/abort"

# the server is gone (the watchdog of the run stopped it at its cap): the cut says so once and stops, it does not run every half into a refused connection
"$pg" stop >/dev/null 2>&1
SIFT_READY_SECS=2 "$pg" regress "${names[@]:0:8}" >"$tmp/out" 2>&1 && { echo "FAIL: a batch on a stopped server passed"; fail=1; }
gone=$(grep -c 'the server is gone' "$tmp/out")
[[ $gone == 1 ]] || { echo "FAIL: a batch on a stopped server said $gone times that the server is gone, want 1"; tail -n 20 "$tmp/out"; fail=1; }
refused=$(grep -c 'No such file' "$tmp/out")
(( refused <= 12 )) || { echo "FAIL: a batch on a stopped server printed $refused refused connections"; fail=1; }

(( fail == 0 )) && echo "regress batch ok: a clean batch is one run, a leftover, a diff and a table left to another test are each attributed to their test"
exit $fail
