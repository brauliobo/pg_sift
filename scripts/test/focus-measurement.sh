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
		mkdir -p "$SIFT_BUILD_DIR/src"
		printf 'regress\n' >"$SIFT_BUILD_DIR/src/.last_cmd"
		if [[ ${STUB_MISSING_GCDA:-0} == 0 ]]; then
			printf '%s\n' "$t" >"$SIFT_BUILD_DIR/src/a.gcda"
		fi
		if [[ ${STUB_HANG_REGRESS:-} == "$t" ]]; then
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

# 8. Per-test timeout fails fast, stops the cluster, and does not mutate scripts/focus/
focus_before=$(snap "$FAKE/scripts/focus")
if command -v timeout >/dev/null 2>&1 || command -v gtimeout >/dev/null 2>&1; then
	out=$(SIFT_FOCUS_TEST_TIMEOUT=1 STUB_HANG_REGRESS=t2 run_gen "$T/to.log" t1 t2 2>&1); rc=$?
	(( rc != 0 )) || fail "hung regress test under SIFT_FOCUS_TEST_TIMEOUT=1 succeeded"
	[[ $out == *"timed out after 1s"* ]] || fail "missing timeout diagnostic: $out"
	grep -q '^stop ' "$T/to.log" || fail "stop was not run after timed-out regress"
	[[ $(snap "$FAKE/scripts/focus") == "$focus_before" ]] ||
		fail "timed-out run mutated scripts/focus/"
fi

# 9. postgres/ C source layout: finds .gcda under $SIFT_BUILD_DIR/postgres, retains postgres/ + include/, drops /usr/include/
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
	psql) mkdir -p "$SIFT_BUILD_DIR/postgres"; printf 'load\n' >"$SIFT_BUILD_DIR/postgres/a.gcda" ;;
	regress)
		t=${1:-}
		mkdir -p "$SIFT_BUILD_DIR/postgres"
		printf '%s\n' "$t" >"$SIFT_BUILD_DIR/postgres/a.gcda"
		;;
	*) exit 1 ;;
esac
EOF
chmod +x "$FAKE_PG/scripts/pgtest.sh"
cat >"$BIN/gcov-pg" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ ${1:-} == --version ]] && { echo "gcov (stub) 16.0"; exit 0; }
gcda=""
for a in "$@"; do [[ $a == *.gcda ]] && gcda=$a; done
tag=$(cat "$gcda" 2>/dev/null || echo "")
case "$tag" in
	load) printf '{"current_working_directory":"/work/tree","files":[{"file":"postgres/a.c","functions":[{"name":"loaded","execution_count":1}]}]}\n' ;;
	t1) printf '{"current_working_directory":"/work/tree","files":[{"file":"postgres/a.c","functions":[{"name":"loaded","execution_count":1},{"name":"pg_fn","execution_count":1}]},{"file":"/work/tree/include/b.h","functions":[{"name":"hdr_fn","execution_count":1}]},{"file":"/usr/include/sys.h","functions":[{"name":"sys_fn","execution_count":1}]}]}\n' ;;
	t2) printf '{"current_working_directory":"/work/tree","files":[{"file":"postgres/a.c","functions":[{"name":"loaded","execution_count":1},{"name":"pg_fn2","execution_count":1}]}]}\n' ;;
	*) printf '{"files":[]}\n' ;;
esac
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
out=$(PATH="$BIN_PG:$PATH" SIFT_FOCUS_CACHE="$CACHE_PG" SIFT_TMP="$STMP" HOT_PCT=50 "$FAKE_PG/scripts/ci/focus-gen.sh" 2>&1); rc=$?
(( rc == 0 )) || fail "postgres/ layout full run failed (rc=$rc): $out"
grep -q 'postgres/a.c:pg_fn' "$FAKE_PG/scripts/focus/t1.tsv" || fail "postgres/ layout dropped postgres/a.c:pg_fn"
grep -q 'include/b.h:hdr_fn' "$FAKE_PG/scripts/focus/t1.tsv" || fail "postgres/ layout dropped include/b.h:hdr_fn"
! grep -q 'sys_fn' "$FAKE_PG/scripts/focus/t1.tsv" || fail "postgres/ layout retained /usr/include/sys.h"

if (( bad == 0 )); then
	echo "focus-measurement: ok"
fi
exit "$bad"
