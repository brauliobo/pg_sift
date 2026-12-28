#!/usr/bin/env bash
# Offline tests for scripts/ci/focus-gen.sh and scripts/ci/focus-merge.py:
# stubbed pgtest.sh and gcov in a two-test temp git repo. Seconds, no server.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
bad=0
fail() { echo "FAIL: $*" >&2; bad=1; }

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

FAKE=$T/repo
BIN=$T/bin
CACHE=$T/cache
STMP=$T/stmp
mkdir -p "$FAKE/scripts/ci" "$FAKE/scripts/build" "$FAKE/test/sql" "$BIN" "$STMP"

cp "$REPO/scripts/ci/focus-gen.sh" "$FAKE/scripts/ci/focus-gen.sh"
cp "$REPO/scripts/ci/focus-merge.py" "$FAKE/scripts/ci/focus-merge.py"
cp "$REPO/scripts/build/source-snapshot.sh" "$FAKE/scripts/build/source-snapshot.sh"
cp "$REPO/scripts/build/sha256.sh" "$FAKE/scripts/build/sha256.sh"
chmod +x "$FAKE/scripts/ci/focus-gen.sh" "$FAKE/scripts/ci/focus-merge.py" "$FAKE/scripts/build/sha256.sh"

printf 'SELECT 1;\n' >"$FAKE/test/sql/t1.sql"
printf 'SELECT 2;\n' >"$FAKE/test/sql/t2.sql"

cat >"$FAKE/scripts/build/sql-parts.sh" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod +x "$FAKE/scripts/build/sql-parts.sh"

cat >"$FAKE/scripts/pgtest.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
cmd=${1:-}
shift || true
log=${STUB_LOG:?}
printf '%s %s (no_bisect=%s)\n' "$cmd" "$*" "${SIFT_REGRESS_NO_BISECT:-}" >>"$log"
case "$cmd" in
	install)
		mkdir -p "$SIFT_BUILD_DIR/src"
		: >"$SIFT_BUILD_DIR/src/a.gcno"
		exit 0
		;;
	start)
		exit 0
		;;
	psql)
		mkdir -p "$SIFT_BUILD_DIR/src"
		printf 'psql\n' >"$SIFT_BUILD_DIR/src/.last_cmd"
		printf 'load\n' >"$SIFT_BUILD_DIR/src/a.gcda"
		[[ ${STUB_FAIL_LOAD:-0} == 0 ]] || exit 2
		;;
	regress)
		t=${1:-}
		gcda_dir=${GCOV_PREFIX:+$GCOV_PREFIX/src}
		gcda_dir=${gcda_dir:-$SIFT_BUILD_DIR/src}
		mkdir -p "$gcda_dir" "$SIFT_BUILD_DIR/src"
		printf 'regress\n' >"$SIFT_BUILD_DIR/src/.last_cmd"
		if [[ ${STUB_MISSING_GCDA:-0} == 0 ]]; then
			printf '%s\n' "$t" >"$gcda_dir/a.gcda"
		fi
		if [[ ${STUB_DIFF_REGRESS:-} == "$t" ]]; then
			mkdir -p "$SIFT_TMP/regress/$t"
			printf -- '--- expected\n+++ actual\n@@ -1 +1 @@\n-old\n+new\n' >"$SIFT_TMP/regress/$t/regression.diffs"
			printf 'diff\n' >"$SIFT_TMP/regress/$t.report"
			exit 1
		fi
		if [[ ${STUB_CRASH_REGRESS:-} == "$t" ]]; then
			mkdir -p "$SIFT_TMP/regress/$t"
			printf -- '--- expected\n+++ actual\n' >"$SIFT_TMP/regress/$t/regression.diffs"
			printf 'not ok - leaks memory or resources\n' >"$SIFT_TMP/regress/$t.report"
			exit 1
		fi
		if [[ ${STUB_HANG_REGRESS:-} == "$t" ]]; then
			mkdir -p "$SIFT_TMP/regress/$t"
			printf -- '--- expected\n+++ actual\n@@ -1 +1 @@\n-old\n+new\n' >"$SIFT_TMP/regress/$t/regression.diffs"
			exec sleep 10
		fi
		[[ ${STUB_FAIL_REGRESS:-} != "$t" ]] || exit 3
		;;
	stop)
		last=$(cat "$SIFT_BUILD_DIR/src/.last_cmd" 2>/dev/null || echo "")
		[[ ${STUB_FAIL_STOP:-0} == 0 ]] || { [[ ${STUB_FAIL_STOP:-} != "$last" && ${STUB_FAIL_STOP:-} != 1 ]] || exit 4; }
		;;
	*)
		exit 1
		;;
esac
EOF
chmod +x "$FAKE/scripts/pgtest.sh"

cat >"$BIN/pg_config" <<'EOF'
#!/usr/bin/env bash
echo "PostgreSQL 18.0-stub"
EOF
cat >"$BIN/gcov" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ ${1:-} == --version ]]; then
	echo "gcov (stub) 16.0"
	exit 0
fi
if [[ -n ${STUB_GCOV_LOG:-} ]]; then
	printf '%s\n' "$*" >>"$STUB_GCOV_LOG"
fi
[[ ${STUB_GCOV_FAIL:-0} == 0 ]] || { echo "gcov: corrupt profile" >&2; exit 1; }
[[ ${STUB_GCOV_CORRUPT:-0} == 0 ]] || { echo "{not-json"; exit 0; }
gcda=""
for a in "$@"; do
	[[ $a == *.gcda ]] && gcda=$a
done
tag=$(cat "$gcda" 2>/dev/null || echo "")
case "$tag" in
	load)
		printf '{"files":[{"file":"src/a.c","functions":[{"name":"loaded","execution_count":1}]}]}\n'
		;;
	t1)
		printf '{"files":[{"file":"src/a.c","functions":[{"name":"loaded","execution_count":1},{"name":"common","execution_count":1},{"name":"fn1.isra.0","execution_count":2}],"lines":[{"line_number":10,"count":2,"branches":[{"count":2,"fallthrough":true,"throw":false}]}]}]}\n'
		;;
	t2)
		if [[ ${STUB_T2_EMPTY:-0} == 1 ]]; then
			printf '{"files":[{"file":"src/a.c","functions":[{"name":"loaded","execution_count":1}]}]}\n'
		else
			printf '{"files":[{"file":"src/a.c","functions":[{"name":"loaded","execution_count":1},{"name":"common","execution_count":1},{"name":"fn2","execution_count":1}]}]}\n'
		fi
		;;
	*)
		printf '{"files":[]}\n'
		;;
esac
EOF
chmod +x "$BIN/pg_config" "$BIN/gcov"

(
	cd "$FAKE" || exit 1
	git init -q
	git config user.name test
	git config user.email test@example.com
	git add .
	git commit -q -m init
)

snap() {
	python3 -I -c '
import os, sys
d = sys.argv[1]
out = {}
for r, _, fs in os.walk(d):
    for f in sorted(fs):
        p = os.path.join(r, f)
        rel = os.path.relpath(p, d)
        out[rel] = (open(p).read(), os.stat(p).st_mtime_ns)
for k in sorted(out):
    print(k, repr(out[k][0]), out[k][1])
' "$1"
}

run_gen() {
	local log=$1; shift
	: >"$log"
	PATH="$BIN:$PATH" SIFT_FOCUS_CACHE="$CACHE" SIFT_TMP="$STMP" STUB_LOG="$log" \
		HOT_PCT=50 "$FAKE/scripts/ci/focus-gen.sh" "$@"
}

# Baseline: valid full run populates _hot.tsv, t1.tsv, t2.tsv with filtered rows
out=$(run_gen "$T/base.log" 2>&1); rc=$?
(( rc == 0 )) || fail "baseline full run failed (rc=$rc): $out"
[[ $(cat "$FAKE/scripts/focus/_hot.tsv") == $'=hot\tsrc/a.c:common' ]] || fail "unexpected _hot.tsv"
[[ $(cat "$FAKE/scripts/focus/t1.tsv") == $'t1\tsrc/a.c:fn1' ]] || fail "unexpected t1.tsv"
[[ $(cat "$FAKE/scripts/focus/t2.tsv") == $'t2\tsrc/a.c:fn2' ]] || fail "unexpected t2.tsv"
base_snap=$(snap "$FAKE/scripts/focus")

# 1. Duplicate and invalid test names in a two-test tree must fail and not mutate scripts/focus/
out=$(run_gen "$T/dup.log" t1 t1 2>&1); rc=$?
(( rc != 0 )) || fail "duplicate name 't1 t1' succeeded"
[[ $(snap "$FAKE/scripts/focus") == "$base_snap" ]] || fail "duplicate name mutated scripts/focus/"
for bad_name in missing ../t1 _hot; do
	out=$(run_gen "$T/bad.log" "$bad_name" 2>&1); rc=$?
	(( rc != 0 )) || fail "invalid name '$bad_name' succeeded"
	[[ $(snap "$FAKE/scripts/focus") == "$base_snap" ]] || fail "invalid name '$bad_name' mutated scripts/focus/"
done

# 2. Failed load must fail, still run stop, and not mutate scripts/focus/
out=$(STUB_FAIL_LOAD=1 run_gen "$T/load.log" t1 2>&1); rc=$?
(( rc != 0 )) || fail "failed load succeeded"
grep -q '^stop ' "$T/load.log" || fail "stop was not run after failed load"
[[ $(snap "$FAKE/scripts/focus") == "$base_snap" ]] || fail "failed load mutated scripts/focus/"

# 3. Failed regression must fail, still run stop, and not mutate scripts/focus/
out=$(STUB_FAIL_REGRESS=t1 run_gen "$T/reg.log" t1 2>&1); rc=$?
(( rc != 0 )) || fail "failed regress succeeded"
grep -q '^stop ' "$T/reg.log" || fail "stop was not run after failed regress"
[[ $(snap "$FAKE/scripts/focus") == "$base_snap" ]] || fail "failed regress mutated scripts/focus/"

# 4. Failed stop must fail and not mutate scripts/focus/
out=$(STUB_FAIL_STOP=1 run_gen "$T/stop.log" t1 2>&1); rc=$?
(( rc != 0 )) || fail "failed stop succeeded"
[[ $(snap "$FAKE/scripts/focus") == "$base_snap" ]] || fail "failed stop mutated scripts/focus/"

# 5. Both regression and stop failing must report both statuses and not mutate scripts/focus/
out=$(STUB_FAIL_REGRESS=t1 STUB_FAIL_STOP=regress run_gen "$T/both.log" t1 2>&1); rc=$?
(( rc != 0 )) || fail "both regress and stop failing succeeded"
[[ $out == *"failed (exit 3)"* && $out == *"stop failed"* && $out == *"(exit 4)"* ]] ||
	fail "did not report both failure statuses: $out"
[[ $(snap "$FAKE/scripts/focus") == "$base_snap" ]] || fail "both failing mutated scripts/focus/"

# 6. Missing or corrupt profiles must fail and not mutate scripts/focus/
out=$(STUB_MISSING_GCDA=1 run_gen "$T/missing.log" t1 2>&1); rc=$?
(( rc != 0 )) || fail "missing .gcda succeeded"
[[ $(snap "$FAKE/scripts/focus") == "$base_snap" ]] || fail "missing .gcda mutated scripts/focus/"

out=$(STUB_GCOV_FAIL=1 run_gen "$T/gcovfail.log" t1 2>&1); rc=$?
(( rc != 0 )) || fail "gcov error succeeded"
[[ $(snap "$FAKE/scripts/focus") == "$base_snap" ]] || fail "gcov error mutated scripts/focus/"

out=$(STUB_GCOV_CORRUPT=1 run_gen "$T/corrupt.log" t1 2>&1); rc=$?
(( rc != 0 )) || fail "corrupt gcov JSON succeeded"
[[ $(snap "$FAKE/scripts/focus") == "$base_snap" ]] || fail "corrupt gcov JSON mutated scripts/focus/"

# 7. Valid empty coverage survives in partial mode while preserving unrelated bytes, mtimes and _hot.tsv
t1_before=$(snap "$FAKE/scripts/focus" | grep '^t1\.tsv ')
hot_before=$(snap "$FAKE/scripts/focus" | grep '^_hot\.tsv ')
out=$(STUB_T2_EMPTY=1 run_gen "$T/empty.log" t2 2>&1); rc=$?
(( rc == 0 )) || fail "valid empty coverage failed (rc=$rc): $out"
[[ $(cat "$FAKE/scripts/focus/t2.tsv") == $'t2\t' ]] || fail "empty coverage row mismatch: $(cat "$FAKE/scripts/focus/t2.tsv")"
[[ $(snap "$FAKE/scripts/focus" | grep '^t1\.tsv ') == "$t1_before" ]] || fail "partial run rewrote unrelated t1.tsv"
[[ $(snap "$FAKE/scripts/focus" | grep '^_hot\.tsv ') == "$hot_before" ]] || fail "partial run rewrote _hot.tsv"

# 8. Strict --raw-profile mode: no bisect, no load/hot filtering, no scripts/focus/ writes
focus_before=$(snap "$FAKE/scripts/focus")
out=$(run_gen "$T/raw_empty_args.log" --raw-profile "$T/raw_none" 2>&1); rc=$?
(( rc != 0 )) || fail "--raw-profile without tests succeeded"
[[ $(snap "$FAKE/scripts/focus") == "$focus_before" ]] || fail "--raw-profile without tests mutated scripts/focus/"

: >"$T/gcov.log"
out=$(STUB_GCOV_LOG="$T/gcov.log" STUB_T2_EMPTY=1 run_gen "$T/raw.log" --raw-profile "$T/raw_out" t1 t2 2>&1); rc=$?
(( rc == 0 )) || fail "--raw-profile failed (rc=$rc): $out"
[[ $(snap "$FAKE/scripts/focus") == "$focus_before" ]] || fail "--raw-profile mutated scripts/focus/"
! grep -q '^psql ' "$T/raw.log" || fail "--raw-profile ran load psql"
grep -q '^regress t1 (no_bisect=1)$' "$T/raw.log" || fail "--raw-profile did not set SIFT_REGRESS_NO_BISECT=1"
grep -q -- '--branch-probabilities --branch-counts' "$T/gcov.log" || fail "--raw-profile did not request branch counts/probabilities"
[[ -f $T/raw_out/meta.json && -f $T/raw_out/profiles/t1.jsonl && -f $T/raw_out/profiles/t2.jsonl ]] ||
	fail "--raw-profile did not write meta.json and profile files"
grep -q '"fn1.isra.0"' "$T/raw_out/profiles/t1.jsonl" || fail "--raw-profile stripped compiler suffix"
grep -q '"loaded"' "$T/raw_out/profiles/t1.jsonl" || fail "--raw-profile subtracted load function"
grep -q '"branches"' "$T/raw_out/profiles/t1.jsonl" || fail "--raw-profile dropped branch data"

# 9. --raw-profile fails cleanly on regress failure, missing .gcda, or corrupt gcov without publishing partial output
out=$(STUB_FAIL_REGRESS=t2 run_gen "$T/raw_fail.log" --raw-profile "$T/raw_fail_out" t1 t2 2>&1); rc=$?
(( rc != 0 )) || fail "--raw-profile with failing t2 succeeded"
grep -q '^stop ' "$T/raw_fail.log" || fail "--raw-profile did not stop after failing t2"
[[ ! -e $T/raw_fail_out/meta.json && ! -e $T/raw_fail_out/profiles/t1.jsonl ]] ||
	fail "--raw-profile published partial output after failure"
[[ $(snap "$FAKE/scripts/focus") == "$focus_before" ]] || fail "--raw-profile failure mutated scripts/focus/"

out=$(STUB_MISSING_GCDA=1 run_gen "$T/raw_miss.log" --raw-profile "$T/raw_miss_out" t1 2>&1); rc=$?
(( rc != 0 )) || fail "--raw-profile with missing .gcda succeeded"
[[ ! -e $T/raw_miss_out/meta.json ]] || fail "--raw-profile published meta.json on missing .gcda"

out=$(STUB_GCOV_CORRUPT=1 run_gen "$T/raw_corrupt.log" --raw-profile "$T/raw_corrupt_out" t1 2>&1); rc=$?
(( rc != 0 )) || fail "--raw-profile with corrupt gcov JSON succeeded"
[[ ! -e $T/raw_corrupt_out/meta.json ]] || fail "--raw-profile published meta.json on corrupt gcov JSON"

# 10. --allow-regress-diff requires --raw-profile, accepts diff-only failures, rejects crashes and non-diff failures
out=$(run_gen "$T/allow_no_raw.log" --allow-regress-diff t1 2>&1); rc=$?
(( rc != 0 )) || fail "--allow-regress-diff without --raw-profile succeeded"

out=$(STUB_DIFF_REGRESS=t2 run_gen "$T/allow_diff.log" --raw-profile "$T/allow_diff_out" --allow-regress-diff t1 t2 2>&1); rc=$?
(( rc == 0 )) || fail "--allow-regress-diff failed on diff-only regress failure (rc=$rc): $out"
[[ -f $T/allow_diff_out/meta.json && -f $T/allow_diff_out/profiles/t2.jsonl ]] ||
	fail "--allow-regress-diff did not export profiles after diff-only failure"

out=$(STUB_CRASH_REGRESS=t2 run_gen "$T/allow_crash.log" --raw-profile "$T/allow_crash_out" --allow-regress-diff t1 t2 2>&1); rc=$?
(( rc != 0 )) || fail "--allow-regress-diff accepted a leak/crash failure"
[[ ! -e $T/allow_crash_out/meta.json ]] || fail "--allow-regress-diff published output on crash"

out=$(STUB_FAIL_REGRESS=t2 run_gen "$T/allow_nodiff.log" --raw-profile "$T/allow_nodiff_out" --allow-regress-diff t1 t2 2>&1); rc=$?
(( rc != 0 )) || fail "--allow-regress-diff accepted a failure without regression.diffs"
[[ ! -e $T/allow_nodiff_out/meta.json ]] || fail "--allow-regress-diff published output without regression.diffs"

# 11. Parallel --raw-profile --jobs 2 uses GCOV_PREFIX isolation and publishes all profiles (or none on failure)
out=$(run_gen "$T/raw_par.log" --raw-profile "$T/raw_par_out" --jobs 2 t1 t2 2>&1); rc=$?
(( rc == 0 )) || fail "--raw-profile --jobs 2 failed (rc=$rc): $out"
[[ -f $T/raw_par_out/meta.json && -f $T/raw_par_out/profiles/t1.jsonl && -f $T/raw_par_out/profiles/t2.jsonl ]] ||
	fail "--raw-profile --jobs 2 did not write meta.json and all profile files"
grep -q '"fn1.isra.0"' "$T/raw_par_out/profiles/t1.jsonl" || fail "--raw-profile --jobs 2 dropped fn1"
grep -q '"fn2"' "$T/raw_par_out/profiles/t2.jsonl" || fail "--raw-profile --jobs 2 dropped fn2"

out=$(STUB_FAIL_REGRESS=t2 run_gen "$T/raw_par_fail.log" --raw-profile "$T/raw_par_fail_out" --jobs 2 t1 t2 2>&1); rc=$?
(( rc != 0 )) || fail "--raw-profile --jobs 2 with failing t2 succeeded"
[[ ! -e $T/raw_par_fail_out/meta.json && ! -e $T/raw_par_fail_out/profiles/t1.jsonl ]] ||
	fail "--raw-profile --jobs 2 published partial output after failure"

# 12. Per-test timeout fails fast even with --allow-regress-diff and stops the cluster
if command -v timeout >/dev/null 2>&1 || command -v gtimeout >/dev/null 2>&1; then
	out=$(SIFT_FOCUS_TEST_TIMEOUT=1 STUB_HANG_REGRESS=t2 run_gen "$T/raw_to.log" --raw-profile "$T/raw_to_out" --allow-regress-diff t1 t2 2>&1); rc=$?
	(( rc != 0 )) || fail "hung regress test under SIFT_FOCUS_TEST_TIMEOUT=1 succeeded"
	[[ $out == *"timed out after 1s"* ]] || fail "missing timeout diagnostic: $out"
	grep -q '^stop ' "$T/raw_to.log" || fail "stop was not run after timed-out regress"
	[[ ! -e $T/raw_to_out/meta.json && ! -e $T/raw_to_out/profiles/t1.jsonl ]] ||
		fail "timed-out --raw-profile published partial output"
fi

# 13. postgres/ C source layout: finds .gcno/.gcda under $SIFT_BUILD_DIR/postgres, retains postgres/ + include/, drops /usr/include/
FAKE_PG=$T/repo-pg
CACHE_PG=$T/cache-pg
mkdir -p "$FAKE_PG/scripts/ci" "$FAKE_PG/scripts/build" "$FAKE_PG/test/sql" "$FAKE_PG/postgres"
cp "$REPO/scripts/ci/focus-gen.sh" "$FAKE_PG/scripts/ci/focus-gen.sh"
cp "$REPO/scripts/ci/focus-merge.py" "$FAKE_PG/scripts/ci/focus-merge.py"
cp "$REPO/scripts/build/source-snapshot.sh" "$FAKE_PG/scripts/build/source-snapshot.sh"
cp "$REPO/scripts/build/sha256.sh" "$FAKE_PG/scripts/build/sha256.sh"
cp "$FAKE/scripts/build/sql-parts.sh" "$FAKE_PG/scripts/build/sql-parts.sh"
printf 'SELECT 1;\n' >"$FAKE_PG/test/sql/t1.sql"
printf 'SELECT 2;\n' >"$FAKE_PG/test/sql/t2.sql"
printf 'int pg_fn(void) { return 0; }\n' >"$FAKE_PG/postgres/a.c"
cat >"$FAKE_PG/scripts/pgtest.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
cmd=${1:-}; shift || true
case "$cmd" in
	install) mkdir -p "$SIFT_BUILD_DIR/postgres"; : >"$SIFT_BUILD_DIR/postgres/a.gcno" ;;
	start|stop) ;;
	regress)
		t=${1:-}
		gcda_dir=${GCOV_PREFIX:+$GCOV_PREFIX/postgres}
		gcda_dir=${gcda_dir:-$SIFT_BUILD_DIR/postgres}
		mkdir -p "$gcda_dir"
		printf '%s\n' "$t" >"$gcda_dir/a.gcda"
		;;
	*) exit 1 ;;
esac
EOF
chmod +x "$FAKE_PG/scripts/pgtest.sh"
cat >"$BIN/gcov-pg" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ ${1:-} == --version ]] && { echo "gcov (stub) 16.0"; exit 0; }
printf '{"current_working_directory":"/work/tree","data_file":"/build/postgres/a.gcda","files":[{"file":"postgres/a.c","functions":[{"name":"pg_fn","execution_count":1}],"lines":[{"line_number":1,"count":1,"branches":[{"count":1}]}]},{"file":"/work/tree/include/b.h","functions":[],"lines":[{"line_number":2,"count":1,"branches":[{"count":1}]}]},{"file":"/usr/include/sys.h","functions":[{"name":"sys_fn","execution_count":1}],"lines":[{"line_number":3,"count":1}]}]}\n'
EOF
chmod +x "$BIN/gcov-pg"
(
	cd "$FAKE_PG" || exit 1
	git init -q
	git config user.name test
	git config user.email test@example.com
	git add .
	git commit -q -m init
)
BIN_PG=$T/bin-pg
mkdir -p "$BIN_PG"
cp "$BIN/pg_config" "$BIN_PG/pg_config"
cp "$BIN/gcov-pg" "$BIN_PG/gcov"
out=$(PATH="$BIN_PG:$PATH" SIFT_FOCUS_CACHE="$CACHE_PG" SIFT_TMP="$STMP" "$FAKE_PG/scripts/ci/focus-gen.sh" --raw-profile "$T/raw_pg_out" --jobs 2 t1 t2 2>&1); rc=$?
(( rc == 0 )) || fail "postgres/ layout --raw-profile --jobs 2 failed (rc=$rc): $out"
grep -q '"gcno_count": 1' "$T/raw_pg_out/meta.json" || fail "postgres/ layout meta.json wrong gcno_count: $(cat "$T/raw_pg_out/meta.json")"
grep -q '"postgres/a.c"' "$T/raw_pg_out/profiles/t1.jsonl" || fail "postgres/ layout dropped postgres/a.c"
grep -q '"/work/tree/include/b.h"' "$T/raw_pg_out/profiles/t1.jsonl" || fail "postgres/ layout dropped include/b.h"
! grep -q '"/usr/include/sys.h"' "$T/raw_pg_out/profiles/t1.jsonl" || fail "postgres/ layout retained /usr/include/sys.h"

if (( bad == 0 )); then
	echo "focus-measurement: ok"
fi
exit "$bad"
