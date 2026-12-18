#!/usr/bin/env bash
# The plan-choice gate of the aggregate pushdown (docs/AGG.md, "Plan-choice gate"): the shapes of test/plan/shapes.sql run on the tables of
# test/plan/gen.sql, each three ways (native: sift.enable_agg off; chosen: the planner's own choice; scan: a Sift aggregate or ordered scan forced) by
# test/plan/run.sql, which compares the results, the plan chosen against the expectation of the shape and the cost ratio against its band.
#
#   scripts/run/plangate.sh [--format f2|f1|release] [--rows N] [--seed N] [--runs N] [--jobs N] [--shapes REGEX] [--slice AREAS] [--lane LANES] [--table] [--warn-time] [--update] [--keep]
#   scripts/run/plangate.sh --calibrate [--rows N] [--lane stock|tuned] [--shapes REGEX]   the ranking of the estimates against the instructions (below)
#   scripts/run/plangate.sh --planning [--rows N] [--shapes REGEX] [--update]   the instructions to plan each shape, scan on and off, against test/plan/planning.tsv (below)
#
#   --format F    the format of the indexes of the tables: f2 (default: Format 2.0 on the testing library; the bands of test/plan/bands.tsv), f1 (Format 1 on the testing library; test/plan/bands-f1.tsv)
#                 or release (the release library, Format 2.0, no test setting; the bands of f2; refused on a testing library, so that the run is the one of the binary users install)
#   --rows N      events (default 30000, the size the expectations are recorded at), --seed N the generator seed (default 1). The cost ratio of the scan over the normal plan falls with the
#                 rows (the scan costs its start and its units, the plan its rows: the median over the shapes is 0.134, 0.082 and 0.067 at 30000, 100000 and 250000 rows, the time ratio
#                 0.109, 0.061 and 0.051), so the bands hold at 30000 only (40 of 106 shapes leave them at 50000). Another size has bands of its own, the rows `LANE@N` of test/plan/bands.tsv
#                 (`--update --rows N` records them, as `stock@250000`, `table@250000` ...); a size with none is checked for the results and the loses only
#   --runs N      median of N warm runs of the native and the scan path (default 3; 0: no timings; a shape tagged `-- runs: K` takes at least K)
#   --jobs N      the shapes in N sessions at once (default: up to 4 with --runs 0, else 1, so that a time is measured alone)
#   --lane LANES  stock (default), stock-4t, tuned or gpu (below); comma separated lanes (not gpu) run one after the other on the tables built once (stock,stock-4t,tuned;
#                 --table: stock,tuned), each failing as it fails alone
#   --shapes RE   only the shapes whose name matches the regular expression (anywhere in the name: `^top_rows` and `unindexed_column$` too). A filtered --update rewrites the rows of the
#                 shapes that ran and keeps the others, and writes nothing when none ran
#   --slice AREAS the shapes of the areas (comma separated: star, clickbench, coexist, jsonb, table, bm25, gpu, bench, smoke; all: every shape) that the `-- area:` tag of test/plan/shapes.sql lists, so that a change
#                 runs the shapes it can move (seconds): smoke is one shape of each area, coexist the shapes whose plan is, or may be, PostgreSQL's own, bench a shape of
#                 each bench case on the events (bench/cases.tsv). With --shapes, the shapes that match both
#   --lane tuned   the planner settings of a tuned profile (seq_page_cost 100, random_page_cost 4, workers 8, hash_mem_multiplier 2, work_mem 4GB): the results must agree and a
#                 lose still fails, but the plan and the cost band are those of the lane in test/plan/bands.tsv, so a different plan or a ratio outside its band fails on PostgreSQL 18, as in the stock lane
#   --lane stock-4t   the stock planner costs of the stock lane with up to 4 parallel workers per gather (the stock parallel costs and thresholds untouched, no suppression of Gather):
#                 the lane `stock4t` of test/plan/bands.tsv holds the plan and the band of each shape, so a parallel plan that the scan loses to, or a scan that PostgreSQL's parallel plan beats,
#                 fails as in the other lanes. Not with --table, --calibrate and --planning (those need serial plans)
#   --lane gpu    the shapes of the area gpu (--slice gpu does the same on any lane) on a Vulkan device: sift.gpu = auto with sift.gpu_min_rows 10000, then the arbitration of the
#                 device against the CPU on EXPLAIN ANALYZE: the slice of 500 rows stays on the CPU (`GPU: not used`), the dense aggregate runs on the device (sift.gpu = on) and returns the rows
#                 of sift.gpu = off. Without a hardware device (a build without VULKAN=1, no loader or driver, a software renderer) it is skipped, exit 0, and says why
#   --table       the tables as sift_table (test/plan/table.sql): the results must agree as ever; the plan and the cost band are those of the lane in
#                 test/plan/bands.tsv (table, tabletuned with --lane tuned), so a different plan or a ratio outside its band fails on PostgreSQL 18, as in the stock lane
#   --warn-time   a shape that the scan makes slower than native by more than 1 ms and 20% (verdict lose) is a warning, not a failure: hosted runners are noisy
#   --update      rewrites the rows of this lane in test/plan/bands.tsv from this run (the plan the lane chooses and the band around its ratio): read the diff. A shape tagged
#                 `-- gap: S113-NN` that still has its gap in the lane is written `gap:S113-NN`; a row of plan scan is never rewritten normal unless the shape is of the area coexist
#                 or names its gap (the update fails and says which)
#   --keep        keeps the database sift_plangate
# --calibrate  instead of the shapes: the shapes of test/plan/calibrate.tsv (every shape of shapes.sql, in a class: point, range, order and limit, count, group, join, aggregate, other; known: a wrong choice that is open work, reported and not failing)
#               are planned each way the planner can go (the scan, a sequential scan, a b-tree index, a bitmap scan, PostgreSQL without sift, the planner's own choice: EXPLAIN
#               only), and each distinct plan runs under `perf stat` (user instructions of the backend, planning taken off, serial plans). Prints the table; fails when the
#               plan the planner chooses is slower than the best by more than 20% and 1,000,000 instructions. Seconds, needs perf (skipped, exit 0, without it). docs/AGG.md
# --planning  the user instructions of EXPLAIN of each shape of calibrate.tsv with the scan on and with it off (the library loaded), warm, under `perf stat`; a shape the scan does not take fails at 5% and 20,000 over off, one it takes at 40% (test/plan/planning.tsv lifts a shape's ratio, or bounds the instructions the scan adds), and a shape fails at 30% and 20,000
#               instructions over its ceiling in test/plan/planning.tsv, the sum of the shapes at 10%; --update writes the ceilings from this run. Skipped, exit 0, without perf
# Fails (exit 1) on a result that differs between the paths, a plan other than the expected one, a node, a hidden heap scan or an EXPLAIN (VERBOSE) error of a Sift path, a known
# gap that is closed, a cost ratio outside its band and (without --warn-time) a lose; a known gap (band plan gap:S113-NN) is listed as KNOWN and does not fail. Needs the scripts/pgtest.sh cluster installed and started (SIFT_TMP, SIFT_PORT).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
export SIFT_TMP=${SIFT_TMP:-/tmp/sift-arch}
ROWS=30000 SEED=1 RUNS=3 JOBS= ONLY= WARN= UPDATE= KEEP= LANE=stock TABLE= CAL= PLAN= SELFTEST= AREAS_RUN= FORMAT=
AREAS='star clickbench coexist jsonb table bm25 gpu bench smoke'
DB=${PLANGATE_DB:-sift_plangate}

while (( $# )); do
	case $1 in
		--warn-time) WARN=1 ;; --calibrate) CAL=1 ;; --planning) CAL=1 PLAN=1 ;; --update) UPDATE=1 ;; --keep) KEEP=1 ;; --table) TABLE=1 ;;
		--rows) ROWS=$2; shift ;; --seed) SEED=$2; shift ;; --runs) RUNS=$2; shift ;; --jobs) JOBS=$2; shift ;; --shapes) ONLY=$2; shift ;; --slice) SLICE=$2; shift ;; --lane) LANE=$2; shift ;;
		--selftest) SELFTEST=1 ;; --format) FORMAT=$2; shift ;;
		*) sed -n 2,42p "$0"; exit 1 ;;
	esac
	shift
done

# atomically publish SRC onto DST with one rename in DST's directory, skipping the rename when bytes are unchanged
atomic_publish() {
	local src=$1 dst=$2 dir stage
	if [[ -f $dst ]] && cmp -s "$src" "$dst"; then
		rm -f "$src"
		return 0
	fi
	dir=$(dirname "$dst")
	if [[ $(dirname "$src") == "$dir" ]]; then
		mv -f "$src" "$dst"
		return $?
	fi
	stage=$(mktemp "$dir/.$(basename "$dst").XXXXXX")
	if cp "$src" "$stage" && mv -f "$stage" "$dst"; then
		rm -f "$src"
		return 0
	fi
	rm -f "$stage" "$src"
	return 1
}

# the rows of this run (NEW: lane, shape, plan, lo, hi) replace the rows of the same lane and shape in the bands file OLD, whatever else the file holds; nothing is written when the
# run has no rows (a filter that matched no shape): an awk that reads an empty first file takes the second for it and drops every row
merge_bands() {
	local new=$1 old=$2 out
	[[ -s $new ]] || { echo "plangate: no row to update: the shapes filter matched none" >&2; return 1; }
	awk -F'\t' 'NF != 5 || $1 == "" || $2 == "" || $3 == "" { exit 2 }
		($1 FS $2) in seen { exit 3 } { seen[$1 FS $2] = 1 }' "$new" || {
		echo "plangate: invalid or duplicate band rows in update" >&2
		return 1
	}
	out=$(mktemp "$(dirname "$old")/.$(basename "$old").XXXXXX")
	if { awk -F'\t' -v newfile="$new" 'FILENAME == newfile { k[$1 FS $2] = 1; next } !(($1 FS $2) in k)' "$new" "$old"; cat "$new"; } | LC_ALL=C sort -t $'\t' -k1,1 -k2,2 >"$out"; then
		atomic_publish "$out" "$old"
		return $?
	fi
	rm -f "$out"
	return 1
}

# merge measured planning rows (NEW: name, on, off, taken) into OLD, preserving unselected shapes and existing ratio/extra overrides, writing the staged file to OUT
merge_planning() {
	local new=$1 old=$2 out=$3
	[[ -s $new ]] || { echo "plangate --planning: no shape ran" >&2; return 1; }
	awk -F'\t' 'NF != 4 || $1 == "" || $2 !~ /^[0-9]+$/ || $3 !~ /^[0-9]+$/ { exit 2 }
		($1 in seen) { exit 3 } { seen[$1] = 1 }' "$new" || {
		echo "plangate --planning: invalid or duplicate planning rows" >&2
		return 1
	}
	{
		awk '/^#/' "$old" | sed '1s/^# name<TAB>ceiling[^:]*:/# name<TAB>ceiling<TAB>[ratio]<TAB>[extra]:/'
		awk -F'\t' 'NR == FNR { upd[$1] = $2; next }
			/^#/ { next }
			{ if ($1 in upd) { ov = ($3 != "" || $4 != "") ? ("\t" $3 ($4 != "" ? "\t" $4 : "")) : ""; print $1 "\t" upd[$1] ov; delete upd[$1] } else print }
			END { for (k in upd) print k "\t" upd[k] }' "$new" "$old" | LC_ALL=C sort -t $'\t' -k1,1
	} >"$out"
}

# stage updated estimate-misses.tsv (OUT_LED) and calibrate.tsv (OUT_CAL) for the shapes in RAN_SHAPES, preserving unselected shapes and existing notes
merge_calibrate_files() {
	local miss=$1 ran=$2 lane=$3 rows=$4 old_led=$5 old_cal=$6 out_led=$7 out_cal=$8
	[[ -s $ran ]] || { echo "plangate --calibrate: no shape ran" >&2; return 1; }
	awk -F'\t' 'NF != 1 || $1 == "" { exit 2 } ($1 in seen) { exit 3 } { seen[$1] = 1 }' "$ran" || {
		echo "plangate --calibrate: invalid or duplicate shape list" >&2
		return 1
	}
	if [[ -s $miss ]]; then
		awk -F'\t' 'NF != 11 || $1 == "" { exit 2 } ($1 in seen) { exit 3 } { seen[$1] = 1 }' "$miss" || {
			echo "plangate --calibrate: invalid or duplicate miss rows" >&2
			return 1
		}
	fi
	{
		awk '/^#/' "$old_led"
		{
			awk -F'\t' -v lane="$lane" -v rows="$rows" 'NR == FNR { ran[$1] = 1; next }
				/^#/ { next }
				!($2 == lane && $3 == rows && ($1 in ran))' "$ran" "$old_led"
			awk -F'\t' -v OFS='\t' 'NR == FNR { if ($0 !~ /^#/) note[$1 FS $2 FS $3] = $12; next }
				{ print $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, note[$1 FS $2 FS $3] }' "$old_led" "$miss"
		} | LC_ALL=C sort -t $'\t' -s -k1,1 -k2,2 -k3,3n
	} >"$out_led"
	awk -F'\t' -v OFS='\t' 'NR == FNR { if ($0 !~ /^#/ && $11 == "known" && $10 + 0 > worst[$1] + 0) worst[$1] = $10; next }
		/^#/ || !($2 == "known") { print; next } { print $1, $2, ($1 in worst) ? worst[$1] : $3 }' "$out_led" "$old_cal" >"$out_cal"
}

. "$REPO/test/col/format.sh"
# the setting of a session that makes the indexes of the --format (empty for release: the release library has none), and the bands file of the format
format_setting() { format_pgoptions "$1"; }
format_bands() { format_pin_file "$1" bands.tsv bands-f1.tsv; }

# the areas of a --slice as the list the runner takes: empty for every shape (all), else the areas themselves; fails on a name that is none
slice_areas() {
	local a out=()
	for a in ${1//,/ }; do
		[[ $a != all ]] || { echo; return 0; }
		[[ " $AREAS " == *" $a "* ]] || { echo "plangate: unknown area '$a' (${AREAS// /, }, all)" >&2; return 1; }
		out+=("$a")
	done
	(( ${#out[@]} )) || { echo "plangate: --slice names no area" >&2; return 1; }
	(IFS=,; echo "${out[*]-}")
}

# the GPU: line of EXPLAIN ANALYZE (stdin) that names a hardware device: empty when the scan stayed on the CPU (no line, or `GPU: not used`) or ran on a software renderer
gpu_device() { sed -n 's/^ *GPU: //p' | grep -v '^not used' | grep -viE 'llvmpipe|lavapipe|swiftshader|software' | head -1 || true; }

if [[ -n $SELFTEST ]]; then
	d=$(mktemp -d)
	trap 'rm -rf "$d"' EXIT
	printf 'stock@250000\ta\teither\t1\t2\nstock@250000\tb\tscan\t3\t4\ntable\ta\tnormal\t5\t6\n' >"$d/old"
	printf 'stock@250000\tb\tscan\t7\t8\n' >"$d/new"
	merge_bands "$d/new" "$d/old"
	[[ $(cat "$d/old") == $'stock@250000\ta\teither\t1\t2\nstock@250000\tb\tscan\t7\t8\ntable\ta\tnormal\t5\t6' ]] || { echo "plangate selftest: a filtered update changed more than its rows" >&2; exit 1; }
	: >"$d/new"
	cp "$d/old" "$d/keep"
	merge_bands "$d/new" "$d/old" 2>/dev/null && { echo "plangate selftest: an update with no row went through" >&2; exit 1; }
	cmp -s "$d/old" "$d/keep" || { echo "plangate selftest: an update with no row changed the file" >&2; exit 1; }
	[[ $(slice_areas star,smoke) == star,smoke && -z $(slice_areas jsonb,all) && -z $(slice_areas all) ]] || { echo "plangate selftest: --slice did not give its areas" >&2; exit 1; }
	slice_areas star,bogus 2>/dev/null && { echo "plangate selftest: --slice accepted an unknown area" >&2; exit 1; }
	slice_areas '' 2>/dev/null && { echo "plangate selftest: --slice accepted no area" >&2; exit 1; }
	[[ $(printf 'GroupAggregate\n  GPU: NVIDIA GeForce RTX 3060 (shared worker), hash kernel; the CPU would take 1.41 ms\n' | gpu_device) == 'NVIDIA GeForce RTX 3060 (shared worker), hash kernel; the CPU would take 1.41 ms' ]] ||
		{ echo "plangate selftest: a hardware device is not found in EXPLAIN" >&2; exit 1; }
	[[ -z $(printf '  GPU: not used (the build has no Vulkan)\n' | gpu_device) && -z $(printf '  GPU: llvmpipe (LLVM 17.0.6, 256 bits) (backend own device)\n' | gpu_device) &&
		-z $(printf 'Custom Scan\n' | gpu_device) ]] || { echo "plangate selftest: a CPU scan or a software device counted as a GPU" >&2; exit 1; }
	[[ $(format_setting f2) == *=off && $(format_setting f1) == *=on && -z $(format_setting release) && $(format_bands f2) == bands.tsv && $(format_bands release) == bands.tsv &&
		$(format_bands f1) == bands-f1.tsv ]] || { echo "plangate selftest: --format did not give its setting and bands" >&2; exit 1; }
	format_setting bogus 2>/dev/null && { echo "plangate selftest: --format accepted an unknown format" >&2; exit 1; }

	# merge_bands: reject duplicates and malformed geometry, preserve file bytes and mtime when unchanged
	printf 'stock\ta\tscan\t1\t2\nstock\ta\tscan\t3\t4\n' >"$d/dup"
	merge_bands "$d/dup" "$d/old" 2>/dev/null && { echo "plangate selftest: duplicate band key went through" >&2; exit 1; }
	cmp -s "$d/old" "$d/keep" || { echo "plangate selftest: duplicate band key changed the file" >&2; exit 1; }
	printf 'stock\ta\tscan\t1\n' >"$d/badcols"
	merge_bands "$d/badcols" "$d/old" 2>/dev/null && { echo "plangate selftest: malformed band row went through" >&2; exit 1; }
	cmp -s "$d/old" "$d/keep" || { echo "plangate selftest: malformed band row changed the file" >&2; exit 1; }

	# merge_planning: preserve unselected shapes and overrides, reject empty/duplicate
	printf '# name<TAB>ceiling<TAB>[ratio]<TAB>[extra]: desc\na\t100\t1.5\nb\t200\n' >"$d/plan.tsv"
	printf 'a\t120\t80\tt\n' >"$d/plan.new"
	merge_planning "$d/plan.new" "$d/plan.tsv" "$d/plan.out"
	[[ $(cat "$d/plan.out") == $'# name<TAB>ceiling<TAB>[ratio]<TAB>[extra]: desc\na\t120\t1.5\nb\t200' ]] || { echo "plangate selftest: merge_planning dropped unselected row or override" >&2; exit 1; }
	: >"$d/plan.empty"
	merge_planning "$d/plan.empty" "$d/plan.tsv" "$d/plan.out2" 2>/dev/null && { echo "plangate selftest: merge_planning accepted empty input" >&2; exit 1; }

	# merge_calibrate_files: preserve unselected shapes and notes, compute calibrate.tsv from staged ledger
	printf '# shape\tlane\trows\tchosen\tcost\tbest\tcost\tM instr chosen\tM instr best\tratio\tstate\tnote\na\tstock\t30000\tseq\t1\tscan\t2\t10\t5\t2.00\tknown\tkeep-note\nb\tstock\t30000\tseq\t1\tscan\t2\t10\t5\t2.00\tknown\tunselected\n' >"$d/led.tsv"
	printf '# name\tclass\tratio\na\tknown\t2.00\nb\tknown\t2.00\n' >"$d/cal.tsv"
	printf 'a\n' >"$d/ran.tsv"
	printf 'a\tstock\t30000\tseq\t1\tscan\t2\t15\t5\t3.00\tknown\n' >"$d/miss.tsv"
	merge_calibrate_files "$d/miss.tsv" "$d/ran.tsv" stock 30000 "$d/led.tsv" "$d/cal.tsv" "$d/led.out" "$d/cal.out"
	grep -q $'^a\tstock\t30000\t.*\t3.00\tknown\tkeep-note$' "$d/led.out" || { echo "plangate selftest: merge_calibrate_files lost note or updated ratio" >&2; exit 1; }
	grep -q $'^b\tstock\t30000\t.*\tunselected$' "$d/led.out" || { echo "plangate selftest: merge_calibrate_files dropped unselected shape" >&2; exit 1; }
	grep -q $'^a\tknown\t3.00$' "$d/cal.out" || { echo "plangate selftest: merge_calibrate_files did not update calibrate.tsv ratio" >&2; exit 1; }

	# end-to-end staged publication and failure rollback via stubbed pgtest.sh
	w="$d/work"
	mkdir -p "$w/scripts/run" "$w/test/plan" "$w/test/col" "$d/stmp"
	cp "$0" "$w/scripts/run/plangate.sh"
	cp "$REPO/test/col/format.sh" "$w/test/col/format.sh"
	printf -- '-- name: s1\n-- area: smoke gpu\nSELECT 1;\n\n-- name: gpu_small_slice\nSELECT 1;\n\n-- name: gpu_dense_multi_agg\nSELECT 2;\n' >"$w/test/plan/shapes.sql"
	cat >"$w/scripts/pgtest.sh" <<-'PY'
	#!/usr/bin/env python3
	import os, sys
	mode = os.environ.get("PG_STUB_MODE", "ok")
	log_path = os.environ.get("PG_STUB_LOG", "")
	args = sys.argv[1:]
	sql = " ".join(args[i + 1] for i, a in enumerate(args) if a == "-c")
	if not sql and not sys.stdin.isatty():
	    sql = sys.stdin.read()
	if log_path:
	    with open(log_path, "a", encoding="utf-8") as fh:
	        fh.write(f"PGOPTIONS={os.environ.get('PGOPTIONS', '')}\tSQL={sql.strip().splitlines()[0] if sql.strip() else ''}\n")
	if "sift.test_create_format1" in sql:
	    print("f" if mode == "release_lib" else "t")
	elif "SHOW server_version_num" in sql:
	    if mode == "bad_major":
	        sys.exit(2)
	    print("180000")
	elif "gpu_probe" in sql and "EXPLAIN" in sql:
	    print("  GPU: Test Hardware GPU")
	elif "SET sift.gpu = 'auto'" in sql:
	    if mode == "gpu_fail":
	        print("GroupAggregate\n  GPU: Test Hardware GPU")
	    else:
	        print("GroupAggregate\n  GPU: not used")
	elif "SET sift.gpu = 'on'" in sql and "EXPLAIN" in sql:
	    print("  GPU: Test Hardware GPU")
	elif "CREATE TEMP TABLE g_on" in sql:
	    print("0")
	elif "string_agg(r.name" in sql:
	    if mode == "lane2_lost" and "lane = 'tuned'" in sql:
	        print("s1")
	    else:
	        print("")
	elif "p !~ '^(plan|ratio|gap closed):'" in sql:
	    if mode == "result_err":
	        print("1")
	    elif mode == "lane2_lose_hard" and "CASE WHEN 0 = 1" in sql:
	        print("1")
	    else:
	        print("0")
	elif "SELECT count(*) FROM plangate.results" in sql:
	    print("0" if mode == "no_shapes" else "1")
	elif "SELECT 'stock', name" in sql:
	    print("stock\ts1\tscan\t0.25\t1.0")
	elif "SELECT 'tuned', name" in sql:
	    print("tuned\ts1\tscan\t0.25\t1.0")
	sys.exit(0)
	PY
	chmod +x "$w/scripts/pgtest.sh"
	orig_bands=$'stock\ts1\tscan\t0.1\t0.4\nstock@250000\ts1\teither\t-\t-\ntable\ts1\tscan\t0.2\t0.8\ntuned\ts1\tscan\t0.1\t0.4\n'
	run_stub() {
		local mode=$1 expect_rc=$2 expect_change=$3 want=$4; shift 4
		printf '%s' "$orig_bands" >"$w/test/plan/bands.tsv"
		local rc=0 out
		out=$(SIFT_TMP="$d/stmp" PG_STUB_MODE="$mode" bash "$w/scripts/run/plangate.sh" "$@" 2>&1) || rc=$?
		if [[ $expect_rc == 0 ]]; then
			(( rc == 0 )) || { echo "plangate selftest: $mode exited $rc (expected 0): $out" >&2; exit 1; }
		else
			(( rc != 0 )) || { echo "plangate selftest: $mode exited 0 (expected nonzero): $out" >&2; exit 1; }
		fi
		[[ -z $want || $out == *"$want"* ]] || { echo "plangate selftest: $mode missing '$want' in output: $out" >&2; exit 1; }
		local now
		now=$(cat "$w/test/plan/bands.tsv")
		if [[ $expect_change == no ]]; then
			[[ $now == "${orig_bands%$'\n'}" ]] || { echo "plangate selftest: $mode mutated bands.tsv" >&2; exit 1; }
		else
			[[ $now == $'stock\ts1\tscan\t0.25\t1.0\nstock@250000\ts1\teither\t-\t-\ntable\ts1\tscan\t0.2\t0.8\ntuned\ts1\tscan\t0.25\t1.0' ]] ||
				{ echo "plangate selftest: $mode produced unexpected bands.tsv: $now" >&2; exit 1; }
		fi
	}
	run_stub result_err 1 no "leaving test/plan/bands.tsv unchanged" --lane stock,tuned --runs 0 --jobs 1 --update --keep
	run_stub lane2_lost 1 no "scan of s1 is lost in tuned" --lane stock,tuned --runs 0 --jobs 1 --update --keep
	run_stub lane2_lose_hard 1 no "leaving test/plan/bands.tsv unchanged" --lane stock,tuned --runs 0 --jobs 1 --update --keep
	run_stub lane2_lose_hard 0 yes "updated test/plan/bands.tsv" --lane stock,tuned --runs 0 --jobs 1 --warn-time --update --keep
	run_stub reviewable_drift 0 yes "updated test/plan/bands.tsv" --lane stock,tuned --runs 0 --jobs 1 --update --keep
	run_stub no_shapes 1 no "no shape ran" --lane stock,tuned --runs 0 --jobs 1 --update --keep
	run_stub gpu_fail 1 no "FAIL gpu_small_slice" --lane gpu --runs 0 --jobs 1 --update --keep
	run_stub bad_major 1 no "could not read server_version_num" --lane stock,tuned --runs 0 --jobs 1 --update --keep
	run_stub ok 1 no "duplicate lane stock" --lane stock,stock --runs 0 --jobs 1 --update --keep

	# format precedence (flag -> SIFT_TEST_FORMAT -> SIFT_FORMAT -> f2), session PGOPTIONS across RESET ALL, bands file, strict flavor refusal
	: >"$d/fmt.log"
	printf '%s' "$orig_bands" >"$w/test/plan/bands.tsv"
	printf '%s' "$orig_bands" >"$w/test/plan/bands-f1.tsv"
	SIFT_TMP="$d/stmp" SIFT_FORMAT=1 SIFT_TEST_FORMAT= PG_STUB_MODE=ok PG_STUB_LOG="$d/fmt.log" \
		bash "$w/scripts/run/plangate.sh" --lane stock,tuned --runs 0 --jobs 1 --keep >/dev/null 2>&1
	grep -q -- '-c sift\.test_create_format1=on.*bands-f1\.tsv' "$d/fmt.log" || { echo "plangate selftest: SIFT_FORMAT=1 did not load bands-f1.tsv with format1=on" >&2; exit 1; }
	grep -q -- '-c sift\.test_create_format1=on.*ALTER DATABASE .* RESET ALL' "$d/fmt.log" || { echo "plangate selftest: session PGOPTIONS missing during lane_apply" >&2; exit 1; }
	! grep -q -- '-c sift\.test_create_format1=off' "$d/fmt.log" || { echo "plangate selftest: SIFT_FORMAT=1 leaked format1=off" >&2; exit 1; }
	: >"$d/fmt.log"
	SIFT_TMP="$d/stmp" SIFT_FORMAT=1 SIFT_TEST_FORMAT=f1 PG_STUB_MODE=ok PG_STUB_LOG="$d/fmt.log" \
		bash "$w/scripts/run/plangate.sh" --format f2 --lane stock --runs 0 --jobs 1 --keep >/dev/null 2>&1
	grep -q -- '-c sift\.test_create_format1=off.*bands\.tsv' "$d/fmt.log" || { echo "plangate selftest: explicit --format f2 did not override SIFT_TEST_FORMAT/SIFT_FORMAT" >&2; exit 1; }
	SIFT_TMP="$d/stmp" SIFT_FORMAT= SIFT_TEST_FORMAT= PG_STUB_MODE=release_lib \
		bash "$w/scripts/run/plangate.sh" --format f2 --lane stock --runs 0 --jobs 1 --keep >/dev/null 2>&1 && \
		{ echo "plangate selftest: --format f2 was accepted on release library" >&2; exit 1; }
	SIFT_TMP="$d/stmp" SIFT_FORMAT= SIFT_TEST_FORMAT= PG_STUB_MODE=ok \
		bash "$w/scripts/run/plangate.sh" --format release --lane stock --runs 0 --jobs 1 --keep >/dev/null 2>&1 && \
		{ echo "plangate selftest: --format release was accepted on testing library" >&2; exit 1; }

	echo "plangate selftest: ok"
	exit 0
fi

sql() { PGOPTIONS="-c client_min_messages=warning${FMT_OPT:+ $FMT_OPT}" SIFT_DB=${DBNOW:-$DB} "$REPO/scripts/pgtest.sh" psql -v ON_ERROR_STOP=1 "$@"; }
log() { printf '[plangate %s] %s\n' "$(date +%T)" "$*" >&2; }
STAGED_BANDS=
cleanup() {
	[[ -z $STAGED_BANDS ]] || rm -f "$STAGED_BANDS"
	[[ -n $KEEP ]] || DBNOW=postgres sql -qAt -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" >/dev/null 2>&1 || true
}
trap cleanup EXIT

# one psql session whose backend perf counts (globals pid, pf, PSQ); instr NAME VARIANT PLAN_ONLY prints the user instructions of three runs of a shape under the settings of
# a way (plangate.cal_set); returns 1, and says so, without perf
perf_session() {
	perf stat -e instructions:u -x, true 2>&1 | grep 'instructions' >/dev/null || { log "$1: perf stat of user instructions is not available, skipped"; return 1; }
	pf=$(mktemp)
	coproc PSQ { sql -qAtX; }
	echo "SELECT pg_backend_pid();" >&"${PSQ[1]}"
	read -r -u "${PSQ[0]}" pid
}
# a marker from the psql session within 300 s, else the run stops: a lost marker is a hang of the whole gate
wait_for() { while IFS= read -r -t 300 -u "${PSQ[0]}" x; do [[ $x == "$1" ]] && return 0; done; log "no '$1' from the psql session in 300 s"; return 1; }
instr() {
	printf "SELECT plangate.cal_set('%s');\nSELECT 'ready';\n" "$2" >&"${PSQ[1]}"; wait_for ready || return 1
	perf stat -x, -e instructions:u -p "$pid" -o "$pf" & p=$!
	# a plan takes milliseconds: started before perf has opened its counter, it is not counted ("<not counted>"), and a SIGINT sent before perf has its handler is ignored and perf runs on
	local i n
	for i in $(seq 500); do [[ $(readlink "/proc/$p/fd/"* 2>/dev/null) == *perf_event* ]] && break; sleep 0.02; done
	printf "SELECT plangate.cal_run('%s', 3, %s);\nSELECT 'done';\n" "$1" "$3" >&"${PSQ[1]}"; wait_for done || { kill -KILL "$p" 2>/dev/null; return 1; }
	kill -INT "$p"; wait "$p" 2>/dev/null || true
	n=$(awk -F, '/instructions/ { print $1 }' "$pf")
	[[ $n =~ ^[0-9]+$ ]] || { log "perf stat counted no instructions of $1 ($2): ${n:-nothing}"; return 1; }
	echo "$n"
}
perf_close() { echo "\\q" >&"${PSQ[1]}"; wait "$PSQ_PID" 2>/dev/null || true; rm -f "$pf"; }
cal_load() {
	sql -q <<-SQL >/dev/null
		\\set text \`cat '$REPO/test/plan/shapes.sql'\`
		\\set tsv \`grep -E '${ONLY:-.}' '$REPO/test/plan/calibrate.tsv'\`
		SELECT plangate.cal_load(:'text', :'tsv');
	SQL
}

# --planning: the planning of each shape, scan on against the scan off (the library loaded), in thousands of user instructions of one EXPLAIN, against the ceilings of
# test/plan/planning.tsv (--update rewrites them): a shape fails at 30% and 20,000 instructions over its ceiling, the sum at 10%
planning() {
	local name on off taken f=$REPO/test/plan/planning.tsv out staged="" check_f rc=0 pg_ver
	perf_session "plangate --planning" || return 0
	cal_load || { perf_close; return 1; }
	out=$(mktemp)
	while read -r name; do
		printf "SELECT plangate.cal_set('chosen');\nSELECT plangate.cal_run('%s', 1, true);\nSELECT 'ready';\n" "$name" >&"${PSQ[1]}"
		wait_for ready || { perf_close; rm -f "$out"; return 1; }
		on=$(instr "$name" chosen true) || { perf_close; rm -f "$out"; return 1; }
		off=$(instr "$name" native true) || { perf_close; rm -f "$out"; return 1; }
		taken=$(sql -qAt -c "SELECT plangate.cal_taken('$name')") || { perf_close; rm -f "$out"; return 1; }
		printf '%s\t%s\t%s\t%s\n' "$name" $(( on / 3000 )) $(( off / 3000 )) "$taken" >>"$out"
	done < <(sql -qAt -c "SELECT name FROM plangate.cal_shapes ORDER BY name")
	perf_close
	check_f=$f
	if [[ -n $UPDATE ]]; then
		staged=$(mktemp "$(dirname "$f")/.$(basename "$f").XXXXXX")
		if ! merge_planning "$out" "$f" "$staged"; then
			rm -f "$staged" "$out"
			return 1
		fi
		check_f=$staged
	fi
	# against off: a shape the scan does not take plans within 5% and 20 k instructions of the scan off, one it takes within 40% and 20 k; a third column of planning.tsv lifts the ratio of a shape that is over, a fourth replaces the ratio by the k instructions the scan may add to the scan off
	awk -F'\t' 'NR == FNR { if ($0 !~ /^#/) { base[$1] = $2; over[$1] = $3; extra[$1] = $4 }; next }
		{ n++; on += $2; off += $3; b = ($1 in base) ? base[$1] : -1; sum += (b > 0 ? b : 0)
		  lim = ($1 in over && over[$1] != "") ? over[$1] : ($4 == "t" ? 1.4 : 1.05)
		  printf "%-34s %8d %8d %6.2f %8s %s\n", $1, $3, $2, $2 / ($3 ? $3 : 1), b >= 0 ? b : "-", $4 == "t" ? "scan" : "plan"
		  if (b < 0) { print "FAIL " $1 ": no ceiling in test/plan/planning.tsv (--update)"; fail = 1 }
		  else if ($2 > 1.3 * b + 20) { print "FAIL " $1 ": " $2 " k instructions to plan, ceiling " b; fail = 1 }
		  if (extra[$1] != "") { if ($2 > $3 + extra[$1]) { print "FAIL " $1 ": " $2 " k instructions to plan against " $3 " k with the scan off, over the " extra[$1] " k the scan may add"; fail = 1 } }
		  else if ($2 > lim * $3 + 20) { print "FAIL " $1 ": " $2 " k instructions to plan against " $3 " k with the scan off, over " lim "x"; fail = 1 } }
		END { printf "plangate --planning: %d shapes, %d k instructions to plan with the scan on against %d k off (%.2f), ceilings %d k\n", n, on, off, on / (off ? off : 1), sum
		      if (n == 0) { print "FAIL no shape ran"; fail = 1 }
		      if (on > 1.1 * sum) { print "FAIL the planning of the shapes together: " on " k instructions, ceilings " sum " k"; fail = 1 }
		      exit fail }' "$check_f" "$out" || rc=$?
	rm -f "$out"
	pg_ver=$(sql -qAt -c 'SHOW server_version_num') || { rm -f "$staged"; return 1; }
	[[ $pg_ver =~ ^[0-9]+$ ]] || { log "plangate --planning: invalid server_version_num: ${pg_ver:-empty}"; rm -f "$staged"; return 1; }
	if [[ -n $UPDATE ]]; then
		if (( rc == 0 )); then
			atomic_publish "$staged" "$f" || return 1
			log "updated test/plan/planning.tsv"
		else
			rm -f "$staged"
			log "update refused: leaving test/plan/planning.tsv unchanged"
		fi
		return $rc
	fi
	# the ceilings are the instructions of PostgreSQL 18: on another major a shape over its ceiling is a warning
	(( pg_ver / 10000 == 18 )) || { (( rc == 0 )) || log "WARN: ceilings are those of PostgreSQL 18"; return 0; }
	return $rc
}

# --calibrate: the estimates of each way of a shape against the instructions it takes (test/plan/calibrate.sql)
calibrate() {
	local name sig variant x p
	perf_session "plangate --calibrate" || return 0
	cal_load || { perf_close; return 1; }
	sql -qAt -c "SELECT plangate.cal_estimate()" >/dev/null || { perf_close; return 1; }
	local rows=""
	while IFS=$'\t' read -r name sig variant; do
		printf "SELECT plangate.cal_set('%s');\nSELECT plangate.cal_run('%s', 1, false);\nSELECT 'ready';\n" "$variant" "$name" >&"${PSQ[1]}"
		wait_for ready || { perf_close; return 1; }
		x=$(instr "$name" "$variant" false) || { perf_close; return 1; }
		p=$(instr "$name" "$variant" true) || { perf_close; return 1; }
		rows+="('$name', '$sig', $(( (x - p) / 3 ))),"
	done < <(sql -qAt -F $'\t' -c "SELECT name, sig, min(variant) FROM plangate.cal_plans GROUP BY name, sig ORDER BY name, sig")
	perf_close
	[[ -n $rows ]] || { log "FAIL: no calibrate shape ran"; return 1; }
	sql -qAt -c "INSERT INTO plangate.cal_measured VALUES ${rows%,}" >/dev/null
	sql -q -P footer=off -c "SELECT class, name, variants, CASE WHEN chosen THEN 'chosen' END AS pick, cost, rank_est, m_instr AS minstr, rank_meas, CASE WHEN wrong THEN 'WRONG' END AS check
		FROM plangate.cal_verdicts ORDER BY class, name, rank_est"
	sql -q -P footer=off -c "SELECT class, name, estimated_cheaper, estimated_dearer, cost_a, cost_b, m_a AS minstr_a, m_b AS minstr_b, CASE WHEN sift THEN 'sift' END AS check FROM plangate.cal_pairs ORDER BY class, name, cost_a" | sed '1s/^/mis-ranked pairs (the dearer by estimate takes 20% and 1M instructions fewer):\n/'
	sql -qAt -c "SELECT format('plangate --calibrate: %s of %s pairs of plans with a scan ranked the wrong way round, in %s of %s shapes', (SELECT count(*) FROM plangate.cal_pairs WHERE sift), (SELECT count(*) FROM plangate.cal_verdicts a JOIN plangate.cal_verdicts b ON a.name = b.name AND NOT a.chosen AND NOT b.chosen AND a.cost < b.cost AND (a.sift OR b.sift)), (SELECT count(DISTINCT name) FROM plangate.cal_pairs WHERE sift), (SELECT count(*) FROM plangate.cal_shapes))"
	sql -qAt -c "SELECT format('plangate --calibrate: %s shapes, %s plans, %s chosen plans slower than the best by over 20%% and 1M instructions', count(DISTINCT name), count(*), count(*) FILTER (WHERE wrong)) FROM plangate.cal_verdicts"
	estimate_misses
}

# the chosen plans that lose to the best by over 20% and 1M instructions, as rows of test/plan/estimate-misses.tsv: shape, lane, rows, the plan chosen and its price, the best
# plan and its price, M instructions of both, their ratio, state (known: class known in calibrate.tsv, else new), note. Prints WRONG lines and the count of known and new misses; a
# new one fails, so does a known one whose ratio grew over 25% beyond the ratio recorded in calibrate.tsv. --update writes the rows of this lane and size into the ledger (the
# notes of a row stay; a pending or timed-out row of the lane and size goes) and the worst ratio of each known shape into calibrate.tsv
estimate_misses() {
	local led=$REPO/test/plan/estimate-misses.tsv cal=$REPO/test/plan/calibrate.tsv miss ran led_stage cal_stage rc=0
	miss=$(mktemp)
	ran=$(mktemp)
	sql -qAt -c "SELECT name FROM plangate.cal_shapes ORDER BY name" >"$ran" || { rm -f "$miss" "$ran"; return 1; }
	[[ -s $ran ]] || { log "FAIL: no calibrate shape ran"; rm -f "$miss" "$ran"; return 1; }
	sql -qAt -F $'\t' -c "SELECT w.name, '$LANE', $ROWS, w.variants, w.cost, b.variants, b.cost, w.m_instr, b.m_instr, round(w.m_instr / b.m_instr, 2), CASE WHEN w.class = 'known' THEN 'known' ELSE 'new' END
		FROM plangate.cal_verdicts w JOIN LATERAL (SELECT x.variants, x.cost, x.m_instr FROM plangate.cal_verdicts x WHERE x.name = w.name ORDER BY x.m_instr LIMIT 1) b ON true
		WHERE w.wrong ORDER BY w.name" >"$miss" || { rm -f "$miss" "$ran"; return 1; }
	awk -F'\t' -v upd="${UPDATE:-}" 'NR == FNR { if ($0 !~ /^#/ && $3 != "") rec[$1] = $3; next }
		{ printf "WRONG %s: the planner chooses %s at %s M instructions, the best is %s at %s M (x%s, %s)\n", $1, $4, $8, $6, $9, $10, $11
		  if ($11 == "new") { nw++; bad = 1 }
		  else { kn++; if (!($1 in rec)) { print "GREW " $1 ": no ratio in calibrate.tsv, run --update"; if (!upd) bad = 1 }
		         else if ($10 > 1.25 * rec[$1]) { print "GREW " $1 ": x" $10 " against x" rec[$1] " recorded in calibrate.tsv"; if (!upd) bad = 1 } } }
		END { printf "plangate --calibrate: wrong: %d known, %d new\n", kn, nw; exit bad }' "$cal" "$miss" || rc=1
	if [[ -n $UPDATE ]]; then
		if (( rc == 0 )); then
			led_stage=$(mktemp "$(dirname "$led")/.$(basename "$led").XXXXXX")
			cal_stage=$(mktemp "$(dirname "$cal")/.$(basename "$cal").XXXXXX")
			if merge_calibrate_files "$miss" "$ran" "$LANE" "$ROWS" "$led" "$cal" "$led_stage" "$cal_stage" \
				&& atomic_publish "$led_stage" "$led" \
				&& atomic_publish "$cal_stage" "$cal"; then
				log "updated test/plan/estimate-misses.tsv and the ratios of test/plan/calibrate.tsv"
			else
				rm -f "$led_stage" "$cal_stage"
				rc=1
			fi
		else
			log "update refused: leaving test/plan/estimate-misses.tsv and test/plan/calibrate.tsv unchanged"
		fi
	fi
	rm -f "$miss" "$ran"
	return $rc
}

# the line of the device that one scan of a throwaway sift_col table takes under sift.gpu = on (empty: none that is hardware)
gpu_probe() {
	sql -q -c "CREATE TABLE gpu_probe AS SELECT i % 40 AS g, i::bigint AS v FROM generate_series(1, 20000) i" -c "CREATE INDEX gpu_probe_col ON gpu_probe USING sift_col (g, v)" \
		-c "VACUUM (FREEZE, ANALYZE) gpu_probe" >/dev/null
	sql -qAt -c "SET sift.gpu = 'on'" -c "SET sift.gpu_min_rows = 1" -c "SET enable_seqscan = off" -c "SET enable_indexscan = off" -c "SET enable_bitmapscan = off" \
		-c "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT g, count(*), sum(v) FROM gpu_probe GROUP BY g" 2>/dev/null | gpu_device
	sql -q -c "DROP TABLE gpu_probe" >/dev/null
}
# the query of a shape of shapes.sql, without its tags and its closing semicolon
shape_body() { awk -v n="$1" '$0 == "-- name: " n { on = 1; next } on && /^$/ { exit } on && !/^--/ { print }' "$REPO/test/plan/shapes.sql" | sed '$ s/;[[:space:]]*$//'; }
# the arbitration of the device against the CPU, on the rows of the gpu shapes: the small slice stays on the CPU under auto, the dense aggregate runs on the device under on, with the rows of off
gpu_arbitration() {
	local small dense out rc=0 diff
	small=$(shape_body gpu_small_slice) dense=$(shape_body gpu_dense_multi_agg)
	out=$(sql -qAt -c "SET sift.gpu = 'auto'" -c "SET sift.gpu_min_rows = 10000" -c "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) $small")
	[[ $out == *'GPU: not used'* ]] || { echo "FAIL gpu_small_slice: the 500 rows left the CPU under sift.gpu = auto, or EXPLAIN has no GPU line: $out"; rc=1; }
	out=$(sql -qAt -c "SET sift.gpu = 'on'" -c "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) $dense")
	[[ -n $(gpu_device <<<"$out") ]] || { echo "FAIL gpu_dense_multi_agg: no hardware device ran the scan under sift.gpu = on: $out"; rc=1; }
	diff=$(sql -qAt <<-SQL
		SET sift.gpu = 'on'; CREATE TEMP TABLE g_on AS $dense;
		SET sift.gpu = 'off'; CREATE TEMP TABLE g_off AS $dense;
		SELECT (SELECT count(*) FROM (SELECT * FROM g_on EXCEPT SELECT * FROM g_off) a) + (SELECT count(*) FROM (SELECT * FROM g_off EXCEPT SELECT * FROM g_on) b);
	SQL
	)
	[[ ${diff##*$'\n'} == 0 ]] || { echo "FAIL gpu_dense_multi_agg: the device and the CPU return different rows"; rc=1; }
	(( rc )) || echo "plangate gpu: the slice stays on the CPU, the dense aggregate runs on the device and returns the CPU rows"
	return $rc
}

GPU=
if [[ $LANE == gpu ]]; then
	[[ -z $TABLE && -z $CAL ]] || { log "--lane gpu runs the heap tables of the area gpu: not with --table, --calibrate or --planning"; exit 1; }
	LANE=stock GPU=1
	: "${SLICE=gpu}"
fi
if [[ -n ${SLICE+x} ]]; then
	[[ -z $CAL ]] || { log "--slice picks shapes of shapes.sql: --calibrate and --planning take the shapes of calibrate.tsv (--shapes)"; exit 1; }
	AREAS_RUN=$(slice_areas "$SLICE") || exit 1
	[[ ,$AREAS_RUN, != *,gpu,* ]] || GPU=1
fi
[[ -z $GPU || -z $TABLE ]] || { log "the area gpu runs the heap tables: not with --table"; exit 1; }
IFS=, read -ra LANES <<<"$LANE"
(( ${#LANES[@]} == 1 )) || [[ -z $CAL && -z $GPU && ,$LANE, != *,gpu,* ]] || { log "several lanes run the shapes on one database: not with --calibrate, --planning or the area gpu"; exit 1; }
# the planner settings of a lane (serial plans, no JIT and the stock planner costs: the bands are ratios of the costs the server ships with, whatever its configuration)
# and its key in test/plan/bands.tsv: stock, table, tuned, tabletuned or stock4t, with @ROWS at another size
lane_settings() {
	settings=(max_parallel_workers_per_gather=0 jit=off seq_page_cost=1 random_page_cost=4 cpu_tuple_cost=0.01 effective_cache_size=4GB work_mem=4MB)
	case $1 in
		stock) ;;
		tuned) settings=(max_parallel_workers_per_gather=8 jit=off seq_page_cost=100 random_page_cost=4 cpu_tuple_cost=0.01 effective_cache_size=4GB work_mem=4GB hash_mem_multiplier=2) ;;
		stock-4t) settings=(max_parallel_workers_per_gather=4 jit=off seq_page_cost=1 random_page_cost=4 cpu_tuple_cost=0.01 effective_cache_size=4GB work_mem=64MB) ;;
		*) log "unknown lane $1 (stock, stock-4t, tuned or gpu)"; return 1 ;;
	esac
	[[ $1 != stock-4t || ( -z $TABLE && -z $CAL ) ]] || { log "--lane stock-4t has no --table bands, and --calibrate and --planning count the instructions of serial plans"; return 1; }
	LK=${TABLE:+table}$(case $1 in tuned) echo tuned ;; stock-4t) echo stock4t ;; esac)
	LK=${LK:-stock}
	[[ $ROWS == 30000 ]] || LK+=@$ROWS
	settings+=("plangate.lane=$LK")
	[[ -z $CAL ]] || settings+=(max_parallel_workers_per_gather=0)
}
lane_apply() {
	lane_settings "$1" || return 1
	{ echo "ALTER DATABASE $DB RESET ALL;"; for s in ${settings[@]+"${settings[@]}"}; do printf "ALTER DATABASE %s SET %s TO '%s';\n" "$DB" "${s%%=*}" "${s#*=}"; done; } | sql -q >/dev/null
}
seen_lanes=" "
for l in ${LANES[@]+"${LANES[@]}"}; do
	lane_settings "$l" || exit 1
	[[ $seen_lanes != *" $LK "* ]] || { log "duplicate lane $l ($LK)"; exit 1; }
	seen_lanes+="$LK "
done
# the sessions that run the shapes (--jobs; default: up to 4 without timings, else 1: a time is measured alone)
if [[ -z $JOBS ]]; then
	JOBS=1
	(( RUNS > 0 )) || [[ -n $GPU ]] || JOBS=$(( $(nproc) < 4 ? $(nproc) : 4 ))
fi
: "${FORMAT:=$(format_default)}"
format_valid "$FORMAT" || { echo "plangate: unknown format $FORMAT (f2, f1 or release)" >&2; exit 1; }
FMT_OPT=$(format_setting "$FORMAT") BANDS=$(format_bands "$FORMAT")
DBNOW=postgres sql -qAt -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" -c "CREATE DATABASE $DB"
testing=$(FMT_OPT= sql -qAt -c "CREATE EXTENSION pg_sift" -c "SELECT current_setting('sift.test_create_format1', true) IS NOT NULL" | tail -1)
format_check_flavor "$FORMAT" "$testing" strict || exit 1
lane_apply "${LANES[0]}"
if [[ -n $GPU ]]; then
	device=$(gpu_probe)
	if [[ -z $device ]]; then
		rest=$(tr , '\n' <<<"$AREAS_RUN" | grep -vx gpu | paste -sd, - || true)
		log "gpu: no usable hardware Vulkan device (a build without VULKAN=1, no loader or driver, or a software renderer): the area gpu is skipped"
		[[ -n $rest ]] || exit 0
		AREAS_RUN=$rest
	else
		log "gpu: $device"
		printf "ALTER DATABASE %s SET sift.gpu TO 'auto';\nALTER DATABASE %s SET sift.gpu_min_rows TO '10000';\n" "$DB" "$DB" | sql -q >/dev/null
	fi
fi
log "tables: $ROWS events, seed $SEED"
sql -q -v n="$ROWS" -v seed="$SEED" -f "$REPO/test/col/run.sql" -f "$REPO/test/plan/gen.sql" ${TABLE:+-f "$REPO/test/plan/table.sql"} -f "$REPO/test/plan/run.sql" ${CAL:+-f "$REPO/test/plan/calibrate.sql"} >/dev/null
[[ -z $CAL ]] || { if [[ -n $PLAN ]]; then planning; else calibrate; fi; exit $?; }
sql -q <<-SQL >/dev/null
	\\copy plangate.bands FROM '$REPO/test/plan/$BANDS'
SQL

# the shapes in JOBS sessions, each its slice of them, into plangate.results
run_shapes() {
	local j pids=() rc=0
	for (( j = 0; j < JOBS; j++ )); do
		sql -q -v runs="$RUNS" -v pattern="$ONLY" -v areas="$AREAS_RUN" -v job="$j" -v jobs="$JOBS" >/dev/null <<-SQL &
			\\set text \`cat '$REPO/test/plan/shapes.sql'\`
			SELECT plangate.run_all(:'text', :runs, :'pattern', :'areas', :job, :jobs);
		SQL
		pids+=($!)
	done
	for j in ${pids[@]+"${pids[@]}"}; do wait "$j" || rc=1; done
	return $rc
}

# the expected plans and cost bands, of every lane, are the costs of PostgreSQL 18: on another major their drift is a warning, a wrong result still fails
pg_ver=$(sql -qAt -c 'SHOW server_version_num') || { log "FAIL: could not read server_version_num"; exit 1; }
[[ $pg_ver =~ ^[0-9]+$ ]] || { log "FAIL: invalid server_version_num: ${pg_ver:-empty}"; exit 1; }
hard=true
(( pg_ver / 10000 == 18 )) || hard="p !~ '^(plan|ratio):'"

if [[ -n $UPDATE ]]; then
	mkdir -p "$SIFT_TMP"
	STAGED_BANDS=$(mktemp "$SIFT_TMP/plangate-bands.XXXXXX")
fi

# one lane on the tables: its settings (the first lane's are those the tables were built under), the shapes, the report and staging of its bands; BAD=1 when it fails
run_lane() {
	local parallel= bad total lost lane_rows
	[[ $1 == stock ]] || parallel=1
	if [[ $1 == "${LANES[0]}" ]]; then lane_settings "$1"; else lane_apply "$1"; fi
	sql -q -c "TRUNCATE plangate.results" >/dev/null
	log "shapes${LANES[1]:+ of the lane $LK}, $JOBS sessions"
	if ! run_shapes; then
		BAD=1
		UPDATE_BLOCKED=1
		return 1
	fi
	sql -q -P footer=off <<-SQL
		SELECT name AS shape, chosen, plan AS expected, round(ratio::numeric, 3) AS cost_ratio, concat_ws(' ', lo, hi) AS band,
			   round(native_ms::numeric, 1) AS native_ms, round(scan_ms::numeric, 1) AS scan_ms, verdict, ${parallel:+native_workers || '/' || workers AS workers,}
			   CASE WHEN EXISTS (SELECT 1 FROM unnest(problems) p WHERE $hard) THEN 'FAIL' WHEN known <> '{}' THEN 'GAP' END AS check
		FROM plangate.results ORDER BY name
	SQL
	sql -qAt <<-SQL
		SELECT 'KNOWN ' || name || ': ' || plan || ': ' || array_to_string(known, '; ') FROM plangate.results WHERE known <> '{}' ORDER BY name;
		SELECT CASE WHEN $hard THEN 'FAIL ' ELSE 'WARN ' END || name || ': ' || p FROM plangate.results, unnest(problems) p ORDER BY name LIMIT 40;
		SELECT format('plangate${LANES[1]:+ $LK}: %s shapes, %s on the scan, %s wins, %s ties, %s loses, %s missed wins, %s known gaps, %s failures',
			count(*), count(*) FILTER (WHERE chosen = 'scan'), count(*) FILTER (WHERE verdict = 'win'), count(*) FILTER (WHERE verdict = 'tie'),
			count(*) FILTER (WHERE verdict = 'lose'), count(*) FILTER (WHERE verdict = 'miss'), count(*) FILTER (WHERE known <> '{}'),
			count(*) FILTER (WHERE EXISTS (SELECT 1 FROM unnest(problems) p WHERE $hard)))
		FROM plangate.results;
	SQL
	total=$(sql -qAt -c "SELECT count(*) FROM plangate.results")
	if [[ ! $total =~ ^[0-9]+$ ]] || (( total == 0 )); then
		log "FAIL: no shape ran"
		BAD=1
		UPDATE_BLOCKED=1
		return 1
	fi
	if [[ -n $WARN ]]; then sql -qAt -c "SELECT 'WARN ' || name || ': the scan is slower than native (' || round(scan_ms::numeric, 1) || ' ms against ' || round(native_ms::numeric, 1) || ')' FROM plangate.results WHERE verdict = 'lose' ORDER BY name"; fi
	if [[ -n $UPDATE ]]; then
		# a scan the lane loses is a regression or a gap: never recorded as the plan
		lost=$(sql -qAt -c "SELECT string_agg(r.name, ', ' ORDER BY r.name) FROM plangate.results r JOIN plangate.bands b ON b.lane = '$LK' AND b.name = r.name
			WHERE b.plan = 'scan' AND r.chosen = 'normal' AND NOT r.coexist AND (r.gap IS NULL OR r.gap_problems = '{}')")
		if [[ -n $lost ]]; then
			log "update refused: the scan of $lost is lost in $LK: fix it, or tag the shape -- gap: S113-NN (or the area coexist)"
			BAD=1
			UPDATE_BLOCKED=1
			return 1
		fi
		# only reviewable plan/ratio/gap-closed drift can update; hard errors and (without --warn-time) timing losses block publication
		bad=$(sql -qAt -c "SELECT count(*) FILTER (WHERE EXISTS (SELECT 1 FROM unnest(problems) p WHERE p !~ '^(plan|ratio|gap closed):')) + CASE WHEN ${WARN:-0} = 1 THEN 0 ELSE count(*) FILTER (WHERE verdict = 'lose') END FROM plangate.results")
		if [[ ! $bad =~ ^[0-9]+$ ]] || (( bad > 0 )); then
			BAD=1
			UPDATE_BLOCKED=1
			return 1
		fi
		# the plan this lane chooses (either and a gap that still holds stay) and the band of a factor of 2 around its ratio, in 2 significant digits
		lane_rows=$(mktemp "$SIFT_TMP/plangate-lane.XXXXXX")
		if ! sql -qAt -F $'\t' -c "SELECT '$LK', name, CASE WHEN plan = 'either' THEN plan WHEN gap IS NOT NULL AND gap_problems <> '{}' THEN 'gap:' || gap ELSE chosen END,
			coalesce(round(ratio::numeric / 2, 1 - floor(log(ratio::numeric / 2))::int)::text, '-'), coalesce(round(ratio::numeric * 2, 1 - floor(log(ratio::numeric * 2))::int)::text, '-')
			FROM plangate.results" >"$lane_rows" || (( $(wc -l <"$lane_rows") != total )); then
			rm -f "$lane_rows"
			BAD=1
			UPDATE_BLOCKED=1
			return 1
		fi
		cat "$lane_rows" >>"$STAGED_BANDS"
		rm -f "$lane_rows"
	else
		bad=$(sql -qAt -c "SELECT count(*) FILTER (WHERE EXISTS (SELECT 1 FROM unnest(problems) p WHERE $hard)) + CASE WHEN ${WARN:-0} = 1 THEN 0 ELSE count(*) FILTER (WHERE verdict = 'lose') END FROM plangate.results")
		(( bad == 0 )) || BAD=1
	fi
}

BAD=0
UPDATE_BLOCKED=0
for l in ${LANES[@]+"${LANES[@]}"}; do run_lane "$l" || true; done
[[ -z ${device:-} ]] || gpu_arbitration || { BAD=1; UPDATE_BLOCKED=1; }
if [[ -n $UPDATE ]]; then
	if (( UPDATE_BLOCKED == 0 && BAD == 0 )); then
		merge_bands "$STAGED_BANDS" "$REPO/test/plan/$BANDS" || BAD=1
		(( BAD != 0 )) || log "updated test/plan/$BANDS"
	else
		log "update refused: leaving test/plan/$BANDS unchanged"
	fi
fi
(( BAD == 0 )) || exit 1
