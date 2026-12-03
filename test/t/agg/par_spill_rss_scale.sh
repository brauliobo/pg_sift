#!/usr/bin/env bash
# tap: pooled
# Production-readiness TAP regression test (Pillars 1 & 4, Format 2.0):
# Parallel high-cardinality GROUP BY (composite INT+TEXT keys) & COUNT(DISTINCT)
# with ~1% NULLs on BOTH sift_col (facts) and sift_table (facts_tbl):
#   - 2-point scale-law: N = 25,000 vs 4N = 100,000 rows under tight
#     work_mem = '512kB', hash_mem_multiplier = 1,
#     max_parallel_workers_per_gather = 2, max_parallel_workers = 8:
#       Q1: SELECT entity_id, dim_code, count(*), sum(metric_i) FROM <tbl> GROUP BY entity_id, dim_code
#       Q2: SELECT entity_id, count(DISTINCT val_id), sum(metric_i) FROM <tbl> GROUP BY entity_id
#     Asserts:
#       * Parallel Sift Aggregate (Workers Launched >= 2, Repartition groups by hash,
#         64 Hash Partitions) with genuine spill at both N and 4N (Temp Written Blocks > 0
#         and DEBUG1 radix partitions spilled > 0) and 0 serial bounce
#         (Replayed After Threading = 0)
#       * True during-execution peak RSS via sift._test_rss_peak_start()/stop() in fresh
#         backends: O(1)/sub-linear 4N vs N delta (<= 1.6x or <= 8 B/row slope)
#       * 0 leftover pg_ls_tmpdir() files across all runs
#       * Exact EXCEPT ALL differential parity vs PG SeqScan (sift.enable_agg = off)
#   - Compute-thread zero-bounce gate at 4N = 100,000 on both engines for Q1 & Q2:
#       >= 2 compute threads, Folded By Threads >= 16, Replayed After Threading = 0,
#       0 EXCEPT ALL diffs vs PG SeqScan.
#   - sift.check('facts_idx', true) = 0, sift.check('facts_tbl', true) = 0, 0 log crashes.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 23
node_init psr 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=2048'"
node_start psr || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock psr)" -p "$(port psr)" -U postgres -d "$(node_db psr)" "$@"
}

sql psr "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

NO_RSS=0
RSS_SKIP_REASON=""
if [[ ! -r /proc/self/status ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="no /proc/self/status on this platform"
elif [[ $(sql psr "SHOW debug_assertions") == on ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="debug_assertions = on"
elif [[ -n ${SIFT_PRELOAD:-} ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="sanitizer preload active"
fi

PAR_SPILL_SETTINGS="SET work_mem = '512kB';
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

THREAD_SETTINGS="SET work_mem = '128MB';
SET hash_mem_multiplier = 1;
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 10000000;
SET parallel_tuple_cost = 10000000;
SET jit = off;
SET sift.gpu = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;"

load_scale() {
	local nrows=$1 half=$((nrows / 2))
	psql_fresh <<-SQL >/dev/null || bail "fixture load nrows=$nrows failed"
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		SET sift.test_limits = 'f2_granule_rows=2048';
		DROP TABLE IF EXISTS facts, facts_tbl CASCADE;

		CREATE TABLE facts (
			id int4 NOT NULL,
			entity_id int4,
			dim_code text COLLATE "C",
			val_id int4,
			metric_i int4
		) WITH (autovacuum_enabled = false);

		INSERT INTO facts
		SELECT
			i,
			CASE WHEN i % 100 = 0 THEN NULL
			     WHEN i % 5000 = 1 THEN 999999
			     ELSE (i - 1) % $half END,
			CASE WHEN i % 100 = 7 THEN NULL
			     WHEN i % 5000 = 1 THEN 'all_null'
			     ELSE 'dim_' || lpad(((i - 1) % $half)::text, 6, '0') || '_' || ((i % 3) / 2)::text END,
			CASE WHEN i % 5000 = 1 OR i % 100 = 13 THEN NULL
			     WHEN i % 5 = 0 THEN (i - 1) % $half
			     ELSE (i * 17) % 100000 END,
			CASE WHEN i % 5000 = 1 OR i % 100 = 23 THEN NULL
			     ELSE ((i * 29) % 1000) - 500 END
		FROM generate_series(1, $nrows) i;

		CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, dim_code, val_id, metric_i);

		CREATE TABLE facts_tbl (
			id int4 NOT NULL,
			entity_id int4,
			dim_code text COLLATE "C",
			val_id int4,
			metric_i int4
		) USING sift_table WITH (autovacuum_enabled = false);

		INSERT INTO facts_tbl SELECT id, entity_id, dim_code, val_id, metric_i FROM facts;

		VACUUM (FREEZE, ANALYZE) facts, facts_tbl;
	SQL
}

query_for() {
	local tbl=$1 kind=$2
	if [[ $kind == q1 ]]; then
		echo "SELECT entity_id, dim_code, count(*) AS cnt, sum(metric_i) AS total FROM $tbl GROUP BY entity_id, dim_code"
	else
		echo "SELECT entity_id, count(DISTINCT val_id) AS d_val, sum(metric_i) AS total FROM $tbl GROUP BY entity_id"
	fi
}

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }

measure_explain() {
	local q=$1 raw exp_line spilled_parts
	raw=$(psql_fresh 2>&1 <<-SQL
		$PAR_SPILL_SETTINGS
		SET client_min_messages = debug1;
		CREATE TEMP TABLE _exp_obs (val text);
		DO \$\$
		DECLARE
			j jsonb;
			is_agg bool;
			workers bigint;
			strat text;
			parts bigint;
			temp_w bigint;
			replayed bigint;
			tmp bigint;
		BEGIN
			EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || \$q\$$q\$q\$ INTO j;
			is_agg := jsonb_path_exists(j, '\$.**."Custom Plan Provider" ? (@ == "Sift Aggregate")');
			workers := coalesce((jsonb_path_query_first(j, '\$.**."Workers Launched"') #>> '{}')::bigint, 0);
			strat := coalesce(jsonb_path_query_first(j, '\$.**."Parallel Strategy"') #>> '{}', '');
			parts := coalesce((jsonb_path_query_first(j, '\$.**."Hash Partitions"') #>> '{}')::bigint, 0);
			temp_w := coalesce((j #>> '{0,Plan,Temp Written Blocks}')::bigint, 0);
			replayed := coalesce((jsonb_path_query_first(j, '\$.**."Replayed After Threading"') #>> '{}')::bigint, 0);
			SELECT count(*) INTO tmp FROM pg_ls_tmpdir();
			INSERT INTO _exp_obs VALUES (
				is_agg || '|' || workers || '|' || strat || '|' || parts || '|' || temp_w || '|' || replayed || '|' || tmp
			);
		END \$\$;
		SET client_min_messages = warning;
		SELECT 'EXP|' || val FROM _exp_obs;
	SQL
	) || return 1
	exp_line=$(parse_val EXP "$raw")
	spilled_parts=$(awk '/sift agg radix: [0-9]+ of [0-9]+ radix partitions spilled/ {
		for (i = 1; i <= NF; i++) if ($i == "of") { n = $(i-1) + 0; if (n > max) max = n; break }
	} END { print max + 0 }' <<<"$raw")
	echo "${exp_line}|${spilled_parts}"
}

measure_rss() {
	local q=$1
	psql_fresh <<-SQL
		$PAR_SPILL_SETTINGS
		SELECT sift._test_thp_disable();
		SELECT sift._test_malloc_stats(true) IS NOT NULL;
		SELECT sift._test_rss_peak_stop() IS NOT NULL;
		SELECT 'BASE|' || sift._test_rss_peak_start();
		\o /dev/null
		$q;
		\o
		SELECT 'PEAK|' || sift._test_rss_peak_stop();
		SELECT 'TMP|' || count(*) FROM pg_ls_tmpdir();
	SQL
}

parity_except_all() {
	local q=$1
	psql_fresh <<-SQL | sed -n 's/^PAR|//p' | tail -n 1
		BEGIN;
		$PAR_SPILL_SETTINGS
		CREATE TEMP TABLE _got ON COMMIT DROP AS $q;
		SELECT count(*) AS tmp_after_sift FROM pg_ls_tmpdir() \gset
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;
		SET LOCAL work_mem = '32MB';
		CREATE TEMP TABLE _want ON COMMIT DROP AS $q;
		SELECT 'PAR|'
		     || ((SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _want) a)
		       + (SELECT count(*) FROM (SELECT * FROM _want EXCEPT ALL SELECT * FROM _got) b))
		     || '|' || (SELECT count(*) FROM _got)
		     || '|' || :tmp_after_sift;
		COMMIT;
	SQL
}

check_compute_threads() {
	local label=$1 q=$2 raw folded_line grans threads replayed_dbg exp_line ex_folded ex_replayed diff_cnt
	raw=$(psql_fresh 2>&1 <<-SQL
		$THREAD_SETTINGS
		SET client_min_messages = debug1;
		CREATE TEMP TABLE _ct_obs (val text);
		DO \$\$
		DECLARE
			j jsonb;
			ex_f bigint;
			ex_r bigint;
		BEGIN
			EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || \$q\$$q\$q\$ INTO j;
			ex_f := coalesce((jsonb_path_query_first(j, '\$.**."Folded By Threads"') #>> '{}')::bigint, 0);
			ex_r := coalesce((jsonb_path_query_first(j, '\$.**."Replayed After Threading"') #>> '{}')::bigint, 0);
			INSERT INTO _ct_obs VALUES (ex_f || '|' || ex_r);
		END \$\$;
		SET client_min_messages = warning;
		SELECT 'CT|' || val FROM _ct_obs;
	SQL
	) || { out=$raw; not_ok "$label: compute-thread explain failed"; return 1; }

	folded_line=$(awk '/sift agg: [0-9]+ granules on [0-9]+ threads, folded by the threads/ { line = $0 } END { print line }' <<<"$raw")
	grans=$(awk '{ for (i = 1; i <= NF; i++) if ($i == "granules") { print $(i-1); exit } }' <<<"$folded_line")
	threads=$(awk '{ for (i = 1; i <= NF; i++) if ($i == "threads,") { print $(i-1); exit } }' <<<"$folded_line")
	replayed_dbg=$(awk '/replayed by the scan/ { n++ } END { print n + 0 }' <<<"$raw")
	exp_line=$(parse_val CT "$raw")
	IFS='|' read -r ex_folded ex_replayed <<<"$exp_line"

	diff_cnt=$(psql_fresh <<-SQL | sed -n 's/^CTPAR|//p' | tail -n 1
		BEGIN;
		$THREAD_SETTINGS
		CREATE TEMP TABLE _got ON COMMIT DROP AS $q;
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;
		CREATE TEMP TABLE _want ON COMMIT DROP AS $q;
		SELECT 'CTPAR|' || ((SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _want) a)
		                  + (SELECT count(*) FROM (SELECT * FROM _want EXCEPT ALL SELECT * FROM _got) b));
		COMMIT;
	SQL
	) || { out="parity failed"; not_ok "$label: compute-thread parity failed"; return 1; }

	diag "$label (compute threads 4N): grans=${grans:-0} threads=${threads:-0} ex_folded=${ex_folded:-0} ex_replayed=${ex_replayed:-0} replayed_dbg=${replayed_dbg:-0} diff=${diff_cnt:-err}"
	out="grans=${grans:-0} threads=${threads:-0} ex_folded=${ex_folded:-0} ex_replayed=${ex_replayed:-0} replayed_dbg=${replayed_dbg:-0} diff=${diff_cnt:-err}"
	check "$label: compute threads >=2, folded >=16, 0 serial bounce, 0 EXCEPT ALL diffs at 4N" \
		test "${grans:-0}" -ge 16 -a "${threads:-0}" -ge 2 -a "${replayed_dbg:-1}" -eq 0 \
		  -a "${ex_folded:-0}" -ge 16 -a "${ex_replayed:-1}" -eq 0 -a "${diff_cnt:-9}" = "0"
}

declare -A AGG_N WRK_N STRAT_N PARTS_N TW_N REP_N ETMP_N SP_N BASE_N PEAK_N RTMP_N PAR_N
declare -A AGG_4N WRK_4N STRAT_4N PARTS_4N TW_4N REP_4N ETMP_4N SP_4N BASE_4N PEAK_4N RTMP_4N PAR_4N

CASES=("facts:q1" "facts:q2" "facts_tbl:q1" "facts_tbl:q2")

run_scale() {
	local tag=$1 nrows=$2 c tbl kind q exp rss par
	load_scale "$nrows"
	for c in "${CASES[@]}"; do
		tbl=${c%%:*}
		kind=${c#*:}
		q=$(query_for "$tbl" "$kind")
		exp=$(measure_explain "$q") || bail "explain failed for $c at $tag"
		rss=$(measure_rss "$q") || bail "rss measure failed for $c at $tag"
		par=$(parity_except_all "$q") || bail "parity failed for $c at $tag"
		if [[ $tag == 1x ]]; then
			IFS='|' read -r AGG_N[$c] WRK_N[$c] STRAT_N[$c] PARTS_N[$c] TW_N[$c] REP_N[$c] ETMP_N[$c] SP_N[$c] <<<"$exp"
			BASE_N[$c]=$(parse_val BASE "$rss")
			PEAK_N[$c]=$(parse_val PEAK "$rss")
			RTMP_N[$c]=$(parse_val TMP "$rss")
			PAR_N[$c]=$par
		else
			IFS='|' read -r AGG_4N[$c] WRK_4N[$c] STRAT_4N[$c] PARTS_4N[$c] TW_4N[$c] REP_4N[$c] ETMP_4N[$c] SP_4N[$c] <<<"$exp"
			BASE_4N[$c]=$(parse_val BASE "$rss")
			PEAK_4N[$c]=$(parse_val PEAK "$rss")
			RTMP_4N[$c]=$(parse_val TMP "$rss")
			PAR_4N[$c]=$par
		fi
	done
}

run_scale 1x 25000
run_scale 4x 100000

for c in "${CASES[@]}"; do
	tbl=${c%%:*}
	kind=${c#*:}
	engine=$([[ $tbl == facts ]] && echo sift_col || echo sift_table)
	qname=$([[ $kind == q1 ]] && echo "composite_group_by" || echo "count_distinct")
	label="$engine/$qname"

	IFS='|' read -r diff1 rows1 ptmp1 <<<"${PAR_N[$c]}"
	IFS='|' read -r diff4 rows4 ptmp4 <<<"${PAR_4N[$c]}"

	b1=${BASE_N[$c]:-0} k1=${PEAK_N[$c]:-0} d1=$((k1 - b1))
	b4=${BASE_4N[$c]:-0} k4=${PEAK_4N[$c]:-0} d4=$((k4 - b4))
	growth=$((d4 - d1))

	diag "$label: 1x(agg=${AGG_N[$c]} wrk=${WRK_N[$c]} strat=${STRAT_N[$c]} parts=${PARTS_N[$c]} spill_parts=${SP_N[$c]} tmp_w=${TW_N[$c]} replayed=${REP_N[$c]} rss=${b1}->${k1}kB(d=${d1}kB) tmp=${ETMP_N[$c]}/${RTMP_N[$c]}/${ptmp1} diff=$diff1 rows=$rows1)"
	diag "$label: 4x(agg=${AGG_4N[$c]} wrk=${WRK_4N[$c]} strat=${STRAT_4N[$c]} parts=${PARTS_4N[$c]} spill_parts=${SP_4N[$c]} tmp_w=${TW_4N[$c]} replayed=${REP_4N[$c]} rss=${b4}->${k4}kB(d=${d4}kB) growth=${growth}kB tmp=${ETMP_4N[$c]}/${RTMP_4N[$c]}/${ptmp4} diff=$diff4 rows=$rows4)"

	out="1x: agg=${AGG_N[$c]} wrk=${WRK_N[$c]} strat=${STRAT_N[$c]} parts=${PARTS_N[$c]} sp=${SP_N[$c]} tw=${TW_N[$c]} rep=${REP_N[$c]}; 4x: agg=${AGG_4N[$c]} wrk=${WRK_4N[$c]} strat=${STRAT_4N[$c]} parts=${PARTS_4N[$c]} sp=${SP_4N[$c]} tw=${TW_4N[$c]} rep=${REP_4N[$c]}"
	check "$label: parallel Sift Aggregate (>=2 workers, radix spill >0 at N & 4N, 0 serial bounce)" \
		test "${AGG_N[$c]}" = "true" -a "${AGG_4N[$c]}" = "true" \
		  -a "${WRK_N[$c]:-0}" -ge 2 -a "${WRK_4N[$c]:-0}" -ge 2 \
		  -a "${STRAT_N[$c]}" = "Repartition groups by hash" \
		  -a "${STRAT_4N[$c]}" = "Repartition groups by hash" \
		  -a "${PARTS_N[$c]:-0}" -eq 64 -a "${PARTS_4N[$c]:-0}" -eq 64 \
		  -a "${TW_N[$c]:-0}" -gt 0 -a "${TW_4N[$c]:-0}" -gt 0 \
		  -a "${SP_N[$c]:-0}" -gt 0 -a "${SP_4N[$c]:-0}" -gt 0 \
		  -a "${REP_N[$c]:-1}" -eq 0 -a "${REP_4N[$c]:-1}" -eq 0

	if (( NO_RSS )); then
		skip 1 "$label: peak RSS scale check skipped ($RSS_SKIP_REASON)"
	else
		# O(1) / sub-linear scale-law across +75,000 rows:
		# delta_4n <= delta_n * 1.6 OR (delta_4n - delta_n) <= 585 kB (<= 8 B/row),
		# and hard O(1) ceiling growth <= 1536 kB.
		out="1x base=${b1}kB peak=${k1}kB delta=${d1}kB; 4x base=${b4}kB peak=${k4}kB delta=${d4}kB; growth=${growth}kB"
		check "$label: 4N vs N peak RSS delta O(1)/sub-linear (d1=${d1}kB d4=${d4}kB growth=${growth}kB <= 1.6x or <= 8 B/row)" \
			test "$k1" -gt 0 -a "$k4" -gt 0 -a "$growth" -le 1536 \
			  -a \( $((d4 * 10)) -le $((d1 * 16)) -o "$growth" -le 585 \)
	fi

	out="1x tmp=${ETMP_N[$c]}/${RTMP_N[$c]}/${ptmp1}; 4x tmp=${ETMP_4N[$c]}/${RTMP_4N[$c]}/${ptmp4}"
	check "$label: 0 leftover pg_ls_tmpdir() files across all N and 4N runs" \
		test "${ETMP_N[$c]:-9}" -eq 0 -a "${RTMP_N[$c]:-9}" -eq 0 -a "${ptmp1:-9}" -eq 0 \
		  -a "${ETMP_4N[$c]:-9}" -eq 0 -a "${RTMP_4N[$c]:-9}" -eq 0 -a "${ptmp4:-9}" -eq 0

	out="1x diff=$diff1 rows=$rows1; 4x diff=$diff4 rows=$rows4"
	check "$label: exact EXCEPT ALL parity vs PG SeqScan at N and 4N (diff=$diff1/$diff4, rows=$rows1/$rows4)" \
		test "${diff1:-9}" = "0" -a "${diff4:-9}" = "0" \
		  -a "${rows1:-0}" -ge 10000 -a "${rows4:-0}" -ge 40000
done

# At 4N = 100,000 (currently loaded), also verify single-process internal compute-thread
# zero-bounce on both engines for both Q1 and Q2.
for c in "${CASES[@]}"; do
	tbl=${c%%:*}
	kind=${c#*:}
	engine=$([[ $tbl == facts ]] && echo sift_col || echo sift_table)
	qname=$([[ $kind == q1 ]] && echo "composite_group_by" || echo "count_distinct")
	q=$(query_for "$tbl" "$kind")
	check_compute_threads "$engine/$qname" "$q"
done

chk_idx=$(sql psr "SELECT count(*) FROM sift.check('facts_idx', true)")
chk_tbl=$(sql psr "SELECT count(*) FROM sift.check('facts_tbl', true)")
out="facts_idx=$chk_idx facts_tbl=$chk_tbl"
check "sift.check('facts_idx', true) = 0 and sift.check('facts_tbl', true) = 0 ($chk_idx/$chk_tbl)" \
	test "${chk_idx:-9}" = "0" -a "${chk_tbl:-9}" = "0"

sql psr "DROP TABLE facts, facts_tbl" >/dev/null || bail "cleanup failed"

traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log psr) || true)
out="traps=$traps"
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0

out="elapsed=${SECONDS}s"
check "total runtime within fast budget (elapsed=${SECONDS}s)" test "$SECONDS" -lt 20

finish
