#!/usr/bin/env bash
# tap: pooled
# Production-readiness TAP regression gate (Pillars 1, 2, 4 & 5, Format 2.1):
#   1. Parallel Hash Join DSM-overflow + bounded parallel Grace spill 2-point RSS scale
#      (N = 20,000 vs 4N = 80,000, max_parallel_workers_per_gather = 2, work_mem = '512kB')
#      across INNER, LEFT, SEMI, ANTI and mid-build DSM overflow fallback on BOTH
#      Format 2.1 sift_col (facts) and sift_table (facts_tbl).
#   2. Parallel Hash Join mid-build error / barrier wakeup safety (SJPAR_ABORTED /
#      jpar_guard_exit): divide-by-zero in build-side expression aborts cleanly with
#      0 barrier hang, 0 leaked temp files, and clean subsequent parallel join parity.
#   3. Format 2.1 SiftBlockSort + T-Digest band-fallback spill 2-point RSS scale
#      (N = 20,000 vs 4N = 80,000, work_mem = '512kB') over heavy-tailed, tie-heavy,
#      1%-NULL distributions on BOTH sift_col and sift_table: Sift Aggregate (0 PG Sort),
#      bounded peak RSS across 4x, 0 leaked temp files, 0 EXCEPT ALL diffs vs PG SeqScan.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 27
node_init pjbs 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers = 8
max_parallel_workers_per_gather = 2"
node_start pjbs || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock pjbs)" -p "$(port pjbs)" -U postgres -d "$(node_db pjbs)" "$@"
}

sql pjbs "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

NO_RSS=0
RSS_SKIP_REASON=""
if [[ ! -r /proc/self/status ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="no /proc/self/status on this platform"
elif [[ $(sql pjbs "SHOW debug_assertions") == on ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="debug_assertions = on"
elif [[ -n ${SIFT_PRELOAD:-} ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="sanitizer preload active"
fi

PAR_JOIN_SETTINGS="SET work_mem = '512kB';
SET hash_mem_multiplier = 1;
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET jit = off;
SET sift.gpu = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;"

BSORT_SETTINGS="SET work_mem = '512kB';
SET hash_mem_multiplier = 1;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.gpu = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;"

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }

load_scale() {
	local nrows=$1
	psql_fresh <<-SQL >/dev/null || bail "fixture load nrows=$nrows failed"
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		DROP TABLE IF EXISTS facts, facts_tbl, dims, entity_groups CASCADE;

		CREATE TABLE dims (
			id bigint NOT NULL,
			cls int NOT NULL,
			tag text NOT NULL
		) WITH (autovacuum_enabled = false);
		INSERT INTO dims
		SELECT
			g * 4::bigint,
			(g % 11)::int,
			repeat('d', 40) || g::text
		FROM generate_series(1, $nrows) g;

		-- Stale-stats small-estimate build table that overflows DSM buf_cap mid-build
		CREATE TABLE entity_groups (
			id bigint NOT NULL,
			grp int NOT NULL,
			pad text NOT NULL
		) WITH (autovacuum_enabled = false);
		INSERT INTO entity_groups
		SELECT g * 4::bigint, (g % 7)::int, repeat('g', 80) || g::text
		FROM generate_series(1, 32) g;
		ANALYZE entity_groups;
		INSERT INTO entity_groups
		SELECT g * 4::bigint, (g % 7)::int, repeat('g', 80) || g::text
		FROM generate_series(33, 6000) g;

		CREATE TABLE facts (
			id bigint NOT NULL,
			entity_id bigint NOT NULL,
			grp_id int NOT NULL,
			metric_i int NOT NULL,
			metric_f float8
		) WITH (autovacuum_enabled = false);
		INSERT INTO facts
		SELECT
			g::bigint,
			CASE WHEN g % 5 = 0 THEN (g * 4 + 1)::bigint ELSE (g * 4)::bigint END,
			(g % 24)::int,
			((g * 31) % 1000)::int,
			CASE
				WHEN g % 100 = 0 THEN NULL
				WHEN g % 3 = 0 THEN ((g % 7) * 10.0)::float8
				WHEN g % 19 = 0 THEN (1000.0 + ((g * 97) % 100000)::float8 * 1.5)::float8
				ELSE ((g * 13) % 500)::float8 / 3.0
			END
		FROM generate_series(1, $nrows) g;
		CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, grp_id, metric_i, metric_f);

		CREATE TABLE facts_tbl (
			id bigint NOT NULL,
			entity_id bigint NOT NULL,
			grp_id int NOT NULL,
			metric_i int NOT NULL,
			metric_f float8
		) USING sift_table WITH (autovacuum_enabled = false);
		INSERT INTO facts_tbl SELECT id, entity_id, grp_id, metric_i, metric_f FROM facts;

		VACUUM (FREEZE, ANALYZE) dims, facts, facts_tbl;
	SQL
}

join_query() {
	local tbl=$1 mode=$2
	case $mode in
		inner)
			echo "SELECT d.cls, count(*) AS cnt, sum(f.metric_i) AS s FROM $tbl f JOIN (SELECT id, cls, tag FROM dims OFFSET 0) d ON d.id = f.entity_id GROUP BY d.cls"
			;;
		left)
			echo "SELECT coalesce(d.cls, -1) AS cls, count(*) AS cnt, sum(f.metric_i) AS s FROM $tbl f LEFT JOIN (SELECT id, cls, tag FROM dims OFFSET 0) d ON d.id = f.entity_id GROUP BY 1"
			;;
		semi)
			echo "SELECT f.grp_id, count(*) AS cnt, sum(f.metric_i) AS s FROM $tbl f WHERE EXISTS (SELECT 1 FROM (SELECT id FROM dims OFFSET 0) d WHERE d.id = f.entity_id) GROUP BY f.grp_id"
			;;
		anti)
			echo "SELECT f.grp_id, count(*) AS cnt, sum(f.metric_i) AS s FROM $tbl f WHERE NOT EXISTS (SELECT 1 FROM (SELECT id FROM dims OFFSET 0) d WHERE d.id = f.entity_id) GROUP BY f.grp_id"
			;;
		overflow)
			echo "SELECT e.grp, count(*) AS cnt, sum(f.metric_i) AS s FROM $tbl f JOIN (SELECT id, grp, pad FROM entity_groups OFFSET 0) e ON e.id = f.entity_id GROUP BY e.grp"
			;;
	esac
}

bsort_query() {
	local tbl=$1
	echo "SELECT grp_id, count(*) AS n, percentile_cont(ARRAY[0.5, 0.95, 0.99]) WITHIN GROUP (ORDER BY metric_f) AS pc_arr, percentile_disc(0.9) WITHIN GROUP (ORDER BY metric_f) AS pd90, percentile_cont(0.95) WITHIN GROUP (ORDER BY metric_f) AS pc95 FROM $tbl GROUP BY grp_id"
}

measure_join_explain() {
	local q=$1
	psql_fresh <<-SQL | sed -n 's/^JEXP|//p' | tail -n 1
		$PAR_JOIN_SETTINGS
		CREATE TEMP TABLE _jexp (val text);
		DO \$\$
		DECLARE
			j jsonb;
			has_hj bool;
			workers bigint;
			spill_b bigint;
			peak_m bigint;
			tmp bigint;
		BEGIN
			EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || \$q\$$q\$q\$ INTO j;
			has_hj := jsonb_path_exists(j, '\$.**."Custom Plan Provider" ? (@ == "Sift Hash Join")');
			workers := coalesce((jsonb_path_query_first(j, '\$.**."Workers Launched"') #>> '{}')::bigint, 0);
			spill_b := coalesce((jsonb_path_query_first(j, '\$.**."Spill Bytes"') #>> '{}')::bigint, 0);
			peak_m := coalesce((jsonb_path_query_first(j, '\$.**."Peak Memory"') #>> '{}')::bigint, 0);
			SELECT count(*) INTO tmp FROM pg_ls_tmpdir();
			INSERT INTO _jexp VALUES (has_hj || '|' || workers || '|' || spill_b || '|' || peak_m || '|' || tmp);
		END \$\$;
		SELECT 'JEXP|' || val FROM _jexp;
	SQL
}

measure_bsort_explain() {
	local q=$1
	psql_fresh <<-SQL | sed -n 's/^BEXP|//p' | tail -n 1
		$BSORT_SETTINGS
		CREATE TEMP TABLE _bexp (val text);
		DO \$\$
		DECLARE
			j jsonb;
			has_agg bool;
			has_pg_sort bool;
			tmp bigint;
		BEGIN
			EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || \$q\$$q\$q\$ INTO j;
			has_agg := jsonb_path_exists(j, '\$.**."Custom Plan Provider" ? (@ == "Sift Aggregate")');
			has_pg_sort := jsonb_path_exists(j, '\$.**."Node Type" ? (@ == "Sort")');
			SELECT count(*) INTO tmp FROM pg_ls_tmpdir();
			INSERT INTO _bexp VALUES (has_agg || '|' || has_pg_sort || '|' || tmp);
		END \$\$;
		SELECT 'BEXP|' || val FROM _bexp;
	SQL
}

measure_rss() {
	local settings=$1 q=$2
	psql_fresh <<-SQL
		$settings
		SELECT sift._test_thp_disable();
		SELECT count(*) FROM sift._test_mem_highwater(true);
		SELECT 'BASE_RSS|' || sift._test_rss_peak_start();
		\o /dev/null
		$q;
		\o
		SELECT 'PEAK_RSS|' || sift._test_rss_peak_stop();
		SELECT 'EXACT|' || coalesce(max(peak), 0) FROM sift._test_mem_highwater(false);
		SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
	SQL
}

parity_except_all() {
	local settings=$1 q=$2
	psql_fresh <<-SQL | sed -n 's/^PAR|//p' | tail -n 1
		BEGIN;
		$settings
		CREATE TEMP TABLE _got ON COMMIT DROP AS $q;
		SELECT count(*) AS tmp_after FROM pg_ls_tmpdir() \gset
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;
		SET LOCAL max_parallel_workers_per_gather = 0;
		SET LOCAL work_mem = '32MB';
		CREATE TEMP TABLE _want ON COMMIT DROP AS $q;
		SELECT 'PAR|'
		     || ((SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _want) a)
		       + (SELECT count(*) FROM (SELECT * FROM _want EXCEPT ALL SELECT * FROM _got) b))
		     || '|' || (SELECT count(*) FROM _got)
		     || '|' || :tmp_after;
		COMMIT;
	SQL
}

rss_bound_ok() {
	local p1=$1 p4=$2 tmp=$3
	[[ $tmp == 0 ]] && awk "BEGIN { exit !($p4 <= $p1 * 1.5 + 8192) }"
}

# ---- Scale 1: N = 20,000 ----
load_scale 20000

for tbl in facts facts_tbl; do
	q=$(join_query "$tbl" inner)
	exp=$(measure_join_explain "$q")
	IFS='|' read -r has_hj workers spill_b peak_m tmp <<<"$exp"
	diag "par_join 20k $tbl: hj=$has_hj workers=$workers spill=${spill_b}B peak_m=${peak_m}B tmp=$tmp"
	check "1: par_join 20k ($tbl) uses parallel Sift Hash Join with spill (w=$workers spill=${spill_b}B tmp=$tmp)" \
		test "$has_hj" = true -a "$workers" -ge 1 -a "$spill_b" -gt 0 -a "$tmp" = 0

	rss=$(measure_rss "$PAR_JOIN_SETTINGS" "$q")
	base=$(parse_val BASE_RSS "$rss"); peak=$(parse_val PEAK_RSS "$rss"); exact=$(parse_val EXACT "$rss"); rtmp=$(parse_val TMPDIR "$rss")
	diag "par_join 20k $tbl rss: base=${base}kB peak=${peak}kB exact=${exact}B tmp=$rtmp"
	eval "JPEAK_20K_${tbl}=$peak"

	bq=$(bsort_query "$tbl")
	bexp=$(measure_bsort_explain "$bq")
	IFS='|' read -r has_agg has_sort btmp <<<"$bexp"
	diag "bsort/tdigest 20k $tbl: agg=$has_agg pg_sort=$has_sort tmp=$btmp"
	check "3: bsort/tdigest 20k ($tbl) uses Sift Aggregate with 0 PG Sort and 0 tmp ($bexp)" \
		test "$has_agg" = true -a "$has_sort" = false -a "$btmp" = 0

	brss=$(measure_rss "$BSORT_SETTINGS" "$bq")
	bbase=$(parse_val BASE_RSS "$brss"); bpeak=$(parse_val PEAK_RSS "$brss"); bexact=$(parse_val EXACT "$brss"); brtmp=$(parse_val TMPDIR "$brss")
	diag "bsort/tdigest 20k $tbl rss: base=${bbase}kB peak=${bpeak}kB exact=${bexact}B tmp=$brtmp"
	eval "BPEAK_20K_${tbl}=$bpeak"
done

# ---- Scale 2: 4N = 80,000 ----
load_scale 80000

for tbl in facts facts_tbl; do
	q=$(join_query "$tbl" inner)
	exp=$(measure_join_explain "$q")
	IFS='|' read -r has_hj workers spill_b peak_m tmp <<<"$exp"
	diag "par_join 80k $tbl: hj=$has_hj workers=$workers spill=${spill_b}B peak_m=${peak_m}B tmp=$tmp"
	check "1: par_join 80k ($tbl) uses parallel Sift Hash Join with spill (w=$workers spill=${spill_b}B tmp=$tmp)" \
		test "$has_hj" = true -a "$workers" -ge 1 -a "$spill_b" -gt 0 -a "$tmp" = 0

	rss=$(measure_rss "$PAR_JOIN_SETTINGS" "$q")
	base=$(parse_val BASE_RSS "$rss"); peak=$(parse_val PEAK_RSS "$rss"); exact=$(parse_val EXACT "$rss"); rtmp=$(parse_val TMPDIR "$rss")
	eval "p20=\$JPEAK_20K_${tbl}"
	diag "par_join 80k $tbl rss: 20k=${p20}kB 80k=${peak}kB base=${base}kB exact=${exact}B tmp=$rtmp"
	if (( NO_RSS )); then
		skip 1 "1: par_join RSS 4x bound ($tbl): $RSS_SKIP_REASON"
	else
		check "1: par_join ($tbl) peak RSS bounded 4x (${peak}kB <= ${p20}kB * 1.5 + 8192kB, tmp=$rtmp)" \
			rss_bound_ok "$p20" "$peak" "$rtmp"
	fi

	# Parity across INNER, LEFT, SEMI, ANTI + mid-build DSM overflow fallback
	for mode in inner left semi anti overflow; do
		mq=$(join_query "$tbl" "$mode")
		par=$(parity_except_all "$PAR_JOIN_SETTINGS" "$mq")
		IFS='|' read -r diff rows ptmp <<<"$par"
		diag "par_join 80k $tbl $mode parity: diff=$diff rows=$rows tmp=$ptmp"
		check "1: par_join 80k ($tbl $mode) 0 EXCEPT ALL diffs vs PG SeqScan (rows=$rows tmp=$ptmp)" \
			test "$diff" = 0 -a "$rows" -gt 0 -a "$ptmp" = 0
	done

	bq=$(bsort_query "$tbl")
	bexp=$(measure_bsort_explain "$bq")
	IFS='|' read -r has_agg has_sort btmp <<<"$bexp"
	diag "bsort/tdigest 80k $tbl: agg=$has_agg pg_sort=$has_sort tmp=$btmp"
	check "3: bsort/tdigest 80k ($tbl) uses Sift Aggregate with 0 PG Sort and 0 tmp ($bexp)" \
		test "$has_agg" = true -a "$has_sort" = false -a "$btmp" = 0

	brss=$(measure_rss "$BSORT_SETTINGS" "$bq")
	bbase=$(parse_val BASE_RSS "$brss"); bpeak=$(parse_val PEAK_RSS "$brss"); bexact=$(parse_val EXACT "$brss"); brtmp=$(parse_val TMPDIR "$brss")
	eval "bp20=\$BPEAK_20K_${tbl}"
	diag "bsort/tdigest 80k $tbl rss: 20k=${bp20}kB 80k=${bpeak}kB base=${bbase}kB exact=${bexact}B tmp=$brtmp"
	if (( NO_RSS )); then
		skip 1 "3: bsort/tdigest RSS 4x bound ($tbl): $RSS_SKIP_REASON"
	else
		check "3: bsort/tdigest ($tbl) peak RSS bounded 4x (${bpeak}kB <= ${bp20}kB * 1.5 + 8192kB, tmp=$brtmp)" \
			rss_bound_ok "$bp20" "$bpeak" "$brtmp"
	fi

	bpar=$(parity_except_all "$BSORT_SETTINGS" "$bq")
	IFS='|' read -r bdiff brows bptmp <<<"$bpar"
	diag "bsort/tdigest 80k $tbl parity: diff=$bdiff rows=$brows tmp=$bptmp"
	check "3: bsort/tdigest 80k ($tbl) 0 EXCEPT ALL diffs vs PG SeqScan (rows=$brows tmp=$bptmp)" \
		test "$bdiff" = 0 -a "$brows" -eq 24 -a "$bptmp" = 0
done

# Confirm mid-build DSM overflow fallback path also ran under parallel Sift Hash Join
ov_exp=$(measure_join_explain "$(join_query facts_tbl overflow)")
IFS='|' read -r ov_hj ov_w ov_spill ov_peak ov_tmp <<<"$ov_exp"
diag "par_join 80k facts_tbl overflow: hj=$ov_hj workers=$ov_w spill=${ov_spill}B peak_m=${ov_peak}B tmp=$ov_tmp"
check "1: par_join mid-build DSM overflow uses parallel Sift Hash Join with spill (w=$ov_w spill=${ov_spill}B tmp=$ov_tmp)" \
	test "$ov_hj" = true -a "$ov_w" -ge 1 -a "$ov_spill" -gt 0 -a "$ov_tmp" = 0

# ---- Part 2: Parallel Hash Join mid-build error / barrier wakeup safety (SJPAR_ABORTED) ----
err_out=$(psql_fresh <<-SQL 2>&1
	$PAR_JOIN_SETTINGS
	SELECT d.cls, count(*), sum(d.boom)
	FROM facts_tbl f
	JOIN (
		SELECT id, cls, (100 / CASE WHEN id = 20000 THEN 0 ELSE 1 END) AS boom
		FROM dims OFFSET 0
	) d ON d.id = f.entity_id
	GROUP BY d.cls;
SQL
) || true
err_tmp=$(psql_fresh -c "SELECT count(*) FROM pg_ls_tmpdir()")
diag "par_join mid-build error: tmp=$err_tmp out=$(head -n 2 <<<"$err_out")"
err_expected() {
	[[ $1 == *'division by zero'* || $1 == *'parallel hash join build aborted'* ]]
}
check "2: par_join mid-build build-side error aborts cleanly without barrier hang (0 leaked tmp=$err_tmp)" \
	eval '[[ $err_tmp == 0 ]] && err_expected "$err_out"'

post_par=$(parity_except_all "$PAR_JOIN_SETTINGS" "$(join_query facts_tbl inner)")
IFS='|' read -r pdiff prows ptmp <<<"$post_par"
check "2: subsequent par_join after mid-build error returns exact 0-diff parity (rows=$prows tmp=$ptmp)" \
	test "$pdiff" = 0 -a "$prows" -gt 0 -a "$ptmp" = 0

finish
