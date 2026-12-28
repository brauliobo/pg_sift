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
RAW_JOBS=${SIFT_FOCUS_JOBS:-1}
TEST_TIMEOUT_SECS=${SIFT_FOCUS_TEST_TIMEOUT:-300}
TEST_TIMEOUT=()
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
		--jobs)
			(( $# >= 2 )) || { echo "focus-gen: --jobs requires a positive integer" >&2; exit 1; }
			RAW_JOBS=$2
			shift 2
			;;
		--jobs=*)
			RAW_JOBS=${1#--jobs=}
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

(( $# >= 0 ))
[[ $RAW_JOBS =~ ^[1-9][0-9]*$ ]] || { echo "focus-gen: --jobs must be a positive integer: $RAW_JOBS" >&2; exit 1; }
[[ $TEST_TIMEOUT_SECS =~ ^[0-9]+$ ]] || { echo "focus-gen: SIFT_FOCUS_TEST_TIMEOUT must be a non-negative integer: $TEST_TIMEOUT_SECS" >&2; exit 1; }
if (( TEST_TIMEOUT_SECS > 0 )); then
	for tm in timeout gtimeout; do
		if command -v "$tm" >/dev/null 2>&1; then
			TEST_TIMEOUT=("$tm" -k 20 "$TEST_TIMEOUT_SECS")
			break
		fi
	done
fi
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
# raw_executed: full validated gcov JSON v2 records (with branch counts/probabilities, no load/hot filtering or name stripping) as JSONL on stdout,
# pruned to repo C source/header files (postgres/, src/, include/) and positive function/line/branch entries so compare-profiles reads identical sets without tens of MB of zero-count noise per test.
raw_executed() {
	local gcda_root=${GCDA_ROOT:-$SIFT_BUILD_DIR/$C_SUBDIR}
	local f=()
	mapfile -t f < <(find "$gcda_root" -name '*.gcda' | LC_ALL=C sort)
	if (( ${#f[@]} == 0 )); then
		echo "focus-gen: no .gcda profiles produced" >&2
		return 1
	fi
	gcov --json-format --stdout --branch-probabilities --branch-counts ${f[@]+"${f[@]}"} 2>/dev/null | python3 -I -c '
import json, sys

def is_src(raw, cwd=""):
    norm = raw.replace("\\", "/")
    if cwd:
        cwd_norm = cwd.replace("\\", "/").rstrip("/") + "/"
        if norm.startswith(cwd_norm):
            norm = norm[len(cwd_norm):]
    if norm.startswith("./"):
        norm = norm[2:]
    return (
        norm.startswith(("postgres/", "src/", "include/"))
        or "/postgres/" in norm
        or "/src/" in norm
    )

dec = json.JSONDecoder()
objs = 0
emitted = 0
last_obj = None

def emit(o):
    global objs, emitted, last_obj
    if not isinstance(o, dict):
        raise SystemExit("focus-gen: gcov output is not a JSON object")
    objs += 1
    last_obj = o
    cwd = str(o.get("current_working_directory") or "")
    kept_files = []
    for fobj in o.get("files", []):
        if not is_src(str(fobj.get("file", "")), cwd):
            continue
        funcs = [fn for fn in fobj.get("functions", []) if int(fn.get("execution_count", 0)) > 0]
        lines = [
            ln for ln in fobj.get("lines", [])
            if int(ln.get("count", 0)) > 0
            or any(int(br.get("count", 0)) > 0 for br in ln.get("branches", []))
        ]
        if funcs or lines:
            kept_files.append({"file": fobj["file"], "functions": funcs, "lines": lines})
    if kept_files:
        out = {
            "format_version": o.get("format_version", "2"),
            "data_file": o.get("data_file"),
            "current_working_directory": o.get("current_working_directory"),
            "files": kept_files,
        }
        sys.stdout.write(json.dumps(out, separators=(",", ":")) + "\n")
        emitted += 1

for raw in sys.stdin:
    s = raw.strip()
    if not s:
        continue
    try:
        emit(json.loads(s))
    except json.JSONDecodeError:
        i = 0
        while i < len(s):
            while i < len(s) and s[i].isspace():
                i += 1
            if i >= len(s):
                break
            o, i = dec.raw_decode(s, i)
            emit(o)

if objs == 0:
    raise SystemExit("focus-gen: empty gcov JSON output")
if emitted == 0:
    out = {
        "format_version": last_obj.get("format_version", "2"),
        "data_file": last_obj.get("data_file"),
        "current_working_directory": last_obj.get("current_working_directory"),
        "files": [],
    }
    sys.stdout.write(json.dumps(out, separators=(",", ":")) + "\n")'
}
reset() { find "${GCDA_ROOT:-$SIFT_BUILD_DIR/$C_SUBDIR}" -name '*.gcda' -delete; }

diff_only_failure() {
	local reg=$SIFT_TMP/regress diffs reports=()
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
	if (( rc != 0 && !timed_out && stop_rc == 0 && ALLOW_REGRESS_DIFF )) && diff_only_failure; then
		rc=0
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

link_gcno_tree() {
	python3 -I -c '
import os, sys
src_root, dst_root = sys.argv[1], sys.argv[2]
for dirpath, _, filenames in os.walk(src_root):
    gcnos = [f for f in filenames if f.endswith(".gcno")]
    if not gcnos:
        continue
    rel = os.path.relpath(dirpath, src_root)
    out_dir = os.path.join(dst_root, rel)
    os.makedirs(out_dir, exist_ok=True)
    for f in gcnos:
        os.symlink(os.path.join(dirpath, f), os.path.join(out_dir, f))
' "$1" "$2"
}

if [[ -n $RAW_OUT ]]; then
	mkdir -p "$WORK/raw"
	base_port=${SIFT_PORT:-56100}
	port_max=${SIFT_PORT_MAX:-56999}
	max_slots=$(( port_max - base_port + 1 ))
	workers=$RAW_JOBS
	(( workers <= ${#TESTS[@]} )) || workers=${#TESTS[@]}
	(( workers <= max_slots )) || workers=$max_slots
	if (( workers <= 1 )); then
		for t in ${TESTS[@]+"${TESTS[@]}"}; do
			mkdir -p "$WORK/raw/$(dirname "$t")"
			measure raw_executed "$WORK/raw/$t.jsonl" nice scripts/pgtest.sh regress "$t"
		done
	else
		mkdir -p "$WORK/q"
		strip_depth=$(python3 -I -c 'import os, sys; p = os.path.normpath(sys.argv[1]).strip("/"); print(len(p.split("/")) if p else 0)' "$SIFT_BUILD_DIR")
		pids=()
		for (( slot = 0; slot < workers; slot++ )); do
			(
				slot_dir=$WORK/s$slot
				mkdir -p "$slot_dir/c" "$slot_dir/g/$C_SUBDIR"
				link_gcno_tree "$SIFT_BUILD_DIR/$C_SUBDIR" "$slot_dir/g/$C_SUBDIR"
				export SIFT_TMP=$slot_dir/c SIFT_PORT=$((base_port + slot)) SIFT_PORT_MAX=$((base_port + slot))
				export GCOV_PREFIX=$slot_dir/g GCOV_PREFIX_STRIP=$strip_depth
				GCDA_ROOT=$slot_dir/g/$C_SUBDIR
				trap 'scripts/pgtest.sh stop >/dev/null 2>&1 || true' EXIT
				idx=0
				while (( idx < ${#TESTS[@]} )); do
					[[ ! -e $WORK/failed ]] || exit 1
					if mkdir "$WORK/q/$idx" 2>/dev/null; then
						t=${TESTS[$idx]}
						mkdir -p "$WORK/raw/$(dirname "$t")"
						if ! measure raw_executed "$WORK/raw/$t.jsonl" nice scripts/pgtest.sh regress "$t"; then
							: >"$WORK/failed"
							exit 1
						fi
					fi
					idx=$((idx + 1))
				done
			) &
			pids+=("$!")
		done
		wfail=0
		for pid in ${pids[@]+"${pids[@]}"}; do
			wait "$pid" || wfail=1
		done
		(( wfail == 0 )) || exit 1
	fi
	for t in ${TESTS[@]+"${TESTS[@]}"}; do
		mkdir -p "$RAW_OUT/profiles/$(dirname "$t")"
		mv "$WORK/raw/$t.jsonl" "$RAW_OUT/profiles/$t.jsonl"
	done
	gcno_count=$(find "$SIFT_BUILD_DIR/$C_SUBDIR" -name '*.gcno' | wc -l | tr -d ' ')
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
