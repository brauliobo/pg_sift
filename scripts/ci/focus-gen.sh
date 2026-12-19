#!/usr/bin/env bash
# scripts/focus/NAME.tsv, the table of `scripts/ci.sh affected --focus` (one file for each regression test, and _hot.tsv): for each regression test, the functions of src/ it executes, measured with gcov.
#
#   scripts/ci/focus-gen.sh [TEST...]                    PostgreSQL 18 (SIFT_TMP, SIFT_PORT as scripts/pgtest.sh); no names: every test of test/sql and the hot list is made again
#   scripts/ci/focus-gen.sh --raw-profile DIR TEST...    strict nonpublishing mode: export validated gcov JSON v2 profiles (with branch counts/probabilities, no bisect, no load/hot filtering, no scripts/focus/ writes) into DIR
#
# A coverage build in a private copy of the tracked sources and one cluster life for each test (started with no counters, stopped when the test ends: a process
# writes its counters when it exits, and the first test after a start runs the shared state a feature sets up on first use, so a row would depend on the order
# of the tests otherwise). What the library executes on load (CREATE EXTENSION) is left out, and so is every function that more than HOT_PCT (10) percent of the tests execute: a change
# there can break any of them, `affected --focus` runs the tests of the area for it. With names, only their rows are replaced, and a file is written only when its bytes
# change (a new test registers with `scripts/ci/focus-gen.sh NAME`; scripts/ci.sh --selftest fails on a test without a row); the hot list stays as it is.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
source "$REPO/scripts/build/source-snapshot.sh"
RAW_OUT=""
ALLOW_REGRESS_DIFF=0
while (( $# > 0 )); do
	case "$1" in
		--raw-profile)
			(( $# >= 2 )) || { echo "focus-gen: --raw-profile requires an output directory" >&2; exit 1; }
			RAW_OUT=$2
			shift 2
			;;
		--raw-profile=*)
			RAW_OUT=${1#--raw-profile=}
			shift
			;;
		--allow-regress-diff)
			ALLOW_REGRESS_DIFF=1
			shift
			;;
		--)
			shift
			break
			;;
		-*)
			echo "focus-gen: unknown option: $1" >&2
			exit 1
			;;
		*)
			break
			;;
	esac
done

TESTS=("$@")
ALL=0
if [[ -n $RAW_OUT ]]; then
	(( ${#TESTS[@]} > 0 )) || { echo "focus-gen: --raw-profile requires explicit test names" >&2; exit 1; }
	mkdir -p "$RAW_OUT"
	RAW_OUT=$(cd "$RAW_OUT" && pwd)
elif (( ALLOW_REGRESS_DIFF )); then
	echo "focus-gen: --allow-regress-diff requires --raw-profile" >&2
	exit 1
fi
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
excludes=(--exclude=/.build-dir --exclude=/.sql-parts.stamp --exclude="/pg_sift$DLSUFFIX")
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

# the functions run since the counters were reset, as JSON on stdout: {"src/agg/topn/topn.c": ["sift_agg_topn_explain", ...]}
executed() {
	local f=()
	mapfile -t f < <(find "$SIFT_BUILD_DIR/src" -name '*.gcda' | LC_ALL=C sort)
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
    for f in o.get("files", []):
        if not f["file"].startswith("src/"): continue
        for fn in f.get("functions", []):
            if fn.get("execution_count", 0) > 0:
                out.setdefault(f["file"], set()).add(re.sub(r"(\.(isra|constprop|part|cold|lto_priv)(\.[0-9]+)?)+$", "", fn["name"]))
if objs == 0:
    raise SystemExit("focus-gen: empty gcov JSON output")
json.dump({k: sorted(v) for k, v in out.items()}, sys.stdout)'
}
# raw_executed: full validated gcov JSON v2 records (with branch counts/probabilities, no load/hot filtering or name stripping) as JSONL on stdout
raw_executed() {
	local f=()
	mapfile -t f < <(find "$SIFT_BUILD_DIR/src" -name '*.gcda' | LC_ALL=C sort)
	if (( ${#f[@]} == 0 )); then
		echo "focus-gen: no .gcda profiles produced" >&2
		return 1
	fi
	gcov --json-format --stdout --branch-probabilities --branch-counts ${f[@]+"${f[@]}"} 2>/dev/null | python3 -I -c '
import json, sys
dec, s, i, objs = json.JSONDecoder(), sys.stdin.read(), 0, 0
while True:
    while i < len(s) and s[i].isspace(): i += 1
    if i >= len(s): break
    o, i = dec.raw_decode(s, i)
    if not isinstance(o, dict):
        raise SystemExit("focus-gen: gcov output is not a JSON object")
    objs += 1
    sys.stdout.write(json.dumps(o, separators=(",", ":")) + "\n")
if objs == 0:
    raise SystemExit("focus-gen: empty gcov JSON output")'
}
reset() { find "$SIFT_BUILD_DIR/src" -name '*.gcda' -delete; }

diff_only_failure() {
	local reg=$WORK/cluster/regress diffs reports=()
	[[ -d $reg ]] || return 1
	diffs=$(find "$reg" -name 'regression.diffs' -size +0c 2>/dev/null || true)
	[[ -n $diffs ]] || return 1
	mapfile -t reports < <(find "$reg" -name '*.report' 2>/dev/null)
	if (( ${#reports[@]} > 0 )) && grep -qE '^(not ok - leaks|leak in )|TRAP:|PANIC:|terminated by (signal|exception)|ERROR: AddressSanitizer|runtime error:' ${reports[@]+"${reports[@]}"}; then
		return 1
	fi
	return 0
}

# measure COLLECTOR OUT COMMAND...: run COMMAND in a cluster life of its own and write COLLECTOR output to OUT
measure() {
	local collector=$1 out=$2 rc=0 stop_rc=0
	shift 2
	reset
	rm -rf "$WORK/cluster/regress"
	scripts/pgtest.sh start >/dev/null
	"$@" >/dev/null 2>&1 || rc=$?
	scripts/pgtest.sh stop >/dev/null || stop_rc=$?
	if (( rc != 0 && stop_rc == 0 && ALLOW_REGRESS_DIFF )) && diff_only_failure; then
		rc=0
	fi
	if (( rc != 0 )); then
		echo "focus-gen: $* failed (exit $rc)" >&2
	fi
	if (( stop_rc != 0 )); then
		echo "focus-gen: stop failed after $* (exit $stop_rc)" >&2
	fi
	if (( rc != 0 || stop_rc != 0 )); then
		return 1
	fi
	"$collector" >"$out"
}

if [[ -n $RAW_OUT ]]; then
	mkdir -p "$WORK/raw"
	for t in ${TESTS[@]+"${TESTS[@]}"}; do
		mkdir -p "$WORK/raw/$(dirname "$t")"
		measure raw_executed "$WORK/raw/$t.jsonl" nice scripts/pgtest.sh regress "$t"
	done
	for t in ${TESTS[@]+"${TESTS[@]}"}; do
		mkdir -p "$RAW_OUT/profiles/$(dirname "$t")"
		mv "$WORK/raw/$t.jsonl" "$RAW_OUT/profiles/$t.jsonl"
	done
	gcno_count=$(find "$SIFT_BUILD_DIR/src" -name '*.gcno' | wc -l | tr -d ' ')
	pg_ver=$(pg_config --version 2>/dev/null || true)
	gcov_ver=$(gcov --version 2>/dev/null | head -n 1 || true)
	python3 -I -c '
import json, sys
out_path, tree, build_dir, pg_ver, gcov_ver, gcno_count = sys.argv[1:7]
tests = sys.argv[7:]
meta = {
    "mode": "raw-profile",
    "tree": tree,
    "build_dir": build_dir,
    "pg_version": pg_ver,
    "gcov_version": gcov_ver,
    "gcno_count": int(gcno_count),
    "tests": tests,
}
with open(out_path, "w") as fp:
    json.dump(meta, fp, indent=2, sort_keys=True)
    fp.write("\n")
' "$RAW_OUT/meta.json" "$CACHE/tree" "$SIFT_BUILD_DIR" "$pg_ver" "$gcov_ver" "$gcno_count" ${TESTS[@]+"${TESTS[@]}"}
	echo "focus-gen: ${#TESTS[@]} raw profiles exported to $RAW_OUT"
	exit 0
fi

measure executed "$WORK/load.json" scripts/pgtest.sh psql -c 'CREATE EXTENSION pg_sift' -c 'DROP EXTENSION pg_sift'
for t in ${TESTS[@]+"${TESTS[@]}"}; do mkdir -p "$WORK/cov/$(dirname "$t")"; measure executed "$WORK/cov/$t.json" nice scripts/pgtest.sh regress "$t"; done

OLD=$REPO/scripts/focus ALL=$ALL SQL_DIR=$REPO/test/sql HOT_PCT=${HOT_PCT:-10} \
	python3 -I "$REPO/scripts/ci/focus-merge.py" "$WORK" ${TESTS[@]+"${TESTS[@]}"}
echo "focus-gen: ${#TESTS[@]} tests measured"
