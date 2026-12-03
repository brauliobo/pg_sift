#!/usr/bin/env bash
# Track 61-D: Multi-connection unified shared cache sharing, Format 2.0/2.1 compatibility,
# small-dictionary sharing (no 128 KB floor), bounded 4 MB backend L1 cache, and
# sift.max_server_memory_usage admission backpressure.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 15
node_init sc 2 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.shared_cache_kb = 65536
sift.max_server_memory_usage = 262144
shared_buffers = 32MB
max_connections = 40"
node_start sc || bail "start failed"
D=$(dir sc)

sql sc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "ext failed"

# Default backend L1 cache cap shrunk from 32 MB to 4 MB
bcache=$(sql sc "SHOW sift.backend_cache_kb")
check "default sift.backend_cache_kb is 4MB" test "$bcache" == "4MB"

msmu=$(sql sc "SHOW sift.max_server_memory_usage")
check "sift.max_server_memory_usage GUC active" test "$msmu" == "256MB"

# Create Format 2.0 and Format 2.1 hot tables + small-dict (<128 KB) Format 1 table
sql sc \
	"SET sift.format_version = '2.0'; CREATE TABLE facts_20 (entity_id int, metric int, label text) WITH (autovacuum_enabled = false); INSERT INTO facts_20 SELECT g, g % 100, 'e' || (g % 50) FROM generate_series(1, 20000) g; CREATE INDEX facts_20_idx ON facts_20 USING sift_col (entity_id, metric, label);" \
	"SET sift.format_version = '2.1'; CREATE TABLE facts_21 (entity_id int, metric int, label text) WITH (autovacuum_enabled = false); INSERT INTO facts_21 SELECT g, g % 100, 'e' || (g % 50) FROM generate_series(1, 20000) g; CREATE INDEX facts_21_idx ON facts_21 USING sift_col (entity_id, metric, label);" \
	"SET sift.test_create_format1 = on; CREATE TABLE dims_sm (dim_id int, label text) WITH (autovacuum_enabled = false); INSERT INTO dims_sm SELECT g, 'cat_' || (g % 40) FROM generate_series(1, 4000) g; CREATE INDEX dims_sm_idx ON dims_sm USING sift_col (dim_id, label) WITH (rollup_columns = 'off')" \
	"VACUUM (FREEZE, ANALYZE) dims_sm" \
	>/dev/null || bail "table setup failed"

# Warm up shared caches once in backend 0 (both Format 2.0, Format 2.1, and small dict <128 KB)
Q20="SELECT count(*), sum(metric) FROM facts_20 WHERE entity_id BETWEEN 1000 AND 15000"
Q21="SELECT count(*), sum(metric) FROM facts_21 WHERE entity_id BETWEEN 1000 AND 15000"
QSM="SELECT count(*), count(DISTINCT label) FROM dims_sm WHERE label LIKE 'cat_1%'"
want20=$(sql sc "SET enable_seqscan = off" "$Q20")
want21=$(sql sc "SET enable_seqscan = off" "$Q21")
wantsm=$(sql sc "SET enable_seqscan = off" "SET sift.agg_force = on" "$QSM")
check "Format 2.0 and 2.1 produce identical results" test "$want20" == "$want21"

# Small dictionary (<128 KB) is now shared without needing sift.test_col_dict_shared = 1
sm_hits=$(sql sc "SET enable_seqscan = off" "SET sift.agg_force = on" "$QSM" \
	"SELECT coalesce(max(value), 0) FROM sift.stats(local => true) WHERE name = 'dict_shared_hits'" | tail -1)
check "small dictionary (<128 KB) shared across connections without floor" test "$sm_hits" -gt 0

# Launch a warmup holder session (keeps manifest & block_cache DSA areas attached while 12 backends connect)
sql sc "SET enable_seqscan = off" "$Q20" "$Q21" "SELECT pg_sleep(15)" >/dev/null 2>&1 &
holder=$!
wait_for "[[ \$(sql sc \"SELECT sift._test_shm_manifest_stat('snaps_live') >= 2\") == t ]]" 10 || bail "warm snaps missing"

# Snapshot block_cache counters right before the concurrent fanout
bc_before=$(sql sc "SELECT coalesce(hits, 0) || '|' || coalesce(misses, 0) FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'")
bc_hits_before=${bc_before%%|*}
bc_misses_before=${bc_before##*|}

# Launch 12 concurrent backends (>= 4) reading both Format 2.0 & Format 2.1 hot tables
CONNS=12
pids=()
for i in $(seq $CONNS); do
	(
		sql sc "SET enable_seqscan = off" \
			"SELECT sift._test_f2_plan_cache_drop(), sift._test_f2_plan_cache_shm(true) IS NOT NULL" \
			"$Q20" "$Q21" "$Q20" "$Q21" \
			"SELECT (sift._test_f2_plan_cache(false))[5] || '|' || (sift._test_f2_plan_cache_shm(true))[1]" \
			"SELECT coalesce(sum(total_bytes), 0) FROM pg_backend_memory_contexts WHERE name LIKE 'sift cache%'" \
			"SELECT pg_backend_pid()" \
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
rss_bounded=0
max_priv_bytes=0
for i in $(seq $CONNS); do
	mapfile -t lines <"$D/c$i.out"
	# lines[0]=drop/reset, lines[1]=Q20, lines[2]=Q21, lines[3]=Q20, lines[4]=Q21, lines[5]=partlists|shm_loads, lines[6]=priv_cache_bytes
	if [[ "${lines[1]}" == "$want20" && "${lines[2]}" == "$want21" && "${lines[3]}" == "$want20" && "${lines[4]}" == "$want21" ]]; then
		ok_rows=$((ok_rows + 1))
	fi
	pl_reads="${lines[5]%%|*}"
	sh_loads="${lines[5]##*|}"
	priv_bytes="${lines[6]:-0}"
	[[ "$pl_reads" == "0" ]] && zero_page_reads=$((zero_page_reads + 1))
	[[ "$sh_loads" -ge 2 ]] && shm_loaded=$((shm_loaded + 1))
	if [[ "$priv_bytes" =~ ^[0-9]+$ ]] && ((priv_bytes <= 4 * 1024 * 1024)); then
		rss_bounded=$((rss_bounded + 1))
		((priv_bytes > max_priv_bytes)) && max_priv_bytes=$priv_bytes
	fi
done
diag "per-backend private cache across $CONNS concurrent backends: max=${max_priv_bytes}B (cap=4194304B)"
check "all $CONNS concurrent backends got exact Format 2.0 & 2.1 answers" test "$ok_rows" == "$CONNS"
check "all $CONNS backends loaded manifest snapshots from SHM zero-copy" test "$shm_loaded" == "$CONNS"
check "all $CONNS backends read 0 part-list pages on warm SHM cache" test "$zero_page_reads" == "$CONNS"
check "all $CONNS concurrent backends kept bounded private cache RSS (<= 4 MB)" test "$rss_bounded" == "$CONNS"

# Verify bounded backend private cache RSS (cache context stays <= 4 MB cap)
mem_ok=$(sql sc "SET enable_seqscan = off" "$Q20" "$Q21" \
	"SELECT used_bytes <= 4 * 1024 * 1024 FROM (SELECT coalesce(sum(total_bytes), 0) AS used_bytes FROM pg_backend_memory_contexts WHERE name LIKE 'sift cache%') s" | tail -1)
check "backend private cache stays within 4 MB L1 budget" test "$mem_ok" == "t"

# Verify sift.max_server_memory_usage admission backpressure keeps queries succeeding cleanly under tight cap
tight_ok=$(sql sc "ALTER SYSTEM SET sift.max_server_memory_usage = '64MB'" "SELECT pg_reload_conf()" >/dev/null && \
	sql sc "SET enable_seqscan = off" "$Q20" "$Q21" | paste -sd '|' -)
check "queries succeed cleanly under tight sift.max_server_memory_usage" test "$tight_ok" == "${want20}|${want21}"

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

# Drop tables and verify zero leaked manifest SHM bytes and zero leaked block_cache bytes
sql sc "DROP TABLE facts_20, facts_21, dims_sm" >/dev/null
leaked=$(sql sc "SELECT sift._test_shm_manifest_stat('snaps_live')")
check "zero leaked manifest snapshots after drop" test "$leaked" == "0"
bc_leaked=$(sql sc "SELECT coalesce(used_bytes, 0) FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'")
check "zero leaked sift_shm_block_cache bytes after drop" test "$bc_leaked" == "0"

finish
