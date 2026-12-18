#!/usr/bin/env bash
# Differential test of the aggregate pushdown (docs/AGG.md, "Differential suite"): every query of a corpus runs in one session with
# sift.enable_agg off (the reference: the plan PostgreSQL has without sift) and in variants (parallel workers 0 and 2, sift.simd scalar
# and auto), the results are compared in the database (test/col/run.sql), and the plans are read to report which queries used
# Custom Scan (SiftAgg...).
#
#   scripts/run/coldiff.sh [--suite fixtures|analytics|all] [--corpus REGEX] [--rows N] [--bench] [--strict-shape] [--keep] [--format f2|f1|release]
#   scripts/run/coldiff.sh [--slice K/N] [--list]   one of N disjoint slices of the corpus (the Kth of every N queries in name order); --list prints the queries the options select and stops
#   scripts/run/coldiff.sh --selftest
#   scripts/run/coldiff.sh --duplicates   needs no cluster: the fixtures that have the same statement and the same tags (exit 1 when there are any)
#
#   --suite S           fixtures: the small orders table of test/col/fixture.sql, the corpus test/col/fixtures/*.sql and the scenarios
#                       (the DML heap states); analytics: the corpus of bench/sql/analytics (SIFT_ANALYTICS_DIR, queries --queries GLOB)
#                       on its generator (--rows orders, default 20000, --stores N); all (default) runs both
#   --format F          the format of the indexes of the test databases: f2 (default: Format 2.0), f1 (Format 1, the testing build) or release (the
#                       release build, which defines no test setting: nothing test-only is set or read; test/col/format.sh)
#   --fast              the smoke tier of one engine (sift_col, or sift_table with --table), in about 17 s: the fixtures suite on one fixture per shape and
#                       table of its FROM (fast_files), the variants on and on-par, the scenarios dml, abort and vacuum (--variants and --scenarios say
#                       otherwise), 1500 fixture rows, --scenario-slices 3 and --sift-check
#   --sift-check        sift.check finds no problem in the fixture indexes and tables after the dml and vacuum scenarios
#   --fail-fast         a stage that failed ends the run after its own report (the full tier: a red slice does not run the scenarios after it)
#   --jobs N            the files of a corpus run in N sessions at once (default 2; 1 with --bench and in the held snapshot scenarios)
#   --corpus REGEX      only the queries whose file name matches (name@K400 is the query on the set K400)
#   --variants LIST     comma separated: off-par on on-par on-scalar on-par-scalar (the reference "off" always runs; default all five)
#   --scenarios LIST    fixtures: insert update delete abort vacuum hot recycle held maint, or all (default) or none; dml (the inserts, updates and
#                       deletes of the first three in one state, one check) and held-lite (held without its repeatable read twin and the check after the writer committed: the dml and vacuum states cover them) are named only
#   --bench [--runs N]  only the corpus, with the median of N runs (default 5) of the reference and of "on"; prints the go/no-go lines:
#                       the K4000 queries of the shapes that must push down at least 20 times faster, K10 and K400 not slower (0.95)
#   --bench-workers N   the "on" runs of --bench use max_parallel_workers_per_gather N with the real parallel costs (default 0; the reference stays serial)
#                       A query whose plan does not meet its `-- expect:` tag (agg: SiftAgg; plain: no SiftAgg) fails.
#                       `-- expect_f1:` replaces it on Format 1 indexes (--format f1) for a shape that format's readers do not answer.
#   --strict-shape      a bench target missed fails too (default: reported)
#   --rel X --abs X     tolerance of float columns: |x - y| <= abs + rel * max(|x|, |y|) (defaults 1e-9 and 1e-12)
#   --no-index          without the column index: plain against plain (the self-check of the harness); without the flag a missing
#                       access method or a failing CREATE INDEX skips the suite with a message
#   --col-am NAME       the access method (default: sift_col)
#   --table             the fixtures suite on sift_table: the fixture tables are rewritten USING sift_table (with the paths of --col-paths declared for
#                       their jsonb columns) instead of getting a column index, the scenarios
#                       that need a heap (hot, recycle) are skipped and maint is VACUUM and VACUUM FULL (own database sift_coldiff_tbl);
#                       `-- expect: plain` is not checked (a table answers shapes a column index declines), the results always are
#   --col-paths SPEC    the `paths` reloption of the fixture index; --col-index FILE the DDL of the analytics index (default
#                       test/col/index.sql, USING sift_col replaced by --col-am)
#   --scenario-slices N each scenario runs the scenario queries of one slice of N (query i is in slice i mod N), the slice moving from one scenario to
#                       the next, so that every query meets a heap state and every state meets queries of every kind (default 1: all of them everywhere)
#   --fixture-rows N    rows of the fixture table (default 4000), --seed N its generator seed; above 4000 the t_* tables grow with it
#   --capability        every fixture runs under the raised page costs, not only the ones that expect the scan, so that `used` tells whether the pushdown
#                       can answer the query
#   --default-costs     the fixtures run at the server's costs: the page costs of a fixture that expects the scan are not raised (they are on the
#                       default tiny table, where the btree plan looks cheap too); with --fixture-rows 300000 the plan choice is the planner's own
#   --mutate KIND       perturbs the "on" results (int float float-tiny text null rows dup order type cols), to prove a failure is seen
#   --selftest          runs the fixture corpus plain against plain (must pass), then every mutation (must fail, float-tiny pass)
#   --keep              keeps the databases (sift_coldiff_fix, sift_coldiff_ana) and the scripts in $SIFT_TMP/coldiff
# Needs the scripts/pgtest.sh cluster installed and started (SIFT_TMP, SIFT_PORT). Exit 1 on a failure: a result that differs, a
# reference run that fails, a query without a result (and, with --strict-shape, a shape expectation that does not hold).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
export SIFT_TMP=${SIFT_TMP:-/tmp/sift-arch}
OUT=$SIFT_TMP/coldiff
SUITE=all CORPUS= ROWS=20000 STORES= BENCH= BENCH_WORKERS=0 RUNS=5 STRICT= KEEP= NOINDEX= MUTATE= SELFTEST= SEED=0 FIXROWS= DEFAULT_COSTS=0 CAPABILITY=0 REL=1e-9 ABS=1e-12
FORMAT= JOBS=2 VARIANTS= SCENARIOS= FAST= SIFTCHECK= DUPLICATES= SLICES= COL_AM= COL_INDEX= VERBOSE= TBL= SLICE_K=1 SLICE_N=1 LIST= FAILFAST=
COL_PATHS='attributes->channel text, attributes->normalized bool, attributes->weight float8, attributes->tier text, attributes->code astext, metrics.* float8, items[]{category text, sku text, kind text, qty int4, price float8, discount float8}, notes[]{type text, author_kind text}'
ANALYTICS_DIR=${SIFT_ANALYTICS_DIR:-$REPO/bench/sql/analytics}
QUERIES=
DB_PREFIX=${COLDIFF_DB:-sift_coldiff}

while (( $# )); do
	case $1 in
		--bench) BENCH=1 ;; --bench-workers) BENCH_WORKERS=$2; shift ;; --strict-shape) STRICT=1 ;; --keep) KEEP=1 ;; --no-index) NOINDEX=1 ;; --table) TBL=1 ;; --selftest) SELFTEST=1 ;; --list) LIST=1 ;; -v|--verbose) VERBOSE=1 ;;
		--slice) [[ $2 =~ ^([1-9][0-9]*)/([1-9][0-9]*)$ ]] && (( BASH_REMATCH[1] <= BASH_REMATCH[2] )) || { sed -n '2,53p' "$0"; exit 1; }; SLICE_K=${BASH_REMATCH[1]} SLICE_N=${BASH_REMATCH[2]}; shift ;;
		--suite) SUITE=$2; shift ;; --corpus) CORPUS=$2; shift ;; --rows) ROWS=$2; shift ;; --stores) STORES=$2; shift ;; --runs) RUNS=$2; shift ;;
		--variants) VARIANTS=$2; shift ;; --scenarios) SCENARIOS=$2; shift ;; --rel) REL=$2; shift ;; --abs) ABS=$2; shift ;;
		--col-am) COL_AM=$2; shift ;; --col-paths) COL_PATHS=$2; shift ;; --col-index) COL_INDEX=$2; shift ;; --mutate) MUTATE=$2; shift ;;
		--fixture-rows) FIXROWS=$2; shift ;; --scenario-slices) SLICES=$2; shift ;; --default-costs) DEFAULT_COSTS=1 ;; --fail-fast) FAILFAST=1 ;; --jobs) JOBS=$2; shift ;; --format) FORMAT=$2; shift ;; --fast) FAST=1 ;; --sift-check) SIFTCHECK=1 ;; --duplicates) DUPLICATES=1 ;; --capability) CAPABILITY=1 ;; --seed) SEED=$2; shift ;; --analytics-dir) ANALYTICS_DIR=$2; shift ;; --queries) QUERIES=$2; shift ;;
		*) sed -n '2,53p' "$0"; exit 1 ;;
	esac
	shift
done
[[ $SUITE == fixtures || $SUITE == analytics || $SUITE == all ]] || { sed -n '2,53p' "$0"; exit 1; }
. "$REPO/test/col/format.sh"
: "${FORMAT:=$(format_default)}"
format_valid "$FORMAT" || { sed -n '2,53p' "$0"; exit 1; }
[[ -z $FAST ]] || { : "${VARIANTS:=on,on-par}" "${SCENARIOS:=dml,abort,vacuum}" "${FIXROWS:=1500}" "${SLICES:=3}"; SIFTCHECK=1; [[ $SUITE != all ]] || SUITE=fixtures; }
: "${VARIANTS:=off-par,on,on-par,on-scalar,on-par-scalar}" "${SCENARIOS:=all}" "${FIXROWS:=4000}" "${SLICES:=1}"
[[ -n $STORES ]] || STORES=$(( ROWS / 30 > 100 ? ROWS / 30 : 100 ))
QUERIES=${QUERIES:-$ANALYTICS_DIR/queries/*.sql}
# a variant list as a PostgreSQL array literal: the reference always runs
VARIANT_ARRAY="{${VARIANTS}}"

sql() { PGOPTIONS='-c client_min_messages=warning' SIFT_DB=$DB "$REPO/scripts/pgtest.sh" psql -v ON_ERROR_STOP=1 -qAt "$@"; }
table() { PGOPTIONS='-c client_min_messages=warning' SIFT_DB=$DB "$REPO/scripts/pgtest.sh" psql -v ON_ERROR_STOP=1 -q -P footer=off "$@"; }
log() { printf '[coldiff %s] %s\n' "$(date +%T)" "$*" >&2; }
skip() { printf 'coldiff: SKIP: %s\n' "$*"; }
FAILED=0
DB=postgres
DBS=()

mkdir -p "$OUT"
cleanup() {
	[[ -n $KEEP ]] && { log "kept: ${DBS[*]-} (scripts in $OUT)"; return; }
	for DB in ${DBS[@]+"${DBS[@]}"}; do DB=postgres sql -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" >/dev/null 2>&1 || true; done
}
trap cleanup EXIT

# fresh_db NAME: an empty database with sift, the test-only extension and the runner
fresh_db() {
	DB=postgres sql -c "DROP DATABASE IF EXISTS $1 WITH (FORCE)" -c "CREATE DATABASE $1"
	DBS+=("$1")
	DB=$1
	sql -c "CREATE EXTENSION pg_sift"
	format_apply "$FORMAT"
	sql -c "CREATE EXTENSION IF NOT EXISTS pg_sift_test" 2>/dev/null || true
	sql -f "$REPO/test/col/run.sql"
}

# the access method of the column index: --col-am, else sift_col; empty when none exists (or --no-index)
resolve_am() {
	[[ -z $NOINDEX ]] || return 0
	if [[ -n $TBL ]]; then AM=sift_table; elif [[ -n $COL_AM ]]; then AM=$COL_AM; else
		AM=sift_col
	fi
	[[ -n $AM && $(sql -c "SELECT count(*) FROM pg_am WHERE amname = '$AM'") == 1 ]] || { skip "no column index access method ($AM): run with --no-index for the plain-against-plain self-check"; AM=; return 1; }
}

# ---------- corpus ----------
# fixture_name FILE: the name of a fixture is its path under test/col/fixtures without .sql (a file elsewhere, an analytics query, is its base name), in FXNAME
fixture_name() {
	local f=$1
	if [[ $f == "$REPO/test/col/fixtures/"* ]]; then f=${f#"$REPO/test/col/fixtures/"}; else f=${f##*/}; fi
	FXNAME=${f%.sql}
}
all_fixtures() { find "$REPO/test/col/fixtures" -name '*.sql' | LC_ALL=C sort; }

# files FILE...: those whose name matches --corpus, and of them the Kth of every N (--slice K/N), one per line. The slices of a corpus are disjoint
# and together all of it, so that N jobs with --slice 1/N .. N/N test what one job without it tests (scripts/ci.sh --selftest checks it)
files() {
	local f i=0
	for f in "$@"; do
		[[ -z $CORPUS ]] || { fixture_name "$f"; [[ $FXNAME =~ $CORPUS ]]; } || continue
		(( i++ % SLICE_N == SLICE_K - 1 )) && echo "$f"
	done
	return 0
}

# corpus_scripts SCEN JOBS FILES...: the psql scripts $OUT/SCEN.K.psql (K < JOBS) of run_corpus, the files dealt to them in turn, each file's text inline (the first
# newline at its end off, as a backquoted cat gives it); prints the names of the files the scripts run
corpus_scripts() {
	local scen=$1 jobs=$2 head
	shift 2
	head=$(printf '%s\n' "\\set ON_ERROR_STOP 0" "LOAD 'pg_sift';" "SET coldiff.bench_workers = $BENCH_WORKERS;" "SET coldiff.default_costs = $DEFAULT_COSTS;" \
		"SET coldiff.capability = $CAPABILITY;" "SET coldiff.no_index = '${NOINDEX:+1}';" "SET coldiff.on_table = '${TBL:+1}';" "\\o /dev/null")
	[[ -z ${HELD:-} ]] || head+=$'\nBEGIN ISOLATION LEVEL REPEATABLE READ;\nSELECT count(*) FROM orders;'
	[[ -z ${SNAP_SYNC:-} ]] || head+=$'\n'"\\! touch '$OUT/snap.taken'"$'\n'"\\! while [ ! -e '$OUT/snap.go' ]; do sleep 0.1; done"
	HEAD=$head awk -v held="${HELD:-}" -v jobs="$jobs" -v base="$OUT/$scen" -v scen="$scen" -v fx="$REPO/test/col/fixtures/" '
		BEGIN { for (k = 0; k < jobs; k++) print ENVIRON["HEAD"] > (base "." k ".psql") }
		function flush(   name, k, lit, sc) {
			if (file == "" || (held && iso)) return
			if (index(body, "$cdf$")) { print "coldiff: " file " has the quote $cdf$ of the corpus scripts" > "/dev/stderr"; exit 1 }
			name = file
			if (index(file, fx) == 1) name = substr(file, length(fx) + 1); else sub(/.*\//, "", name)
			sub(/\.sql$/, "", name); print name
			k = n++ % jobs; sc = base "." k ".psql"; lit = "$cdf$" body "$cdf$"
			if (!held) { print "SELECT coldiff.iso(" lit ") AS iso \\gset" > sc; print "BEGIN ISOLATION LEVEL :iso;" > sc }
			print "SELECT coldiff.run_query(:\047scen\047, \047" name "\047, " lit ", :\047variants\047::text[], :runs, nullif(:\047mutate\047, \047\047), :\047rel\047::float8, :\047abs\047::float8);" > sc
			if (!held) print "COMMIT;" > sc
			# the output of the queries goes to /dev/null: a line on stderr every 50 files says how far the run is
			if (n % 50 == 0) print "\\! date +\047[coldiff %T] " scen ": " n " files done\047 >&2" > sc
		}
		FNR == 1 { flush(); file = FILENAME; body = ""; iso = 0 }
		{ body = FNR == 1 ? $0 : body "\n" $0 }
		/^-- isolation:/ { iso = 1 }
		END { flush(); if (held) for (k = 0; k < jobs; k++) print "COMMIT;" > (base "." k ".psql") }' "$@"
}

# run_corpus SCEN FILES...: the files in --jobs psql sessions of the database $DB, each in a transaction of its own (isolation of its tag);
# HELD=1: all in one REPEATABLE READ transaction of one session whose snapshot is taken first (SNAP_SYNC=1: then wait for $OUT/snap.go, after
# announcing the snapshot in $OUT/snap.taken); a file with an isolation tag does not run held. Results go to coldiff.results.
run_corpus() {
	local scen=$1 names=() jobs=$JOBS k pids=()
	shift
	[[ -z ${HELD:-} && -z $BENCH ]] || jobs=1
	(( $# >= jobs )) || jobs=$(( $# ? $# : 1 ))
	rm -f "$OUT/$scen".*.psql "$OUT/$scen.names"
	corpus_scripts "$scen" "$jobs" "$@" </dev/null >"$OUT/$scen.names" || { FAILED=1; log "FAIL $scen: the corpus scripts were not written"; return 0; }
	mapfile -t names <"$OUT/$scen.names"
	rm -f "$OUT/snap.go" "$OUT/snap.taken"
	[[ -z ${VERBOSE:-} ]] || log "$scen: ${#names[@]} files in $jobs sessions ($OUT/$scen.*.psql)"
	for (( k = 0; k < jobs; k++ )); do
		sql -v scen="$scen" -v variants="$VARIANT_ARRAY" -v runs="${RUNS_NOW:-1}" -v mutate="$MUTATE" -v rel="$REL" -v abs="$ABS" -f "$OUT/$scen.$k.psql" >/dev/null &
		pids+=($!)
	done
	for k in "${pids[@]}"; do wait "$k" || true; done
	# a file without a result raised an error that the runner did not catch
	local missing
	missing=$(sql -v scen="$scen" -v names="{$(IFS=,; echo "${names[*]-}")}" <<-'SQL'
		SELECT string_agg(n, ' ') FROM unnest(:'names'::text[]) n
		WHERE NOT EXISTS (SELECT 1 FROM coldiff.results r WHERE r.scenario = :'scen' AND (r.name = n OR r.name LIKE n || '@%'))
	SQL
	)
	if [[ -n $missing ]]; then FAILED=1; log "FAIL $scen: no result for: $missing"; fi
}

# failures SCEN: the number of results that fail (and the shape expectations that are not met, with --strict-shape)
failures() {
	sql -v scen="$1" <<-'SQL'
		SELECT count(*) FROM coldiff.results WHERE scenario = :'scen' AND (NOT ok OR shape_ok = false)
	SQL
}

# report SCEN [full]: the coverage table (full; shape notes are its last column), the failures with the rows that differ and one summary line
report() {
	local scen=$1
	if [[ ${2:-} == full ]]; then
		table -v scen="$scen" <<-'SQL'
			SELECT name AS query, coalesce(max(shape), '') AS shape, max(expect) AS expect,
				   CASE WHEN count(*) FILTER (WHERE variant = 'skip') > 0 THEN 'skip' WHEN bool_and(ok) THEN 'equal' ELSE 'DIFF' END AS result,
				   CASE WHEN count(*) FILTER (WHERE variant = 'on') = 0 THEN '-' WHEN bool_or(used) FILTER (WHERE variant = 'on') THEN 'yes' ELSE 'no' END AS siftagg,
				   round(max(ref_ms)::numeric, 1) AS off_ms, round(max(ms) FILTER (WHERE variant = 'on')::numeric, 1) AS on_ms,
				   round((max(ref_ms) / nullif(max(ms) FILTER (WHERE variant = 'on'), 0))::numeric, 1) AS speedup,
				   CASE WHEN bool_or(shape_ok = false) THEN 'FAIL: expect ' || max(expect) ELSE '' END AS shape_note
			FROM coldiff.results WHERE scenario = :'scen' GROUP BY name ORDER BY name
		SQL
	fi
	(( $(sql -v scen="$scen" <<<"SELECT count(*) FROM coldiff.results WHERE scenario = :'scen' AND NOT ok") == 0 )) || table -v scen="$scen" <<-'SQL'
		SELECT name AS "FAIL", variant, detail FROM coldiff.results WHERE scenario = :'scen' AND NOT ok ORDER BY id LIMIT 40
	SQL
	(( $(sql -v scen="$scen" <<<"SELECT count(*) FROM coldiff.results WHERE scenario = :'scen' AND shape_ok = false") == 0 )) || table -v scen="$scen" <<-'SQL'
		SELECT name AS "FAIL (plan against its expect tag)", variant, expect, CASE WHEN used THEN 'SiftAgg' ELSE 'plain' END AS plan FROM coldiff.results
		WHERE scenario = :'scen' AND shape_ok = false ORDER BY id LIMIT 40
	SQL
	sql -v scen="$scen" <<-'SQL'
		SELECT format('coldiff[%s]: %s queries, %s runs: %s equal, %s DIFFER, %s requires unmet; SiftAgg used by %s of %s; plans against their expect tag %s',
			:'scen', count(DISTINCT name), count(*) FILTER (WHERE variant <> 'skip'), count(*) FILTER (WHERE ok AND variant <> 'skip'), count(*) FILTER (WHERE NOT ok),
			count(DISTINCT name) FILTER (WHERE variant = 'skip'),
			count(DISTINCT name) FILTER (WHERE variant = 'on' AND used), count(DISTINCT name) FILTER (WHERE variant = 'on'),
			count(DISTINCT name) FILTER (WHERE shape_ok = false))
		FROM coldiff.results WHERE scenario = :'scen'
	SQL
	(( $(failures "$scen") == 0 )) || FAILED=1
}

# the go/no-go lines of --bench: K4000 queries that must push down: 20x; K10 and K400: no slowdown
bench_verdict() {
	table -v scen="$1" <<-'SQL'
		SELECT name AS query, CASE WHEN used THEN 'SiftAgg' ELSE 'plain' END AS plan, round(ref_ms::numeric, 1) AS off_ms, round(ms::numeric, 1) AS on_ms,
			   round((ref_ms / nullif(ms, 0))::numeric, 1) AS speedup, coldiff.bench_target(scenario, name, expect, used, ref_ms, ms) AS target
		FROM coldiff.results WHERE scenario = :'scen' AND variant = 'on' ORDER BY name
	SQL
	local missed
	missed=$(sql -v scen="$1" <<-'SQL'
		SELECT count(*) FROM coldiff.results WHERE scenario = :'scen' AND variant = 'on' AND coldiff.bench_target(scenario, name, expect, used, ref_ms, ms) ~ '^(MISSED|NOT|REGRESSION)'
	SQL
	)
	(( missed == 0 )) || { log "bench: $missed targets missed${STRICT:+ (strict: failing)}"; [[ -z $STRICT ]] || FAILED=1; }
}

# check SCEN FILES...: one corpus run and its report (the coverage table for the main run of a suite)
check() {
	local scen=$1 full=${REPORT_FULL:-}; shift
	if [[ -n $BENCH ]]; then RUNS_NOW=$RUNS run_corpus "$scen" "$@"; else run_corpus "$scen" "$@"; fi
	report "$scen" "$full"
	[[ -z $BENCH ]] || bench_verdict "$scen"
}

# ---------- fixtures ----------
fixture_indexes() {
	sql -c "ALTER TABLE orders ADD PRIMARY KEY (id)" \
		-c "CREATE INDEX orders_store_id_placed_at_index ON orders USING btree (tenant_id, placed_at, deleted_at)" \
		-c "CREATE INDEX orders_items_gin_index ON orders USING gin (items jsonb_path_ops)" \
		-c "CREATE INDEX orders_fts ON orders USING sift (memo)"
}

# col_ddl TABLE: the DDL of the column index of a fixture table (the paths of the orders tables in the psql variable paths)
col_ddl() {
	local ddl
	case $1 in
		orders|orders_odd|orders_part)
			ddl="CREATE INDEX ${1}_col ON $1 USING $AM (id, tenant_id, customer_id, source, placed_at, country_code, lang, status, total, discount, deleted_at, attributes, metrics, items, notes) WITH (paths = :'paths')" ;;
		pf_fact|pf_fact_empty) ddl="CREATE INDEX ${1}_col ON $1 USING $AM (id, a, b, t, v, f)" ;;
		t_int) ddl="CREATE INDEX t_int_col ON t_int USING $AM (id, grp, i4, i8)" ;;
		t_num) ddl="CREATE INDEX t_num_col ON t_num USING $AM (id, grp, n2, n0, n6)" ;;
		t_nan) ddl="CREATE INDEX t_nan_col ON t_nan USING $AM (id, grp, n2, n6)" ;;
		t_float) ddl="CREATE INDEX t_float_col ON t_float USING $AM (id, grp, f4, f8)" ;;
		t_partial) ddl="CREATE INDEX t_partial_col ON t_partial USING $AM (id, grp, day, deleted_at, amount, tag) WHERE deleted_at IS NULL AND day >= '2026-01-08'" ;;
		t_partial_hidden) ddl="CREATE INDEX t_partial_hidden_col ON t_partial_hidden USING $AM (id, grp, amount, flag) WHERE status = 'open'" ;;
		t_dist) ddl="CREATE INDEX t_dist_col ON t_dist USING $AM (id, grp, v, w, x)" ;;
		t_wide) ddl="CREATE INDEX t_wide_col ON t_wide USING $AM (id, grp, qty, n38, n19, nimg, nneg, nhuge, m, iv)" ;;
		t_misc) ddl="CREATE INDEX t_misc_col ON t_misc USING $AM (id, grp, qty, t, e, u, b, ia, ta, na, r, tr, mr)" ;;
		t_net) ddl="CREATE INDEX t_net_col ON t_net USING $AM (id, grp, qty, ip, cd, mac, mac8, tz, b, vb)" ;;
		t_chars) ddl="CREATE INDEX t_chars_col ON t_chars USING $AM (id, grp, bp, b1, nm, nd)" ;;
		t_text) ddl="CREATE INDEX t_text_col ON t_text USING $AM (id, grp, t, vc)" ;;
		t_coal) ddl="CREATE INDEX t_coal_col ON t_coal USING $AM (id, grp, s2, i4, i8, d, ts, tz)" ;;
		t_jp) ddl="CREATE INDEX t_jp_col ON t_jp USING $AM (id, grp, doc, mdoc) WITH (paths = 'doc[]{s text, n int4, b bool}, mdoc[]{s text, n int4, b bool}')" ;;
		t_eo) ddl="CREATE INDEX t_eo_col ON t_eo USING $AM (id, grp, r4, r8, rf, doc) WITH (paths = 'doc[]{q int4, q8 int8, f float8}')" ;;
		t_rc) ddl="CREATE INDEX t_rc_col ON t_rc USING $AM (id, grp, doc) WITH (paths = 'doc.l[]{k text, v float8, n int4, ok bool}')" ;;
		t_vd) ddl="CREATE INDEX t_vd_col ON t_vd USING $AM (id, grp, doc) WITH (paths = 'doc.m.* float8, doc.k float8, doc.l[]{v float8}, doc.n[]{x float8}')" ;;
		t_work) ddl="CREATE INDEX t_load_col ON t_work USING $AM (id, dim_a_id, foreign_id, foreign_id_b, item_date, updated_at, deleted_at, country_code, mix, segment, metrics, tags_a, (coldiff.doc_norm(doc)), (coldiff.wl_txt(doc))) WITH (paths = 'metrics.* astext, tags_a[]{type text}, doc_norm.lang astext, doc_norm.flag_a astext, doc_norm.parts[]{category astext, val astext, dir_a astext, score float8}, wl_txt.parts[]{category astext, score astext}')" ;;
		t_tags) ddl="CREATE INDEX t_tags_col ON t_tags USING $AM (id, grp, tags) WITH (paths = 'tags[] text')" ;;
		t_part) ddl="CREATE INDEX t_part_col ON t_part USING $AM (id, grp, d, qty, amount, tag, doc, note) WITH (paths = 'doc->k int4, doc->s text', preagg = 'cube(grp: qty, amount; d)')" ;;
		t_part_ni) ddl="CREATE INDEX t_part_ni_a_col ON t_part_ni_a USING $AM (id, grp, d, qty)" ;;
		t_part_op) ddl="CREATE INDEX t_part_op_a_col ON t_part_op_a USING $AM (id, grp, d, qty, doc) WITH (paths = 'doc->k int4');
					   CREATE INDEX t_part_op_b_col ON t_part_op_b USING $AM (id, grp, d, qty, doc) WITH (paths = 'doc->k int8')" ;;
		t_inh) ddl="CREATE INDEX t_inh_a_col ON t_inh_a USING $AM (id, grp, d, qty); CREATE INDEX t_inh_b_col ON t_inh_b USING $AM (id, grp, d, qty)" ;;
	esac
	printf '%s\n' "$ddl"
}
# col_index TABLE: the column index of a fixture table; the first one decides whether the suite runs
col_index() { col_ddl "$1" | sql -v paths="$COL_PATHS"; }
# col_indexes TABLE...: the column indexes of the tables in one session; a table whose index fails is named with its error, its queries run plain against plain
col_indexes() {
	local t
	for t in "$@"; do printf '\\warn @@%s\n' "$t"; col_ddl "$t"; echo ";"; done | sql -v ON_ERROR_STOP=0 -v paths="$COL_PATHS" 2>&1 >/dev/null |
		awk '/^@@/ { t = substr($0, 3); next } /ERROR:/ && !(t in seen) { seen[t]; sub(/.*ERROR: */, ""); print t "\t" $0 }' |
		while IFS=$'\t' read -r t msg; do log "NOTE: no column index on $t, its queries run plain against plain: $msg"; done
}

# col_paths COLUMN: the entries of COL_PATHS for one jsonb column (a table declares them per column), split at the commas outside braces
col_paths() {
	awk -v col="$1" 'BEGIN { RS = "\n" } {
		depth = 0; ent = ""
		for (i = 1; i <= length($0); i++) {
			c = substr($0, i, 1)
			if (c == "{") depth++; else if (c == "}") depth--
			if (c == "," && depth == 0) { emit(); ent = ""; continue }
			ent = ent c
		}
		emit()
	}
	function emit(   name) {
		sub(/^ +/, "", ent); name = ent; sub(/[-.[].*/, "", name)
		if (name == col) out = out (out == "" ? "" : ", ") ent
	}
	END { print out }' <<<"$COL_PATHS"
}

# fixture_tables: the fixture tables rewritten into sift_table (the partitioned families keep heap partitions with a sift_col index, and t_work its heap with a sift_col index for its expression leaves, which a table does not declare: SiftAgg reads a partitioned table through the indexes of its partitions), the table the queries run on, with the paths of COL_PATHS declared for their jsonb columns and written by the rewrite
fixture_tables() {
	local t c spec
	for t in orders orders_odd pf_fact pf_fact_empty t_int t_float t_num t_nan t_text t_chars t_coal t_dist t_wide t_jp t_eo t_misc t_net t_tags; do
		sql -c "ALTER TABLE $t SET ACCESS METHOD sift_table" || return 1
		case $t in orders*) set -- attributes metrics items notes ;; t_jp) set -- doc mdoc ;; t_eo) set -- doc ;; t_tags) set -- tags ;; *) continue ;; esac
		for c in "$@"; do
			case $t in t_jp) spec="${c}[]{s text, n int4, b bool}" ;; t_eo) spec="doc[]{q int4, q8 int8, f float8}" ;; t_tags) spec="tags[] text" ;; *) spec=$(col_paths $c) ;; esac
			[[ -z $spec ]] || printf '%s\n' "SELECT sift.table_set_paths('$t', '$c', :'spec')" | sql -v spec="$spec" >/dev/null || return 1
		done
		sql -c "VACUUM FULL $t" || return 1
	done
	AM=sift_col col_indexes orders_part t_part t_part_ni t_part_op t_inh t_work t_rc t_vd t_partial t_partial_hidden
}

fixture_col_indexes() {
	local err
	if ! err=$(col_index orders 2>&1); then skip "CREATE INDEX USING $AM failed: ${err#*ERROR:  }"; return 1; fi
	col_indexes pf_fact pf_fact_empty t_int t_float t_num t_nan t_text t_chars t_coal t_dist t_wide t_jp t_eo t_rc t_vd t_work t_misc t_net t_tags t_partial t_partial_hidden orders_odd orders_part t_part t_part_ni t_part_op t_inh
}

# fast_files FILES...: the fixtures of --fast, one per shape and table of its FROM clause (the first in name order that runs the scenarios, else the first)
fast_files() {
	awk 'function emit(  k) { k = shape SUBSEP tbl; if (name != "" && (!(k in pick) || (scen && !hot[k]))) { pick[k] = name; hot[k] = scen } }
		FNR == 1 { emit(); name = FILENAME; shape = ""; tbl = "?"; scen = 0 }
		/^-- shape:/ { shape = $3 }
		/^-- scenario: yes/ { scen = 1 }
		!/^--/ && tbl == "?" && match(tolower($0), /from +[a-z_0-9]+/) { tbl = substr(tolower($0), RSTART + 5, RLENGTH - 5); sub(/^ +/, "", tbl) }
		END { emit(); for (k in pick) print pick[k] }' "$@" | sort
}

# fixture_files: the fixtures of --corpus and --slice, and of them the ones of --fast
fixture_files() {
	local all fx
	mapfile -t fx < <(all_fixtures)
	mapfile -t all < <(files "${fx[@]}")
	(( ${#all[@]} )) || return 0
	if [[ -n $FAST ]]; then fast_files "${all[@]}"; else printf '%s\n' "${all[@]}"; fi
}

# duplicates: a fixture runs for nothing when another has its statement (unquoted whitespace aside) and its execution tags;
# parses headers and marked --@ sections like coldiff.header() in test/col/run.sql (shape and title comments are ignored)
duplicates() {
	local fx
	mapfile -t fx < <(all_fixtures)
	(( ${#fx[@]} )) || return 0
	awk 'BEGIN {
			nscalar = split("args error expect expect_f1 isolation key name prepare runs scenario sets tol wrap", sorder, " ")
			for (i = 1; i <= nscalar; i++) is_scalar[sorder[i]] = 1
		}
		function norm_sql(s,   n, i, c, prev, out, sp, rest, dtag, pos, depth) {
			gsub(/^[ \t\n;]+|[ \t\n;]+$/, "", s)
			n = length(s); out = ""; sp = 0; i = 1
			while (i <= n) {
				c = substr(s, i, 1)
				if (c == " " || c == "\t" || c == "\n" || c == "\r") { sp = 1; i++; continue }
				if (sp && out != "" && substr(out, length(out), 1) != "\n") out = out " "
				sp = 0
				prev = (i > 1) ? substr(s, i - 1, 1) : ""
				if (c == "-" && substr(s, i + 1, 1) == "-") {
					pos = index(substr(s, i), "\n")
					if (pos == 0) { out = out substr(s, i); break }
					out = out substr(s, i, pos); i += pos; continue
				}
				if (c == "/" && substr(s, i + 1, 1) == "*") {
					out = out "/*"; i += 2; depth = 1
					while (i <= n && depth > 0) {
						if (substr(s, i, 2) == "/*") { out = out "/*"; i += 2; depth++ }
						else if (substr(s, i, 2) == "*/") { out = out "*/"; i += 2; depth-- }
						else { out = out substr(s, i, 1); i++ }
					}
					continue
				}
				if ((c == "E" || c == "e") && substr(s, i + 1, 1) == "\047" && prev !~ /^[A-Za-z0-9_$]$/) {
					out = out c "\047"; i += 2
					while (i <= n) {
						c = substr(s, i, 1); out = out c; i++
						if (c == "\\" && i <= n) { out = out substr(s, i, 1); i++ }
						else if (c == "\047") {
							if (substr(s, i, 1) == "\047") { out = out "\047"; i++ } else break
						}
					}
					continue
				}
				if (c == "\047") {
					out = out "\047"; i++
					while (i <= n) {
						c = substr(s, i, 1); out = out c; i++
						if (c == "\047") {
							if (substr(s, i, 1) == "\047") { out = out "\047"; i++ } else break
						}
					}
					continue
				}
				if (c == "\"") {
					out = out "\""; i++
					while (i <= n) {
						c = substr(s, i, 1); out = out c; i++
						if (c == "\"") {
							if (substr(s, i, 1) == "\"") { out = out "\""; i++ } else break
						}
					}
					continue
				}
				if (c == "$" && prev !~ /^[A-Za-z0-9_]$/) {
					rest = substr(s, i)
					if (match(rest, /^\$([A-Za-z_][A-Za-z0-9_]*)?\$/)) {
						dtag = substr(rest, 1, RLENGTH)
						pos = index(substr(rest, RLENGTH + 1), dtag)
						if (pos > 0) {
							out = out substr(rest, 1, RLENGTH + pos + RLENGTH - 1)
							i += RLENGTH + pos + RLENGTH - 1
							continue
						}
					}
				}
				out = out c; i++
			}
			return out
		}
		function flush(   i, k) {
			if (name == "") return
			k = ""
			for (i = 1; i <= nscalar; i++) {
				if (sorder[i] in scalar) k = k sorder[i] "=" scalar[sorder[i]] "\034"
			}
			for (i = 1; i <= nguc; i++) k = k "guc[" i "]=" gucs[i] "\034"
			for (i = 1; i <= nreq; i++) k = k "requires[" i "]=" reqs[i] "\034"
			k = k "body=" norm_sql(raw_body)
			names[k] = names[k] " " name; count[k]++
		}
		FNR == 1 {
			flush()
			name = FILENAME; sub(/.*test\/col\/fixtures\//, "", name)
			inhead = 1; marked = 0; sect = ""; raw_body = ""; has_body = 0
			delete scalar; nguc = 0; nreq = 0
		}
		/^--@ / {
			sect = substr($0, 5); gsub(/^[ \t]+|[ \t]+$/, "", sect)
			inhead = 0; marked = 1; next
		}
		inhead && /^--/ {
			if (match($0, /^--[ \t]*[A-Za-z0-9_]+:/)) {
				t = substr($0, 3, RLENGTH - 3); sub(/^[ \t]+/, "", t)
				v = substr($0, RLENGTH + 1); gsub(/^[ \t]+|[ \t]+$/, "", v)
				if (t == "guc") gucs[++nguc] = v
				else if (t == "requires") reqs[++nreq] = v
				else if (t in is_scalar) scalar[t] = v
			}
			next
		}
		{
			inhead = 0
			if (!marked || sect == "pg") {
				raw_body = has_body ? (raw_body "\n" $0) : $0
				has_body = 1
			}
		}
		END { flush(); for (k in count) if (count[k] > 1) { n++; print "duplicates:" names[k] } exit n > 0 }' "${fx[@]}"
}

# sound WHEN: sift.check finds no problem in the fixture indexes and tables
sound() {
	[[ -n $SIFTCHECK ]] || return 0
	local found
	found=$(sql -c "SELECT string_agg(r::text, E'\n') FROM sift.check() r")
	[[ -z $found ]] || { FAILED=1; log "FAIL sift.check after $1:"; printf '%s\n' "$found" >&2; }
}

scenario_files() { (( $# )) || return 0; grep -l '^-- scenario: yes' "$@" || true; }

# wait_for FILE: until a script of this harness announces itself (60 s)
wait_for() { local i; for (( i = 0; i < 600; i++ )); do [[ -e $1 ]] && return 0; sleep 0.1; done; log "FAIL: timeout waiting for $1"; FAILED=1; return 1; }

# --fail-fast: a stage that failed ends the run after its own report (the stages after it only repeat the same failure on more states of the heap)
stop_early() { [[ -n $FAILFAST ]] && (( FAILED )) && { log "fail fast: the next stages are not run"; return 0; }; return 1; }

# the scenarios: DML into the heap states that the column index must still answer for, each compared on the scenario subset
scenarios() {
	local list=$SCENARIOS names f turn=0
	[[ $list != none ]] || return 0
	mapfile -t names < <(scenario_files "$@")
	want() { [[ $list == all || ,$list, == *,$1,* ]]; }
	named() { [[ ,$list, == *,$1,* ]]; }
	# slice: SLICED is the slice of the scenario queries this scenario runs (--scenario-slices; all of them by default)
	slice() { local i; SLICED=(); for i in "${!names[@]}"; do (( i % SLICES == turn % SLICES )) && SLICED+=("${names[i]}"); done; turn=$((turn + 1)); }
	if named dml; then
		log "scenario dml: 20% new orders, indexed updates, hard and soft deletes, no VACUUM"
		sql -c "SELECT coldiff.sc_insert(0.2)" -c "SELECT coldiff.sc_update_indexed(0.03)" -c "SELECT coldiff.sc_delete(0.03)" >/dev/null
		slice; check scenario-dml "${SLICED[@]}"; sound dml; stop_early && return 0
	fi
	if want insert; then log "scenario insert: 20% new orders, no VACUUM"; sql -c "SELECT coldiff.sc_insert(0.2)" >/dev/null; slice; check scenario-insert "${SLICED[@]}"; stop_early && return 0; fi
	if want update; then log "scenario update: indexed columns and jsonb"; sql -c "SELECT coldiff.sc_update_indexed(0.03)" >/dev/null; slice; check scenario-update "${SLICED[@]}"; stop_early && return 0; fi
	if want delete; then log "scenario delete: hard and soft deletes"; sql -c "SELECT coldiff.sc_delete(0.03)" >/dev/null; slice; check scenario-delete "${SLICED[@]}"; stop_early && return 0; fi
	if want abort; then
		log "scenario abort: rolled-back insert, update and delete"
		sql >/dev/null <<-'SQL'
			BEGIN; SELECT coldiff.sc_insert(0.1); SELECT coldiff.sc_update_indexed(0.05); SELECT coldiff.sc_delete(0.05); ROLLBACK;
		SQL
		slice; check scenario-abort "${SLICED[@]}"; stop_early && return 0
	fi
	stop_early && return 0
	if want vacuum; then log "scenario vacuum"; sql -c "VACUUM (ANALYZE) orders" -c "VACUUM (ANALYZE) t_part"; slice; check scenario-vacuum "${SLICED[@]}"; sound vacuum; fi
	stop_early && return 0
	if want hot && [[ -z $TBL ]]; then
		sql -c "SELECT coldiff.sc_hot(0.05)" >/dev/null
		log "scenario hot: HOT updates of columns no index holds: $(sql -c "SELECT n_tup_hot_upd FROM pg_stat_user_tables WHERE relname = 'orders'")"
		slice; check scenario-hot "${SLICED[@]}"
	fi
	stop_early && return 0
	if want recycle && [[ -z $TBL ]]; then
		sql -c "DROP TABLE IF EXISTS coldiff_gone" -c "CREATE TABLE coldiff_gone AS SELECT ctid AS tid, id FROM orders WHERE coldiff.sample(id, 906, 0.05)" \
			-c "DELETE FROM orders WHERE id IN (SELECT id FROM coldiff_gone)" -c "DELETE FROM t_part WHERE id IN (SELECT id FROM coldiff_gone)" \
			-c "VACUUM (TRUNCATE off) orders" -c "VACUUM (TRUNCATE off) t_part" -c "SELECT coldiff.sc_insert(0.06)" >/dev/null
		log "scenario recycle: new orders on recycled TIDs: $(sql -c "SELECT count(*) FROM orders WHERE ctid = ANY (ARRAY(SELECT tid FROM coldiff_gone))")"
		slice; check scenario-recycle "${SLICED[@]}"
	fi
	stop_early && return 0
	if want held || named held-lite; then slice; scenario_held "${SLICED[@]}"; fi
	stop_early && return 0
	if want maint && [[ -n ${AM:-} ]]; then slice; scenario_maint "${SLICED[@]}"; fi
}

# a writer with an uncommitted insert, update and delete next to the corpus (read committed, then repeatable read), and a repeatable
# read snapshot taken before a writer commits
scenario_held() {
	local hold=$OUT/hold.psql hp
	log "scenario held: uncommitted writer"
	rm -f "$OUT"/hold.open "$OUT"/hold.release
	cat >"$hold" <<-SQL
		BEGIN;
		SELECT coldiff.sc_insert(0.1); SELECT coldiff.sc_update_indexed(0.05); SELECT coldiff.sc_delete(0.05);
		\\! touch '$OUT/hold.open'
		\\! while [ ! -e '$OUT/hold.release' ]; do sleep 0.1; done
		ROLLBACK;
	SQL
	sql -f "$hold" >/dev/null & hp=$!
	if wait_for "$OUT/hold.open"; then
		check scenario-held-uncommitted "$@"
		[[ $SCENARIOS == *held-lite* ]] || HELD=1 check scenario-held-uncommitted-rr "$@"
	fi
	touch "$OUT/hold.release"; wait "$hp" || FAILED=1
	log "scenario held: snapshot, then a writer commits"
	rm -f "$OUT"/snap.taken "$OUT"/snap.go
	HELD=1 SNAP_SYNC=1 check scenario-held-snapshot "$@" & hp=$!
	if wait_for "$OUT/snap.taken"; then sql -c "SELECT coldiff.sc_insert(0.1)" -c "SELECT coldiff.sc_update_indexed(0.05)" -c "SELECT coldiff.sc_delete(0.05)" >/dev/null; fi
	touch "$OUT/snap.go"; wait "$hp" || FAILED=1
	[[ $SCENARIOS == *held-lite* ]] || check scenario-held-after "$@"
}

# maintenance of the index: REINDEX, promote, merge; of a table: sift.maintain, VACUUM, VACUUM FULL
scenario_maint() {
	log "scenario maint: $([[ -n $TBL ]] && echo 'maintain, VACUUM, VACUUM FULL' || echo 'REINDEX, promote, merge')"
	if [[ -n $TBL ]]; then
		sql -c "SELECT sift.maintain('orders')" >/dev/null; check scenario-maintain "$@"
		sql -c "VACUUM orders"; check scenario-vacuum-2 "$@"
		sql -c "VACUUM FULL orders"; check scenario-vacuum-full "$@"
		return
	fi
	sql -c "REINDEX INDEX orders_col" -c "REINDEX TABLE t_part"; check scenario-reindex "$@"
	sql -c "SELECT sift.promote('orders_col')" >/dev/null; check scenario-promote "$@"
	sql -c "SELECT sift.merge('orders_col', true)" >/dev/null; check scenario-merge "$@"
}

fixtures_suite() {
	local fl
	log "fixtures: $FIXROWS orders (seed $SEED)"
	fresh_db "${DB_PREFIX}_$([[ -n $TBL ]] && echo tbl || echo fix)"
	[[ -n $NOINDEX ]] || resolve_am || return 0
	sql -v n="$FIXROWS" -v seed="$SEED" -f "$REPO/test/col/fixture.sql" >/dev/null
	fixture_indexes
	if [[ -n $TBL ]]; then fixture_tables || return 0; elif [[ -z $NOINDEX ]]; then fixture_col_indexes || return 0; fi
	sql -c "VACUUM (FREEZE, ANALYZE)" >/dev/null
	mapfile -t fl < <(fixture_files)
	(( ${#fl[@]} )) || { log "fixtures: no query matches --corpus"; return 0; }
	REPORT_FULL=full check fixtures "${fl[@]}"
	stop_early && return 0
	[[ -n $BENCH ]] || scenarios "${fl[@]}"
}

# ---------- analytics ----------
analytics_suite() {
	local fl col
	if [[ -n $TBL ]]; then skip "analytics: the corpus builds a column index, not a sift_table"; return 0; fi
	if [[ ! -f $ANALYTICS_DIR/gen.sql ]]; then skip "analytics: no data directory $ANALYTICS_DIR (SIFT_ANALYTICS_DIR)"; return 0; fi
	log "analytics: $ROWS orders in $STORES tenants ($ANALYTICS_DIR)"
	fresh_db "${DB_PREFIX}_ana"
	[[ -n $NOINDEX ]] || resolve_am || return 0
	sql -1 -v n="$ROWS" -v tenants="$STORES" -v order_by= -f "$ANALYTICS_DIR/schema.sql" -f "$ANALYTICS_DIR/gen.sql" >/dev/null
	sql -f "$ANALYTICS_DIR/sets.sql" -f "$ANALYTICS_DIR/indexes.sql" >/dev/null
	if [[ -z $NOINDEX ]]; then
		col=${COL_INDEX:-$REPO/test/col/index.sql}
		if ! err=$(sed "s/USING sift_col\b/USING $AM/" "$col" | grep -v '^--' | sql -f - 2>&1); then skip "analytics: CREATE INDEX USING $AM failed: ${err#*ERROR:  }"; return 0; fi
	fi
	sql -c "VACUUM (FREEZE, ANALYZE)" >/dev/null
	# shellcheck disable=SC2206
	mapfile -t fl < <(files $QUERIES)
	(( ${#fl[@]} )) || { log "analytics: no query matches"; return 0; }
	REPORT_FULL=full check analytics "${fl[@]}"
}

# ---------- self-test ----------
# plain against plain must pass, every mutation of the "on" results that a bug could cause must fail, the one inside the tolerance pass
selftest() {
	local kind want got applied files fl fx
	# plain against plain: one variant is all the harness needs to compare and to mutate (the others repeat the same plan)
	NOINDEX=1 SCENARIOS=none VARIANT_ARRAY='{on}'
	log "selftest: $FIXROWS orders, plain against plain"
	fresh_db "${DB_PREFIX}_fix"
	sql -v n="$FIXROWS" -v seed="$SEED" -f "$REPO/test/col/fixture.sql" >/dev/null
	fixture_indexes
	sql -c "VACUUM (FREEZE, ANALYZE)" >/dev/null
	mapfile -t fx < <(all_fixtures)
	mapfile -t fl < <(files "${fx[@]}" | grep -E '/fixtures/(jsonb/metrics/summary|jsonb/items/category_counts|series/month|topn/store_rank|flat/(count_sum_minmax|group_source|scalar_paths)|trap/(float8_nan_inf|sum_int4_wide|text_collation)|nulls/empty_global)\.sql$')
	for kind in none int float float-tiny text null rows dup order type cols; do
		MUTATE=; [[ $kind == none ]] || MUTATE=$kind
		want=FAIL; [[ $kind == none || $kind == float-tiny ]] && want=PASS
		run_corpus "selftest-$kind" "${fl[@]}"
		got=PASS; (( $(failures "selftest-$kind") == 0 )) || got=FAIL
		applied=$(sql -v scen="selftest-$kind" <<-'SQL'
			SELECT count(*) FROM coldiff.results WHERE scenario = :'scen' AND detail LIKE '%[mutated:%'
		SQL
		)
		if [[ $kind != none ]] && (( applied == 0 )); then printf 'selftest %-10s FAIL: the mutation applied to no result\n' "$kind"; FAILED=1; continue; fi
		if [[ $got == "$want" ]]; then printf 'selftest %-10s ok: %s as expected (%s results mutated)\n' "$kind" "$got" "$applied"
		else printf 'selftest %-10s FAIL: %s, expected %s (%s results mutated)\n' "$kind" "$got" "$want" "$applied"; FAILED=1; fi
	done
	[[ -z ${VERBOSE:-} ]] || table -c "SELECT scenario, name, variant, left(detail, 100) FROM coldiff.results WHERE NOT ok ORDER BY id LIMIT 20"
}

if [[ -n $DUPLICATES ]]; then duplicates; exit; fi
if [[ -n $LIST ]]; then fixture_files | while IFS= read -r f; do fixture_name "$f"; echo "$FXNAME.sql"; done; exit 0; fi
if [[ -n $SELFTEST ]]; then selftest; exit $FAILED; fi
[[ $SUITE == analytics ]] || fixtures_suite
[[ $SUITE == fixtures ]] || { stop_early && exit $FAILED; analytics_suite; }
exit $FAILED
