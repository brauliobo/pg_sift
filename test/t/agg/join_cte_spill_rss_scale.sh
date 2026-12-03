#!/usr/bin/env bash
# tap: pooled
# Production-readiness TAP regression test (Pillars 1, 2 & 4, Format 2.0):
# Composable SiftBatch Grace Hash-Join + CTE pipeline 2-point scale-law
# (N = 32,768 vs 4N = 131,072 rows, work_mem = '1MB', hash_mem_multiplier = 1)
# on BOTH sift_col (facts + dims) and sift_table (facts_tbl + dims):
#   1. Direct Sift Hash Join:
#      SELECT d.cls, count(*), sum(f.amount) FROM ... f JOIN dims d ON d.id = f.entity_id GROUP BY d.cls
#   2. Composable CTE pipeline:
#      WITH filtered AS (SELECT entity_id, amount FROM ... WHERE amount >= 10.00)
#      SELECT d.cls, count(*), sum(w.amount) FROM filtered w JOIN dims d ON d.id = w.entity_id GROUP BY d.cls
# Asserts for every (engine, pipeline) pair:
#   - EXPLAIN (ANALYZE, FORMAT JSON) uses Sift Hash Join with "Spill Bytes" > 0
#     and linear spill scaling spill_4n <= spill_n * 4.5
#   - True during-execution peak RSS via sift._test_rss_peak_start()/stop()
#     + sift._test_mem_highwater: peak_4n <= peak_n * 1.5 + 8MB
#   - 0 leaked pg_ls_tmpdir() temp files after execution
#   - 0 EXCEPT ALL diff vs PG SeqScan (sift.enable_agg = off)
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 18
node_init jrs 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0"
node_start jrs || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock jrs)" -p "$(port jrs)" -U postgres -d "$(node_db jrs)" "$@"
}

sql jrs "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

NO_RSS=0
RSS_SKIP_REASON=""
if [[ ! -r /proc/self/status ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="no /proc/self/status on this platform"
elif [[ $(sql jrs "SHOW debug_assertions") == on ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="debug_assertions = on"
elif [[ -n ${SIFT_PRELOAD:-} ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="sanitizer preload active"
fi

JOIN_SETTINGS="SET work_mem = '1MB';
SET hash_mem_multiplier = 1;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;"

load_scale() {
	local nrows=$1
	psql_fresh <<-SQL >/dev/null || bail "fixture load nrows=$nrows failed"
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		DROP TABLE IF EXISTS facts, facts_tbl, dims CASCADE;
		CREATE TABLE dims (
			id bigint NOT NULL,
			cls int NOT NULL
		) WITH (autovacuum_enabled = false);
		INSERT INTO dims
		SELECT g * 64::bigint, (g % 7)::int
		FROM generate_series(1, $nrows) g;

		CREATE TABLE facts (
			id bigint NOT NULL,
			entity_id bigint NOT NULL,
			amount numeric(10,2) NOT NULL
		) WITH (autovacuum_enabled = false);
		INSERT INTO facts
		SELECT g::bigint, g * 64::bigint, ((g % 29500) / 100.0)::numeric(10,2)
		FROM generate_series(1, $nrows) g;
		CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, amount);

		CREATE TABLE facts_tbl (
			id bigint NOT NULL,
			entity_id bigint NOT NULL,
			amount numeric(10,2) NOT NULL
		) USING sift_table WITH (autovacuum_enabled = false);
		INSERT INTO facts_tbl SELECT id, entity_id, amount FROM facts;

		VACUUM (FREEZE, ANALYZE) dims, facts, facts_tbl;
	SQL
}

query_for() {
	local tbl=$1 pipe=$2
	if [[ $pipe == direct ]]; then
		echo "SELECT d.cls, count(*) AS cnt, sum(f.amount) AS total FROM $tbl f JOIN (SELECT id, cls FROM dims OFFSET 0) d ON d.id = f.entity_id GROUP BY d.cls"
	else
		echo "WITH filtered AS (SELECT entity_id, amount FROM $tbl WHERE amount >= 10.00) SELECT d.cls, count(*) AS cnt, sum(w.amount) AS total FROM filtered w JOIN (SELECT id, cls FROM dims OFFSET 0) d ON d.id = w.entity_id GROUP BY d.cls"
	fi
}

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }

measure_explain() {
	local q=$1
	psql_fresh <<-SQL | sed -n 's/^EXP|//p' | tail -n 1
		$JOIN_SETTINGS
		CREATE TEMP TABLE _exp_obs (val text);
		DO \$\$
		DECLARE
			j jsonb;
			has_hj bool;
			spill_b bigint;
			peak_m bigint;
			tmp bigint;
		BEGIN
			EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || \$q\$$q\$q\$ INTO j;
			has_hj := jsonb_path_exists(j, '\$.**."Custom Plan Provider" ? (@ == "Sift Hash Join")');
			spill_b := coalesce((jsonb_path_query_first(j, '\$.**."Spill Bytes"') #>> '{}')::bigint, 0);
			peak_m := coalesce((jsonb_path_query_first(j, '\$.**."Peak Memory"') #>> '{}')::bigint, 0);
			SELECT count(*) INTO tmp FROM pg_ls_tmpdir();
			INSERT INTO _exp_obs VALUES (has_hj || '|' || spill_b || '|' || peak_m || '|' || tmp);
		END \$\$;
		SELECT 'EXP|' || val FROM _exp_obs;
	SQL
}

measure_rss() {
	local q=$1
	psql_fresh <<-SQL
		$JOIN_SETTINGS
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
	local q=$1
	psql_fresh <<-SQL | sed -n 's/^PAR|//p' | tail -n 1
		BEGIN;
		$JOIN_SETTINGS
		CREATE TEMP TABLE _got ON COMMIT DROP AS $q;
		SELECT count(*) AS tmp_after_sift FROM pg_ls_tmpdir() \gset
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;
		CREATE TEMP TABLE _want ON COMMIT DROP AS $q;
		SET LOCAL work_mem = '32MB';
		SELECT 'PAR|'
		     || ((SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _want) a)
		       + (SELECT count(*) FROM (SELECT * FROM _want EXCEPT ALL SELECT * FROM _got) b))
		     || '|' || (SELECT count(*) FROM _got)
		     || '|' || :tmp_after_sift;
		COMMIT;
	SQL
}

declare -A HAS_N SPILL_N PMEM_N ETMP_N BASE_N PEAK_N EXACT_N RTMP_N PAR_N
declare -A HAS_4N SPILL_4N PMEM_4N ETMP_4N BASE_4N PEAK_4N EXACT_4N RTMP_4N PAR_4N

CASES=("facts:direct" "facts:cte" "facts_tbl:direct" "facts_tbl:cte")

run_scale() {
	local tag=$1 nrows=$2 c tbl pipe q exp rss par
	load_scale "$nrows"
	for c in "${CASES[@]}"; do
		tbl=${c%%:*}
		pipe=${c#*:}
		q=$(query_for "$tbl" "$pipe")
		exp=$(measure_explain "$q") || bail "explain failed for $c at $tag"
		rss=$(measure_rss "$q") || bail "rss measure failed for $c at $tag"
		par=$(parity_except_all "$q") || bail "parity failed for $c at $tag"
		if [[ $tag == 1x ]]; then
			IFS='|' read -r HAS_N[$c] SPILL_N[$c] PMEM_N[$c] ETMP_N[$c] <<<"$exp"
			BASE_N[$c]=$(parse_val BASE_RSS "$rss")
			PEAK_N[$c]=$(parse_val PEAK_RSS "$rss")
			EXACT_N[$c]=$(parse_val EXACT "$rss")
			RTMP_N[$c]=$(parse_val TMPDIR "$rss")
			PAR_N[$c]=$par
		else
			IFS='|' read -r HAS_4N[$c] SPILL_4N[$c] PMEM_4N[$c] ETMP_4N[$c] <<<"$exp"
			BASE_4N[$c]=$(parse_val BASE_RSS "$rss")
			PEAK_4N[$c]=$(parse_val PEAK_RSS "$rss")
			EXACT_4N[$c]=$(parse_val EXACT "$rss")
			RTMP_4N[$c]=$(parse_val TMPDIR "$rss")
			PAR_4N[$c]=$par
		fi
	done
}

run_scale 1x 32768
run_scale 4x 131072

for c in "${CASES[@]}"; do
	tbl=${c%%:*}
	pipe=${c#*:}
	engine=$([[ $tbl == facts ]] && echo sift_col || echo sift_table)
	label="$engine/$pipe"
	IFS='|' read -r diff1 rows1 ptmp1 <<<"${PAR_N[$c]}"
	IFS='|' read -r diff4 rows4 ptmp4 <<<"${PAR_4N[$c]}"
	s1=${SPILL_N[$c]:-0}
	s4=${SPILL_4N[$c]:-0}
	p1=${PEAK_N[$c]:-0}
	p4=${PEAK_4N[$c]:-0}
	diag "$label: 1x(hj=${HAS_N[$c]} spill=${s1}B pmem=${PMEM_N[$c]}B rss=${BASE_N[$c]}->${p1}kB exact=${EXACT_N[$c]}B tmp=${ETMP_N[$c]}/${RTMP_N[$c]}/${ptmp1} diff=$diff1 rows=$rows1) 4x(hj=${HAS_4N[$c]} spill=${s4}B pmem=${PMEM_4N[$c]}B rss=${BASE_4N[$c]}->${p4}kB exact=${EXACT_4N[$c]}B tmp=${ETMP_4N[$c]}/${RTMP_4N[$c]}/${ptmp4} diff=$diff4 rows=$rows4)"

	check "$label: Sift Hash Join spills linearly across 4x jump (1x=${s1}B, 4x=${s4}B, 4x <= 4.5*1x, peak_mem=${PMEM_N[$c]}/${PMEM_4N[$c]}B)" \
		test "${HAS_N[$c]}" = "true" -a "${HAS_4N[$c]}" = "true" \
		  -a "$s1" -gt 0 -a "$s4" -gt 0 \
		  -a $((s4 * 10)) -le $((s1 * 45)) \
		  -a "${PMEM_N[$c]:-0}" -gt 0 -a "${PMEM_N[$c]:-99999999}" -le 1048576 \
		  -a "${PMEM_4N[$c]:-0}" -gt 0 -a "${PMEM_4N[$c]:-99999999}" -le 1048576

	if (( NO_RSS )); then
		skip 1 "$label: during-execution peak RSS scale skipped ($RSS_SKIP_REASON)"
	else
		# peak_4n <= peak_n * 1.5 + 8MB (8192 kB), and exact mem_highwater bounded
		check "$label: peak RSS bounded across 4x jump (peak_4n=${p4}kB <= peak_n=${p1}kB * 1.5 + 8MB, exact=${EXACT_N[$c]}/${EXACT_4N[$c]}B)" \
			test "$p1" -gt 0 -a "$p4" -gt 0 -a $((p4 * 10)) -le $((p1 * 15 + 81920)) \
			  -a "${EXACT_4N[$c]:-0}" -le $((${EXACT_N[$c]:-0} * 2 + 8388608))
	fi

	check "$label: 0 leaked pg_ls_tmpdir() files across all runs" \
		test "${ETMP_N[$c]:-9}" -eq 0 -a "${RTMP_N[$c]:-9}" -eq 0 -a "${ptmp1:-9}" -eq 0 \
		  -a "${ETMP_4N[$c]:-9}" -eq 0 -a "${RTMP_4N[$c]:-9}" -eq 0 -a "${ptmp4:-9}" -eq 0

	check "$label: 0 EXCEPT ALL diff vs PG SeqScan at N and 4N (diff=$diff1/$diff4, rows=$rows1/$rows4)" \
		test "${diff1:-9}" = "0" -a "${diff4:-9}" = "0" -a "${rows1:-0}" -eq 7 -a "${rows4:-0}" -eq 7
done

sql jrs "DROP TABLE facts, facts_tbl, dims" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log jrs) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
check "total runtime within fast budget (elapsed=${SECONDS}s)" test "$SECONDS" -lt 20

finish
