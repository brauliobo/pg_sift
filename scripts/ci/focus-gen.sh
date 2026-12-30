#!/usr/bin/env bash
# scripts/focus/NAME.tsv, the table of `scripts/ci.sh affected --focus` (one file for each regression test, and _hot.tsv): for each regression test, the functions of src/ it executes, measured with gcov.
#
#   scripts/ci/focus-gen.sh --missing    the tests that have no table yet (every selection runs them until they have one)
#   scripts/ci/focus-gen.sh [TEST...]    PostgreSQL 18 (SIFT_TMP, SIFT_PORT as scripts/pgtest.sh); no names: every test of test/sql and the hot list is made again
#
# A coverage build in a private copy of the tracked sources and one cluster life for each test (started with no counters, stopped when the test ends: a process
# writes its counters when it exits, and the first test after a start runs the shared state a feature sets up on first use, so a row would depend on the order
# of the tests otherwise). What the library executes on load (CREATE EXTENSION) is left out, and so is every function that more than HOT_PCT (10) percent of the tests execute: a change
# there can break any of them, `affected --focus` runs the tests of the area for it. With names, only their rows are replaced, and a file is written only when its bytes
# change (a new test registers with `scripts/ci/focus-gen.sh NAME`); the hot list stays as it is.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
source "$REPO/scripts/build/source-snapshot.sh"
TEST_TIMEOUT_SECS=${SIFT_FOCUS_TEST_TIMEOUT:-300}
TEST_TIMEOUT=()
[[ $TEST_TIMEOUT_SECS =~ ^[0-9]+$ ]] || { echo "focus-gen: SIFT_FOCUS_TEST_TIMEOUT must be a non-negative integer: $TEST_TIMEOUT_SECS" >&2; exit 1; }
if (( TEST_TIMEOUT_SECS > 0 )); then
	for tm in timeout gtimeout; do
		if command -v "$tm" >/dev/null 2>&1; then
			TEST_TIMEOUT=("$tm" -k 20 "$TEST_TIMEOUT_SECS")
			break
		fi
	done
fi
if [[ ${1:-} == --missing ]]; then
	source "$REPO/scripts/ci/focus.sh"
	mapfile -t missing < <(focus_unmeasured)
	(( ${#missing[@]} )) || { echo "focus-gen: every test has a table"; exit 0; }
	set -- ${missing[@]+"${missing[@]}"}
fi
TESTS=("$@")
ALL=0
if (( ${#TESTS[@]} == 0 )); then
	ALL=1
	mapfile -t TESTS < <(cd "$REPO/test/sql" && find . -name '*.sql' | sed 's|^\./||; s|\.sql$||' | LC_ALL=C sort)
else
	declare -A _seen=()
	for t in ${TESTS[@]+"${TESTS[@]}"}; do
		if [[ -z $t || $t == _hot || $t == /* || $t == .. || $t == ../* || $t == */.. || $t == */../* || $t == *[[:space:]]* || ! -f $REPO/test/sql/$t.sql ]]; then
			echo "focus-gen: unknown or invalid test: $t" >&2
			exit 1
		fi
		if [[ -n ${_seen[$t]+x} ]]; then
			echo "focus-gen: duplicate test: $t" >&2
			exit 1
		fi
		_seen[$t]=1
	done
	unset _seen
fi
(( ${#TESTS[@]} > 0 )) || { echo "focus-gen: no tests found under test/sql" >&2; exit 1; }
CACHE=${SIFT_FOCUS_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/sift-focus}
CACHE=${CACHE%/}
WORK=${SIFT_TMP:-/tmp/sift-focus-$$}/focus
mkdir -p "$(dirname "$CACHE")" "$WORK/cov" "$WORK/stage"
exec 9>"$CACHE.lock"
if command -v flock >/dev/null 2>&1; then flock 9; else perl -e 'flock(STDIN, 2) or die "lock: $!"' <&9; fi
mkdir -p "$CACHE/tree" "$CACHE/build" "$CACHE/root"
copy_git_sources "$REPO" "$WORK/stage"
DLSUFFIX=.so
[[ $(uname) != Darwin ]] || DLSUFFIX=.dylib
sql_targets=$(cd "$REPO" && scripts/build/sql-parts.sh targets)
excludes=(--exclude=/.build-dir --exclude=/.sql-parts.stamp --exclude="/pg_sift$DLSUFFIX" --exclude=/rust/target)
for t in $sql_targets; do excludes+=(--exclude="/$t"); done
rsync -rlp --checksum --delete ${excludes[@]+"${excludes[@]}"} "$WORK/stage/" "$CACHE/tree/"
rm -rf "$WORK/stage"
cd "$CACHE/tree"
stamp=$(pg_config --version --configure --cppflags 2>/dev/null | scripts/build/sha256.sh | cut -c1-16)
if [[ $(cat "$CACHE/.stamp" 2>/dev/null || true) != "$stamp" ]]; then
	rm -rf "${CACHE:?}/build" "${CACHE:?}/root"
	mkdir -p "$CACHE/build" "$CACHE/root"
	printf '%s\n' "$stamp" >"$CACHE/.stamp"
fi
export COPT=--coverage SHLIB_LINK=--coverage SIFT_TMP=$WORK/cluster SIFT_ROOT=$CACHE/root SIFT_SUDO='' SIFT_BUILD_DIR=$CACHE/build SIFT_FAST_DEBUG=1 SIFT_REGRESS_NO_BISECT=1
export CCACHE_BASEDIR=$CACHE/tree
[[ ${SIFT_FOCUS_NO_CACHE:-} != 1 ]] || export CCACHE_DISABLE=1
unset SANITIZE SIFT_TESTING SIFT_HARDEN SIFT_LTO SIFT_UBSAN_SET SIFT_POINTER_OVERFLOW VULKAN SIFT_INITDB_TEMPLATE INITDB_TEMPLATE
trap 'scripts/pgtest.sh stop >/dev/null 2>&1 || true; [[ -n ${KEEP:-} ]] || rm -rf "$WORK"' EXIT
scripts/pgtest.sh install >"$WORK/build.log" 2>&1 || { tail -n 20 "$WORK/build.log" >&2; exit 1; }

if [[ -d $CACHE/tree/postgres && ! -d $CACHE/tree/src ]]; then
	C_SUBDIR=postgres
elif [[ -d $SIFT_BUILD_DIR/postgres && ! -d $SIFT_BUILD_DIR/src ]]; then
	C_SUBDIR=postgres
else
	C_SUBDIR=src
fi

# the functions run since the counters were reset, as JSON on stdout: {"postgres/agg/topn/topn.c": ["sift_agg_topn_explain", ...]}
executed() {
	local f=()
	mapfile -t f < <(find "$SIFT_BUILD_DIR/$C_SUBDIR" -name '*.gcda' | LC_ALL=C sort)
	if (( ${#f[@]} == 0 )); then
		echo "focus-gen: no .gcda profiles produced" >&2
		return 1
	fi
	gcov --json-format --stdout ${f[@]+"${f[@]}"} 2>/dev/null | python3 -I -c '
import json, re, sys
out, dec, s, i, objs = {}, json.JSONDecoder(), sys.stdin.read(), 0, 0
while True:
    while i < len(s) and s[i].isspace(): i += 1
    if i >= len(s): break
    o, i = dec.raw_decode(s, i)
    if not isinstance(o, dict):
        raise SystemExit("focus-gen: gcov output is not a JSON object")
    objs += 1
    cwd = str(o.get("current_working_directory") or "").replace("\\", "/").rstrip("/")
    for f in o.get("files", []):
        norm = str(f.get("file", "")).replace("\\", "/")
        if cwd and norm.startswith(cwd + "/"):
            norm = norm[len(cwd) + 1:]
        if norm.startswith("./"):
            norm = norm[2:]
        if not norm.startswith(("src/", "postgres/", "include/")): continue
        for fn in f.get("functions", []):
            if fn.get("execution_count", 0) > 0:
                out.setdefault(norm, set()).add(re.sub(r"(\.(isra|constprop|part|cold|lto_priv)(\.[0-9]+)?)+$", "", fn["name"]))
if objs == 0:
    raise SystemExit("focus-gen: empty gcov JSON output")
json.dump({k: sorted(v) for k, v in out.items()}, sys.stdout)'
}
reset() { find "$SIFT_BUILD_DIR/$C_SUBDIR" -name '*.gcda' -delete; }

# measure COLLECTOR OUT COMMAND...: run COMMAND in a cluster life of its own and write COLLECTOR output to OUT
measure() {
	local collector=$1 out=$2 rc=0 stop_rc=0 log
	shift 2
	log=$(mktemp "$WORK/cmd.XXXXXX")
	reset
	rm -rf "$SIFT_TMP/regress"
	scripts/pgtest.sh start >/dev/null
	${TEST_TIMEOUT[@]+"${TEST_TIMEOUT[@]}"} "$@" >"$log" 2>&1 || rc=$?
	scripts/pgtest.sh stop >/dev/null || stop_rc=$?
	local timed_out=0
	if (( (rc == 124 || rc == 137) && ${#TEST_TIMEOUT[@]} > 0 )); then
		timed_out=1
	fi
	if (( rc != 0 )); then
		if (( timed_out )); then
			echo "focus-gen: $* timed out after ${TEST_TIMEOUT_SECS}s (exit $rc)" >&2
		else
			echo "focus-gen: $* failed (exit $rc)" >&2
		fi
		tail -n 60 "$log" >&2 || true
	fi
	rm -f "$log"
	if (( stop_rc != 0 )); then
		echo "focus-gen: stop failed after $* (exit $stop_rc)" >&2
	fi
	if (( rc != 0 || stop_rc != 0 )); then
		return 1
	fi
	"$collector" >"$out"
}

measure executed "$WORK/load.json" scripts/pgtest.sh psql -c 'CREATE EXTENSION pg_sift' -c 'DROP EXTENSION pg_sift'
for t in ${TESTS[@]+"${TESTS[@]}"}; do mkdir -p "$WORK/cov/$(dirname "$t")"; measure executed "$WORK/cov/$t.json" nice scripts/pgtest.sh regress "$t"; done

OLD=$REPO/scripts/focus ALL=$ALL SQL_DIR=$REPO/test/sql HOT_PCT=${HOT_PCT:-10} \
	python3 -I "$REPO/scripts/ci/focus-merge.py" "$WORK" ${TESTS[@]+"${TESTS[@]}"}
echo "focus-gen: ${#TESTS[@]} tests measured"
