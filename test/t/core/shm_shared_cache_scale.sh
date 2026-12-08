#!/usr/bin/env bash
# Track 61-D: Multi-connection unified shared cache sharing (Format 2.0/2.1 sift_col and
# Format 2.1 sift_table), small-dictionary sharing (no 128 KB floor), bounded 4 MB backend
# L1 cache and during-execution peak RSS delta, sift.max_server_memory_usage backpressure,
# and tight-budget eviction + TRUNCATE/re-INSERT/maintain invalidation parity.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 21
node_init sc 2 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.shared_cache_kb = 65536
sift.max_server_memory_usage = 262144
shared_buffers = 32MB
max_connections = 40
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start sc || bail "start failed"
D=$(dir sc)

sql sc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "ext failed"

# Default backend L1 cache cap shrunk from 32 MB to 4 MB
bcache=$(sql sc "SHOW sift.backend_cache_kb")
check "default sift.backend_cache_kb is 4MB" test "$bcache" == "4MB"

msmu=$(sql sc "SHOW sift.max_server_memory_usage")
check "sift.max_server_memory_usage GUC active" test "$msmu" == "256MB"

# Create Format 2.0 & 2.1 sift_col tables, Format 2.1 sift_table, and small-dict (<128 KB) Format 1 table
sql sc \
	"SET sift.format_version = '2.0'; CREATE TABLE facts_20 (entity_id int, metric int, label text) WITH (autovacuum_enabled = false); INSERT INTO facts_20 SELECT g, g % 100, 'e' || (g % 50) FROM generate_series(1, 20000) g; CREATE INDEX facts_20_idx ON facts_20 USING sift_col (entity_id, metric, label);" \
	"SET sift.format_version = '2.1'; CREATE TABLE facts_21 (entity_id int, metric int, label text) WITH (autovacuum_enabled = false); INSERT INTO facts_21 SELECT g, g % 100, 'e' || (g % 50) FROM generate_series(1, 20000) g; CREATE INDEX facts_21_idx ON facts_21 USING sift_col (entity_id, metric, label);" \
	"SET sift.format_version = '2.1'; CREATE TABLE facts_tbl (entity_id int, metric int, label text) USING sift_table WITH (autovacuum_enabled = false); INSERT INTO facts_tbl SELECT g, g % 100, 'e' || (g % 50) FROM generate_series(1, 20000) g; SELECT sift.maintain('facts_tbl');" \
	"SET sift.test_create_format1 = on; CREATE TABLE dims_sm (dim_id int, label text) WITH (autovacuum_enabled = false); INSERT INTO dims_sm SELECT g, 'cat_' || (g % 40) FROM generate_series(1, 4000) g; CREATE INDEX dims_sm_idx ON dims_sm USING sift_col (dim_id, label) WITH (rollup_columns = 'off')" \
	"VACUUM (FREEZE, ANALYZE) dims_sm" \
	>/dev/null || bail "table setup failed"

# Warm up shared caches once in backend 0 (Format 2.0/2.1 sift_col, Format 2.1 sift_table, small dict <128 KB)
Q20="SELECT count(*), sum(metric) FROM facts_20 WHERE entity_id BETWEEN 1000 AND 15000"
Q21="SELECT count(*), sum(metric) FROM facts_21 WHERE entity_id BETWEEN 1000 AND 15000"
QTBL="SELECT count(*), sum(metric) FROM facts_tbl WHERE entity_id BETWEEN 1000 AND 15000"
QSM="SELECT count(*), count(DISTINCT label) FROM dims_sm WHERE label LIKE 'cat_1%'"
want20=$(sql sc "SET enable_seqscan = off" "$Q20")
want21=$(sql sc "SET enable_seqscan = off" "$Q21")
wanttbl=$(sql sc "$QTBL")
wantsm=$(sql sc "SET enable_seqscan = off" "SET sift.agg_force = on" "$QSM")
check "Format 2.0, 2.1 sift_col, and 2.1 sift_table produce identical results" test "$want20" == "$want21" -a "$want20" == "$wanttbl"

# Small dictionary (<128 KB) is now shared without needing sift.test_col_dict_shared = 1
sm_hits=$(sql sc "SET enable_seqscan = off" "SET sift.agg_force = on" "$QSM" \
	"SELECT coalesce(max(value), 0) FROM sift.stats(local => true) WHERE name = 'dict_shared_hits'" | tail -1)
check "small dictionary (<128 KB) shared across connections without floor" test "$sm_hits" -gt 0

# Launch a warmup holder session (keeps manifest & block_cache DSA areas attached while 12 backends connect)
sql sc "SET enable_seqscan = off" "$Q20" "$Q21" "$QTBL" "SELECT pg_sleep(15)" >/dev/null 2>&1 &
holder=$!
wait_for "[[ \$(sql sc \"SELECT sift._test_shm_manifest_stat('snaps_live') >= 3\") == t ]]" 10 || bail "warm snaps missing"

# Snapshot block_cache counters right before the concurrent fanout
bc_before=$(sql sc "SELECT coalesce(hits, 0) || '|' || coalesce(misses, 0) FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'")
bc_hits_before=${bc_before%%|*}
bc_misses_before=${bc_before##*|}

# Launch 12 concurrent backends reading Format 2.0/2.1 sift_col and Format 2.1 sift_table,
# capturing true during-execution peak RSS delta via _test_rss_peak_start/_stop
CONNS=12
pids=()
for i in $(seq $CONNS); do
	(
		sql sc "SET enable_seqscan = off" \
			"SELECT sift._test_f2_plan_cache_drop(), sift._test_f2_plan_cache_shm(true) IS NOT NULL" \
			"SELECT sift._test_rss_peak_start()" \
			"$Q20" "$Q21" "$QTBL" "$Q20" "$Q21" "$QTBL" \
			"SELECT sift._test_rss_peak_stop()" \
			"SELECT (sift._test_f2_plan_cache(false))[5] || '|' || (sift._test_f2_plan_cache_shm(true))[1]" \
			"SELECT coalesce(sum(total_bytes), 0) FROM pg_backend_memory_contexts WHERE name LIKE 'sift cache%'" \
			>"$D/c$i.out" 2>&1
	) &
	pids+=($!)
done
wait "${pids[@]}"
# Verify sift_shm_block_cache is populated and achieves > 80% shared hit rate across the 12 backends
bc_after=$(sql sc "SELECT coalesce(used_bytes, 0) || '|' || coalesce(hits, 0) || '|' || coalesce(misses, 0) FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'")
IFS='|' read -r bc_used bc_hits_after bc_misses_after <<<"$bc_after"
bc_dhits=$((bc_hits_after - bc_hits_before))
bc_dmisses=$((bc_misses_after - bc_misses_before))
bc_dtotal=$((bc_dhits + bc_dmisses))
bc_hit_pct=0
((bc_dtotal > 0)) && bc_hit_pct=$((bc_dhits * 100 / bc_dtotal))
bc_total_ops=$((bc_hits_after + bc_misses_after))
bc_overall_pct=0
((bc_total_ops > 0)) && bc_overall_pct=$((bc_hits_after * 100 / bc_total_ops))
diag "block_cache: used=${bc_used}B delta_hits=${bc_dhits} delta_misses=${bc_dmisses} (${bc_hit_pct}%) overall=${bc_hits_after}/${bc_total_ops} (${bc_overall_pct}%)"

sql sc "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE query LIKE '%pg_sleep(15)%' AND pid <> pg_backend_pid()" >/dev/null
wait "$holder" 2>/dev/null || true

ok_rows=0
zero_page_reads=0
shm_loaded=0
priv_bounded=0
rss_peak_bounded=0
max_priv_bytes=0
max_rss_delta_kb=0
RSS_DELTA_CAP_KB=8192
for i in $(seq $CONNS); do
	mapfile -t lines <"$D/c$i.out"
	# lines[0]=drop/reset, [1]=rss_base_kb, [2..7]=Q20/Q21/QTBL x2, [8]=rss_peak_kb, [9]=partlists|shm_loads, [10]=priv_cache_bytes
	if [[ "${lines[2]:-}" == "$want20" && "${lines[3]:-}" == "$want21" && "${lines[4]:-}" == "$wanttbl" && \
		  "${lines[5]:-}" == "$want20" && "${lines[6]:-}" == "$want21" && "${lines[7]:-}" == "$wanttbl" ]]; then
		ok_rows=$((ok_rows + 1))
	fi
	rss_base="${lines[1]:-0}"
	rss_peak="${lines[8]:-0}"
	pl_reads="${lines[9]%%|*}"
	sh_loads="${lines[9]##*|}"
	priv_bytes="${lines[10]:-0}"
	[[ "$pl_reads" == "0" ]] && zero_page_reads=$((zero_page_reads + 1))
	[[ "$sh_loads" =~ ^[0-9]+$ ]] && ((sh_loads >= 3)) && shm_loaded=$((shm_loaded + 1))
	if [[ "$priv_bytes" =~ ^[0-9]+$ ]] && ((priv_bytes <= 4 * 1024 * 1024)); then
		priv_bounded=$((priv_bounded + 1))
		((priv_bytes > max_priv_bytes)) && max_priv_bytes=$priv_bytes
	fi
	if [[ "$rss_base" =~ ^[0-9]+$ && "$rss_peak" =~ ^[0-9]+$ ]]; then
		delta_kb=$((rss_peak > rss_base ? rss_peak - rss_base : 0))
		((delta_kb > max_rss_delta_kb)) && max_rss_delta_kb=$delta_kb
		((delta_kb <= RSS_DELTA_CAP_KB)) && rss_peak_bounded=$((rss_peak_bounded + 1))
	fi
done
diag "per-backend private cache across $CONNS concurrent backends: max=${max_priv_bytes}B (cap=4194304B), peak RSS delta max=${max_rss_delta_kb}kB (cap=${RSS_DELTA_CAP_KB}kB)"
check "all $CONNS concurrent backends got exact Format 2.0, 2.1 sift_col, and 2.1 sift_table answers" test "$ok_rows" == "$CONNS"
check "all $CONNS backends loaded manifest snapshots from SHM zero-copy" test "$shm_loaded" == "$CONNS"
check "all $CONNS backends read 0 part-list pages on warm SHM cache" test "$zero_page_reads" == "$CONNS"
check "all $CONNS concurrent backends kept bounded private cache (<= 4 MB)" test "$priv_bounded" == "$CONNS"

debug_asserts=$(sql sc "SHOW debug_assertions")
if [[ "$debug_asserts" == "on" ]]; then
	skip 1 "during-execution peak RSS delta bounded (skipped: debug_assertions=on, max=${max_rss_delta_kb}kB)"
else
	check "all $CONNS concurrent backends kept bounded during-execution peak RSS delta (<= ${RSS_DELTA_CAP_KB} kB, max=${max_rss_delta_kb} kB)" test "$rss_peak_bounded" == "$CONNS"
fi

# Verify bounded backend private cache (cache context stays <= 4 MB cap)
mem_ok=$(sql sc "SET enable_seqscan = off" "$Q20" "$Q21" "$QTBL" \
	"SELECT used_bytes <= 4 * 1024 * 1024 FROM (SELECT coalesce(sum(total_bytes), 0) AS used_bytes FROM pg_backend_memory_contexts WHERE name LIKE 'sift cache%') s" | tail -1)
check "backend private cache stays within 4 MB L1 budget" test "$mem_ok" == "t"

# Verify sift.max_server_memory_usage admission backpressure keeps queries succeeding cleanly under tight cap
tight_ok=$(sql sc "ALTER SYSTEM SET sift.max_server_memory_usage = '64MB'" "SELECT pg_reload_conf()" >/dev/null && \
	sql sc "SET enable_seqscan = off" "$Q20" "$Q21" "$QTBL" | paste -sd '|' -)
check "queries succeed cleanly under tight sift.max_server_memory_usage" test "$tight_ok" == "${want20}|${want21}|${wanttbl}"

check "sift_shm_block_cache populated and serving shared hits" test "$bc_used" -gt 0 -a "$bc_dhits" -gt 0
check "$CONNS concurrent backends achieve > 80% shared block-cache hit ratio (got ${bc_hit_pct}%)" test "$bc_hit_pct" -gt 80 -a "$bc_overall_pct" -gt 80

# Exercise rapid manifest rebuild + re-pin in one session (verifies monotonic snap_uid ABA safety)
aba_ok=$(sql sc "DO \$\$
DECLARE
	i int;
	c bigint;
BEGIN
	FOR i IN 1..15 LOOP
		INSERT INTO facts_21 VALUES (20000 + i, i, 'e0');
		PERFORM sift.maintain('facts_21_idx');
		EXECUTE 'SET LOCAL enable_seqscan = off';
		SELECT count(*) INTO c FROM facts_21 WHERE entity_id >= 1;
		IF c <> 20000 + i THEN RAISE EXCEPTION 'aba count mismatch % vs %', c, 20000 + i; END IF;
	END LOOP;
END \$\$;" 2>&1)
check "rapid manifest rebuild + re-pin preserves exact counts (snap_uid ABA safety)" test -z "$aba_ok"

# Drop main tables and verify zero leaked manifest SHM bytes and zero leaked block_cache bytes
sql sc "DROP TABLE facts_20, facts_21, facts_tbl, dims_sm" >/dev/null
leaked=$(sql sc "SELECT sift._test_shm_manifest_stat('snaps_live')")
check "zero leaked manifest snapshots after drop" test "$leaked" == "0"
bc_leaked=$(sql sc "SELECT coalesce(used_bytes, 0) FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'")
check "zero leaked sift_shm_block_cache bytes after drop" test "$bc_leaked" == "0"

# Tight-budget eviction + TRUNCATE/re-INSERT/maintain invalidation sub-test (sift_col + sift_table)
# Set shared_cache_kb to baseline fixed DSM usage + 512 KB headroom so ~3 MB of distinct
# blocks across ev_col and ev_tbl reliably overflows the cap and triggers block_cache eviction.
base_pool_bytes=$(sql sc "SELECT coalesce(sum(used_bytes), 0) FROM sift.shared_memory_pools()")
EV_HEADROOM_KB=512
EV_HEADROOM_BYTES=$((EV_HEADROOM_KB * 1024))
EV_BUDGET_KB=$(( (base_pool_bytes + 1023) / 1024 + EV_HEADROOM_KB ))
EV_BUDGET_BYTES=$((EV_BUDGET_KB * 1024))
sql sc \
	"ALTER SYSTEM SET sift.shared_cache_kb = '${EV_BUDGET_KB}kB'" \
	"ALTER SYSTEM SET sift.max_server_memory_usage = '256MB'" \
	"SELECT pg_reload_conf()" >/dev/null || bail "tight budget reload failed"

sql sc \
	"SET sift.format_version = '2.1'; CREATE TABLE ev_col (id int, grp int, val int, pad text) WITH (autovacuum_enabled = false); INSERT INTO ev_col SELECT g, g % 25, g % 1000, md5(g::text) || md5((g + 100000)::text) FROM generate_series(1, 20000) g; CREATE INDEX ev_col_idx ON ev_col USING sift_col (id, grp, val, pad);" \
	"SET sift.format_version = '2.1'; CREATE TABLE ev_tbl (id int, grp int, val int, pad text) USING sift_table WITH (autovacuum_enabled = false); INSERT INTO ev_tbl SELECT g, g % 25, g % 1000, md5(g::text) || md5((g + 200000)::text) FROM generate_series(1, 20000) g; SELECT sift.maintain('ev_tbl');" \
	>/dev/null || bail "eviction table setup failed"

ev_before=$(sql sc "SELECT coalesce(sum(evictions), 0) FROM sift.shared_memory_pools()")
# Scan both tables across all columns so block_cache overflows the 512 KB headroom and evicts cold blocks
ev_stats=$(sql sc \
	"SET enable_seqscan = off" \
	"SELECT count(*), sum(val), sum(length(pad)) FROM ev_col" \
	"SELECT count(*), sum(val), sum(length(pad)) FROM ev_tbl" \
	"SELECT count(*), sum(val), count(DISTINCT pad) FROM ev_col WHERE grp < 20" \
	"SELECT count(*), sum(val), count(DISTINCT pad) FROM ev_tbl WHERE grp < 20" \
	"SELECT (SELECT coalesce(sum(evictions), 0) FROM sift.shared_memory_pools()) || '|' || (SELECT coalesce(used_bytes, 0) FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache') || '|' || (SELECT coalesce(sum(used_bytes), 0) FROM sift.shared_memory_pools())" | tail -1)
IFS='|' read -r ev_after ev_used ev_pool_used <<<"$ev_stats"
ev_delta=$((ev_after - ev_before))
diag "tight-budget (${EV_BUDGET_KB}kB = base ${base_pool_bytes}B + ${EV_HEADROOM_KB}kB) eviction: evictions_delta=${ev_delta} bc_used=${ev_used}B (<= ${EV_HEADROOM_BYTES}B) pool_used=${ev_pool_used}B (<= ${EV_BUDGET_BYTES}B)"
check "tight shared_cache_kb (${EV_BUDGET_KB}kB) triggers evictions > 0 while used_bytes <= budget" \
	test "$ev_delta" -gt 0 -a "$ev_used" -gt 0 -a "$ev_used" -le "$EV_HEADROOM_BYTES" -a "$ev_pool_used" -le "$EV_BUDGET_BYTES"

# Concurrent readers + TRUNCATE + re-INSERT (new data) + sift.maintain() on both sift_col and sift_table
rpids=()
for r in 1 2 3 4; do
	(
		for iter in 1 2 3 4; do
			sql sc "SET enable_seqscan = off" \
				"SELECT count(*), coalesce(sum(val), 0) FROM ev_col" \
				"SELECT count(*), coalesce(sum(val), 0) FROM ev_tbl" >/dev/null || exit 1
		done
	) >"$D/ev_r$r.err" 2>&1 &
	rpids+=($!)
done

trunc_err=$(sql sc \
	"TRUNCATE ev_col; INSERT INTO ev_col SELECT g, g % 25, (g % 1000) + 50000, 'newc_' || md5(g::text) FROM generate_series(1, 6000) g; SELECT sift.maintain('ev_col_idx');" \
	"TRUNCATE ev_tbl; INSERT INTO ev_tbl SELECT g, g % 25, (g % 1000) + 50000, 'newt_' || md5(g::text) FROM generate_series(1, 6000) g; SELECT sift.maintain('ev_tbl');" \
	>/dev/null 2>&1 || echo "trunc_failed")

reader_fail=0
for pid in "${rpids[@]}"; do
	wait "$pid" || reader_fail=$((reader_fail + 1))
done
check "concurrent readers + TRUNCATE/re-INSERT/maintain succeed cleanly" test -z "$trunc_err" -a "$reader_fail" -eq 0

# Exact EXCEPT ALL parity on both ev_col and ev_tbl (zero stale-block reads after invalidation)
col_diff=$(sql sc "SET enable_seqscan = off" "
WITH expected AS (
	SELECT g AS id, g % 25 AS grp, (g % 1000) + 50000 AS val, 'newc_' || md5(g::text) AS pad
	FROM generate_series(1, 6000) g
), actual AS (
	SELECT id, grp, val, pad FROM ev_col
)
SELECT (SELECT count(*) FROM (SELECT * FROM actual EXCEPT ALL SELECT * FROM expected) a)
     + (SELECT count(*) FROM (SELECT * FROM expected EXCEPT ALL SELECT * FROM actual) b)" | tail -1)
check "ev_col (sift_col) exact EXCEPT ALL parity after TRUNCATE + INSERT + maintain (diff=${col_diff})" test "$col_diff" == "0"

tbl_diff=$(sql sc "
WITH expected AS (
	SELECT g AS id, g % 25 AS grp, (g % 1000) + 50000 AS val, 'newt_' || md5(g::text) AS pad
	FROM generate_series(1, 6000) g
), actual AS (
	SELECT id, grp, val, pad FROM ev_tbl
)
SELECT (SELECT count(*) FROM (SELECT * FROM actual EXCEPT ALL SELECT * FROM expected) a)
     + (SELECT count(*) FROM (SELECT * FROM expected EXCEPT ALL SELECT * FROM actual) b)" | tail -1)
check "ev_tbl (sift_table) exact EXCEPT ALL parity after TRUNCATE + INSERT + maintain (diff=${tbl_diff})" test "$tbl_diff" == "0"

# Drop eviction tables and verify 0 leaked bytes in sift.shared_memory()
sql sc "DROP TABLE ev_col, ev_tbl" >/dev/null
final_leaked=$(sql sc "SELECT coalesce(sum(used_bytes), 0) FROM sift.shared_memory() WHERE name IN ('sift_shm_block_cache', 'sift_shm_manifest')")
final_snaps=$(sql sc "SELECT sift._test_shm_manifest_stat('snaps_live')")
check "zero leaked shared_memory bytes after DROP TABLE (used=${final_leaked}B snaps=${final_snaps})" test "$final_leaked" == "0" -a "$final_snaps" == "0"

finish
