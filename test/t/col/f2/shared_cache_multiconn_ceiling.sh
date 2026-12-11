#!/usr/bin/env bash
# Production-readiness TAP regression test (Pillars 1, 2 & 5):
# Multi-connection shared vs private cache RAM ceiling and invalidation under concurrent load
# on BOTH sift_col (facts) and sift_table (facts_tbl), Format 2.0:
#   1. Dedicated cluster with shared_preload_libraries='pg_sift', sift.shared_cache_kb=16384,
#      sift.backend_cache_kb=2048, sift.test_create_format1=off.
#   2. 10 concurrent sessions running GROUP BY + LIKE analytical queries on facts & facts_tbl:
#      0 errors, exact parity vs PG SeqScan, shared_memory_pools() used_bytes <= limit_bytes,
#      each session's 'sift cache%' <= 2.5 * backend_cache_kb, bounded per-session peak RSS delta.
#   3. Concurrent TRUNCATE + re-INSERT + sift.maintain() against active readers:
#      0 errors and exact post-TRUNCATE counts & parity.
#   4. DROP TABLE facts, facts_tbl: shared_memory_pools() returns to baseline (0 leaked SHM bytes)
#      and sift._test_col_dict_pinned() == '0|0'.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

SHARED_KB=16384
BACKEND_KB=2048
CACHE_CEIL_KB=$((BACKEND_KB * 5 / 2))
RSS_DELTA_CEIL_KB=16384
CONNS=10

plan 12
node_init shm 0 "shared_preload_libraries = 'pg_sift'
sift.shared_cache_kb = $SHARED_KB
sift.backend_cache_kb = $BACKEND_KB
sift.test_create_format1 = off
sift.async_maintenance = off
autovacuum = off
max_parallel_workers_per_gather = 0"
node_start shm || bail "start failed"
D=$(dir shm)

sql shm "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

NO_RSS=0
RSS_SKIP_REASON=""
if [[ ! -r /proc/self/status ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="no /proc/self/status on this platform"
elif [[ $(sql shm "SHOW debug_assertions") == on ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="debug_assertions = on"
elif [[ -n ${SIFT_PRELOAD:-} ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="sanitizer preload active"
fi

psql_sess() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock shm)" -p "$(port shm)" -U postgres -d "$(node_db shm)" "$@"
}

# Capture baseline SHM pool usage before creating tables.
base_pools=$(sql shm "SELECT string_agg(pool || '=' || used_bytes || '/' || limit_bytes, ', ' ORDER BY pool) FROM sift.shared_memory_pools()")
diag "baseline SHM pools: $base_pools"

# Neutral OLAP fixtures: 20,000 rows, ~2,000 distinct string dictionary values.
sql shm \
	"CREATE TABLE facts (
		id int NOT NULL,
		entity_id int NOT NULL,
		event_date date NOT NULL,
		dim_code text NOT NULL,
		metric int NOT NULL
	) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts
	 SELECT g,
	        g % 100,
	        date '2025-01-01' + (g % 90),
	        'code_' || lpad((g % 2000)::text, 4, '0') || '_' || substr(md5((g % 2000)::text), 1, 12),
	        (g * 17) % 1000
	 FROM generate_series(1, 20000) g" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, dim_code, metric)" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"CREATE TABLE facts_tbl (LIKE facts) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts_tbl SELECT * FROM facts" \
	"VACUUM (FREEZE, ANALYZE) facts_tbl" >/dev/null || bail "fixture setup failed"

Q_COL="SELECT md5(coalesce(string_agg(x::text, E'\\n' ORDER BY x::text), '')) FROM (
	SELECT entity_id, count(*) AS c, sum(metric) AS s, min(dim_code) AS mn, max(dim_code) AS mx
	FROM facts
	WHERE dim_code LIKE '%0%'
	GROUP BY entity_id
) x"
Q_TBL="SELECT md5(coalesce(string_agg(x::text, E'\\n' ORDER BY x::text), '')) FROM (
	SELECT entity_id, count(*) AS c, sum(metric) AS s, min(dim_code) AS mn, max(dim_code) AS mx
	FROM facts_tbl
	WHERE dim_code LIKE '%0%'
	GROUP BY entity_id
) x"
Q_DICT_COL="SELECT count(DISTINCT dim_code) FROM facts WHERE dim_code LIKE 'code_0%'"
Q_DICT_TBL="SELECT count(DISTINCT dim_code) FROM facts_tbl WHERE dim_code LIKE 'code_0%'"

# Reference answers from PG SeqScan.
ref_out=$(psql_sess <<-SQL
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	SET enable_indexscan = off;
	SET enable_bitmapscan = off;
	SET enable_indexonlyscan = off;
	SET max_parallel_workers_per_gather = 0;
	SELECT 'REF_COL|' || ($Q_COL);
	SELECT 'REF_TBL|' || ($Q_TBL);
	SELECT 'REF_DCOL|' || ($Q_DICT_COL);
	SELECT 'REF_DTBL|' || ($Q_DICT_TBL);
SQL
) || bail "reference query failed"
ref_col=$(sed -n 's/^REF_COL|//p' <<<"$ref_out" | tail -n 1)
ref_tbl=$(sed -n 's/^REF_TBL|//p' <<<"$ref_out" | tail -n 1)
ref_dcol=$(sed -n 's/^REF_DCOL|//p' <<<"$ref_out" | tail -n 1)
ref_dtbl=$(sed -n 's/^REF_DTBL|//p' <<<"$ref_out" | tail -n 1)
check "reference PG SeqScan hashes match between facts and facts_tbl ($ref_col, distinct=$ref_dcol)" \
	test -n "$ref_col" -a "$ref_col" = "$ref_tbl" -a "$ref_dcol" = "$ref_dtbl" -a "${ref_dcol:-0}" -gt 100

# Verify Sift Aggregate executes for both facts and facts_tbl.
plan_ok=$(psql_sess <<-SQL
	SET sift.enable_agg = on;
	SET sift.agg_force = on;
	SET max_parallel_workers_per_gather = 0;
	DO \$\$
	DECLARE j1 jsonb; j2 jsonb;
	BEGIN
		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) '
			|| 'SELECT entity_id, count(*), sum(metric) FROM facts WHERE dim_code LIKE ''%0%'' GROUP BY entity_id' INTO j1;
		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) '
			|| 'SELECT entity_id, count(*), sum(metric) FROM facts_tbl WHERE dim_code LIKE ''%0%'' GROUP BY entity_id' INTO j2;
		IF NOT jsonb_path_exists(j1, '\$.**."Custom Plan Provider" ? (@ == "Sift Aggregate")')
		   OR NOT jsonb_path_exists(j2, '\$.**."Custom Plan Provider" ? (@ == "Sift Aggregate")') THEN
			RAISE EXCEPTION 'expected Sift Aggregate on both facts and facts_tbl';
		END IF;
	END \$\$;
	SELECT 'ok';
SQL
)
check "Sift Aggregate handles GROUP BY + LIKE on both facts and facts_tbl" test "$plan_ok" = "ok"

# ============================================================================
# Phase 1: 10 concurrent sessions on facts + facts_tbl
# ============================================================================
cat >"$D/worker.sql" <<SQL
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT sift._test_thp_disable();
SELECT sift._test_rss_peak_stop() IS NOT NULL;
SELECT 'BASE_RSS|' || sift._test_rss_peak_start();
SELECT 'H_COL|' || ($Q_COL);
SELECT 'H_TBL|' || ($Q_TBL);
SELECT 'D_COL|' || ($Q_DICT_COL);
SELECT 'D_TBL|' || ($Q_DICT_TBL);
SELECT 'H_COL2|' || ($Q_COL);
SELECT 'H_TBL2|' || ($Q_TBL);
SELECT 'PEAK_RSS|' || sift._test_rss_peak_stop();
SELECT 'CACHE_KB|' || coalesce((sum(total_bytes) / 1024)::int, 0)
FROM pg_backend_memory_contexts
WHERE name LIKE 'sift cache%';
SELECT 'SHM_OVER|' || count(*) FILTER (WHERE greatest(used_bytes, peak_bytes) > limit_bytes)
FROM sift.shared_memory_pools();
SELECT 'DONE';
SQL

pids=()
for i in $(seq 1 "$CONNS"); do
	psql_sess -f "$D/worker.sql" >"$D/w.$i.out" 2>"$D/w.$i.err" &
	pids+=($!)
done

errs=0
mismatches=0
shm_over=0
max_cache_kb=0
max_rss_delta_kb=0
for i in $(seq 1 "$CONNS"); do
	if ! wait "${pids[$((i - 1))]}"; then
		errs=$((errs + 1))
		diag "session $i failed: $(cat "$D/w.$i.err")"
		continue
	fi
	f="$D/w.$i.out"
	if ! grep -qx DONE "$f"; then
		errs=$((errs + 1))
		diag "session $i incomplete"
		continue
	fi
	hc=$(sed -n 's/^H_COL|//p' "$f" | tail -n 1)
	ht=$(sed -n 's/^H_TBL|//p' "$f" | tail -n 1)
	hc2=$(sed -n 's/^H_COL2|//p' "$f" | tail -n 1)
	ht2=$(sed -n 's/^H_TBL2|//p' "$f" | tail -n 1)
	dc=$(sed -n 's/^D_COL|//p' "$f" | tail -n 1)
	dt=$(sed -n 's/^D_TBL|//p' "$f" | tail -n 1)
	if [[ $hc != "$ref_col" || $ht != "$ref_tbl" || $hc2 != "$ref_col" || $ht2 != "$ref_tbl" || $dc != "$ref_dcol" || $dt != "$ref_dtbl" ]]; then
		mismatches=$((mismatches + 1))
		diag "session $i parity mismatch: hc=$hc ht=$ht dc=$dc dt=$dt"
	fi
	so=$(sed -n 's/^SHM_OVER|//p' "$f" | tail -n 1)
	shm_over=$((shm_over + ${so:-1}))
	ckb=$(sed -n 's/^CACHE_KB|//p' "$f" | tail -n 1)
	(( ${ckb:-0} > max_cache_kb )) && max_cache_kb=${ckb:-0}
	br=$(sed -n 's/^BASE_RSS|//p' "$f" | tail -n 1)
	pr=$(sed -n 's/^PEAK_RSS|//p' "$f" | tail -n 1)
	dr=$(( ${pr:-0} - ${br:-0} ))
	(( dr > max_rss_delta_kb )) && max_rss_delta_kb=$dr
done

mid_pools=$(sql shm "SELECT string_agg(pool || '=' || used_bytes || '/' || limit_bytes || '(peak=' || peak_bytes || ')', ', ' ORDER BY pool) FROM sift.shared_memory_pools()")
post_shm_over=$(sql shm "SELECT count(*) FILTER (WHERE greatest(used_bytes, peak_bytes) > limit_bytes) FROM sift.shared_memory_pools()")
dict_ring=$(sql shm "SELECT count(*) FROM sift._test_dsm_entries() WHERE name LIKE 'sift_col_dict_ring%'")
diag "after $CONNS concurrent sessions: errs=$errs mismatches=$mismatches max_cache_kb=${max_cache_kb}kB max_rss_delta=${max_rss_delta_kb}kB pools=[$mid_pools]"

check "$CONNS concurrent sessions completed with 0 errors (errs=$errs)" test "$errs" -eq 0
check "all $CONNS concurrent sessions matched PG SeqScan exactly on facts and facts_tbl (mismatches=$mismatches)" test "$mismatches" -eq 0
check "live and peak bytes stayed within each pool share with the dictionary ring present (over=$shm_over, post=$post_shm_over, rings=$dict_ring)" \
	test "$shm_over" -eq 0 -a "${post_shm_over:-1}" -eq 0 -a "$dict_ring" -eq 1
check "per-session 'sift cache%' stayed within 2.5x backend_cache_kb (${max_cache_kb}kB <= ${CACHE_CEIL_KB}kB)" \
	test "$max_cache_kb" -le "$CACHE_CEIL_KB"

if (( NO_RSS )); then
	skip 1 "per-session peak RSS delta ceiling skipped ($RSS_SKIP_REASON)"
else
	check "per-session peak RSS delta stayed bounded (${max_rss_delta_kb}kB <= ${RSS_DELTA_CEIL_KB}kB)" \
		test "$max_rss_delta_kb" -le "$RSS_DELTA_CEIL_KB"
fi

# ============================================================================
# Phase 2: Concurrent TRUNCATE + re-INSERT + sift.maintain() against active readers
# ============================================================================
cat >"$D/reader.sql" <<'SQL'
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
DO $$
DECLARE
	i int;
	c1 bigint;
	c2 bigint;
BEGIN
	FOR i IN 1..15 LOOP
		SELECT count(*) INTO c1 FROM facts WHERE dim_code LIKE '%0%';
		SELECT count(*) INTO c2 FROM facts_tbl WHERE dim_code LIKE '%0%';
	END LOOP;
END $$;
SELECT 'RDR_OK';
SQL

cat >"$D/writer.sql" <<'SQL'
TRUNCATE facts;
INSERT INTO facts
SELECT g,
       g % 50,
       date '2025-02-01' + (g % 30),
       'post_' || lpad((g % 500)::text, 4, '0') || '_' || substr(md5((g % 500)::text), 1, 8),
       (g * 11) % 500
FROM generate_series(1, 5000) g;
SELECT sift.maintain('facts_col');

TRUNCATE facts_tbl;
INSERT INTO facts_tbl SELECT * FROM facts;
SELECT sift.maintain('facts_tbl');
SELECT 'WRT_OK';
SQL

rpids=()
for i in $(seq 1 6); do
	psql_sess -f "$D/reader.sql" >"$D/r.$i.out" 2>"$D/r.$i.err" &
	rpids+=($!)
done
psql_sess -f "$D/writer.sql" >"$D/writer.out" 2>"$D/writer.err" &
wpid=$!

r_errs=0
for i in $(seq 1 6); do
	if ! wait "${rpids[$((i - 1))]}" || ! grep -qx RDR_OK "$D/r.$i.out"; then
		r_errs=$((r_errs + 1))
		diag "concurrent reader $i failed: $(cat "$D/r.$i.err")"
	fi
done
w_ok=1
if ! wait "$wpid" || ! grep -qx WRT_OK "$D/writer.out"; then
	w_ok=0
	diag "concurrent writer failed: $(cat "$D/writer.err")"
fi

check "concurrent TRUNCATE + re-INSERT + sift.maintain() with 6 active readers succeeded with 0 errors (r_errs=$r_errs, w_ok=$w_ok)" \
	test "$r_errs" -eq 0 -a "$w_ok" -eq 1

# Verify exact post-TRUNCATE counts and parity vs PG SeqScan on BOTH facts and facts_tbl.
post_check=$(psql_sess <<-SQL
	SET max_parallel_workers_per_gather = 0;
	SET sift.enable_agg = on;
	SET sift.agg_force = on;
	SELECT count(*) AS cnt_col, sum(metric) AS sum_col FROM facts \gset
	SELECT count(*) AS cnt_tbl, sum(metric) AS sum_tbl FROM facts_tbl \gset
	SELECT ($Q_COL) AS h_col \gset
	SELECT ($Q_TBL) AS h_tbl \gset
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	SET enable_indexscan = off;
	SET enable_bitmapscan = off;
	SET enable_indexonlyscan = off;
	SELECT ($Q_COL) AS w_col \gset
	SELECT ($Q_TBL) AS w_tbl \gset
	SELECT :cnt_col || '|' || :cnt_tbl || '|' || (:sum_col = :sum_tbl) || '|' || (:'h_col' = :'w_col') || '|' || (:'h_tbl' = :'w_tbl');
SQL
)
diag "post-TRUNCATE verification: $post_check"
check "post-TRUNCATE counts (5000|5000) and GROUP BY + LIKE parity match PG SeqScan ($post_check)" \
	test "$post_check" = "5000|5000|true|true|true"

# ============================================================================
# Phase 3: DROP TABLE -> dynamic pools & live SHM caches return to 0, 0 dict pins
# ============================================================================
sql shm "DROP TABLE facts, facts_tbl" >/dev/null || bail "drop failed"

end_pools=$(sql shm "SELECT string_agg(pool || '=' || used_bytes || '/' || limit_bytes, ', ' ORDER BY pool) FROM sift.shared_memory_pools()")
end_live=$(sql shm "SELECT coalesce((SELECT used_bytes FROM sift.shared_memory_pools() WHERE pool = 'manifest'), -1) || '|' ||
	coalesce((SELECT used_bytes FROM sift.shared_memory_pools() WHERE pool = 'col_leaf'), -1) || '|' ||
	coalesce((SELECT used_bytes FROM sift.shared_memory() WHERE name = 'sift_col_dict_ring'), 0) || '|' ||
	coalesce((SELECT used_bytes FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'), 0) || '|' ||
	(SELECT count(*) FILTER (WHERE limit_bytes > 0 AND used_bytes > limit_bytes) FROM sift.shared_memory_pools())")
pinned=$(sql shm "SELECT records || '|' || pins FROM sift._test_col_dict_pinned()")
diag "after DROP TABLE: pools=[$end_pools] live=[$end_live] (baseline=[$base_pools]), dict_pinned=$pinned"

check "after DROP TABLE facts, facts_tbl: dynamic SHM pools & live dict/block caches return to 0 (live=$end_live)" \
	test "$end_live" = "0|0|0|0|0"
check "after DROP TABLE: sift._test_col_dict_pinned() is 0|0 (got $pinned)" \
	test "$pinned" = "0|0"

traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log shm) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0

finish
