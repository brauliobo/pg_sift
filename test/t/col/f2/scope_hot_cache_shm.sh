#!/usr/bin/env bash
# Format 2.1 scope hot_cache_shm.c multi-connection DV + L0 slab shared block_cache gate:
# proves narrow -> disjoint -> superset need masks never suffer permanent-miss shadowing,
# fresh backends hit SHM block_cache with bounded <= 4 MB private L1 cache and exact parity,
# and live DML + maintain + TRUNCATE/DROP invalidate SHM entries cleanly with 0 exit leaks.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 15
node_init shc 4 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.shared_cache_kb = 65536
shared_buffers = 32MB
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start shc || bail "start failed"

sql shc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "ext failed"

sql shc "
SET sift.format_version = '2.1';
CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups
SELECT e, 1 + (e % 12) FROM generate_series(1, 240) e;
CREATE INDEX entity_groups_j ON entity_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	dim_id int NOT NULL,
	m1 bigint NOT NULL,
	m2 bigint NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT g, 1 + (g % 240), date '2026-01-01' + (g % 90), g % 5,
       (g % 100) + 1, (g % 50) + 10,
       jsonb_build_object('p1', ((g % 40) + 1)::float8, 'p2', ((g % 30) + 5)::float8)
FROM generate_series(1, 16000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, dim_id, m1, m2, metrics)
	WITH (paths = 'metrics.p1 float8, metrics.p2 float8',
	      scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
" "VACUUM (FREEZE, ANALYZE) facts, entity_groups" >/dev/null || bail "fixture setup failed"

# Create settled post-refresh DV tombstones (DELETE) and settled L0 slabs (INSERT)
sql shc "
DELETE FROM facts WHERE id % 29 = 0;
INSERT INTO facts
SELECT 20000 + g, 1 + (g % 240), date '2026-02-01' + (g % 30), g % 5,
       (g % 100) + 2, (g % 50) + 20,
       jsonb_build_object('p1', ((g % 40) + 3)::float8, 'p2', ((g % 30) + 7)::float8)
FROM generate_series(1, 300) g;
" >/dev/null || bail "dml setup failed"

# Advance global xmin past the DML transactions so DV + L0 slab deltas are settled for SHM caching
sql shc "CREATE TEMP TABLE _adv (x int); INSERT INTO _adv VALUES (1);" >/dev/null

# Queries covering plain measures (narrow/disjoint/superset) and JSONB path measures (distinct decode_need)
Q_M1="SELECT g.group_id, count(*) AS cnt, sum(f.m1) AS s1 FROM facts f JOIN entity_groups g USING (entity_id) WHERE g.group_id = 3 GROUP BY g.group_id"
Q_M2="SELECT g.group_id, count(*) AS cnt, sum(f.m2) AS s2 FROM facts f JOIN entity_groups g USING (entity_id) WHERE g.group_id = 3 GROUP BY g.group_id"
Q_M12="SELECT g.group_id, count(*) AS cnt, sum(f.m1) AS s1, sum(f.m2) AS s2 FROM facts f JOIN entity_groups g USING (entity_id) WHERE g.group_id = 3 GROUP BY g.group_id"
Q_P1="SELECT g.group_id, count(*) AS cnt, sum((f.metrics->>'p1')::float8) AS s1 FROM facts f JOIN entity_groups g USING (entity_id) WHERE g.group_id = 3 GROUP BY g.group_id"
Q_P2="SELECT g.group_id, count(*) AS cnt, sum((f.metrics->>'p2')::float8) AS s2 FROM facts f JOIN entity_groups g USING (entity_id) WHERE g.group_id = 3 GROUP BY g.group_id"
Q_P12="SELECT g.group_id, count(*) AS cnt, sum((f.metrics->>'p1')::float8) AS s1, sum((f.metrics->>'p2')::float8) AS s2 FROM facts f JOIN entity_groups g USING (entity_id) WHERE g.group_id = 3 GROUP BY g.group_id"

# Verify Stored summary serves the queries (exercising DV + L0 slab overlay cache)
src_m1=$(sql shc "
CREATE OR REPLACE FUNCTION _scope_src(q text) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	RETURN jsonb_path_query_first(p, '$.**.\"Scope Source\"') #>> '{}';
END \$\$;
SELECT _scope_src(\$q\$${Q_M1}\$q\$);
" | tail -n 1)
check "scope query served by Stored summary with DV + L0 slab overlay ($src_m1)" test "$src_m1" == "Stored summary"

# Keep a holder attached so the shared block_cache DSA area remains live across short-lived backends
sql shc "$Q_M1" "SELECT pg_sleep(15)" >/dev/null 2>&1 &
holder=$!
wait_for "[[ \$(sql shc \"SELECT coalesce(used_bytes, 0) > 0 FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'\") == t ]]" 10 || bail "block_cache not populated"

# Backend A populates SHM block_cache with narrow (m1, p1), disjoint (m2, p2), and superset (m1+m2, p1+p2) queries
sql shc "$Q_M1" "$Q_M2" "$Q_M12" "$Q_P1" "$Q_P2" "$Q_P12" >/dev/null || bail "backend A warmup failed"

bc_hits() {
	sql shc "SELECT coalesce(hits, 0) FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'"
}
bc_misses() {
	sql shc "SELECT coalesce(misses, 0) FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'"
}

# Fresh Backend B must hit SHM block_cache for narrow, disjoint, AND superset queries (zero cache shadowing)
h0=$(bc_hits)
m0=$(bc_misses)
sql shc "$Q_M1" >/dev/null || bail "backend B Q_M1 failed"
h1=$(bc_hits)
sql shc "$Q_M2" "$Q_M12" >/dev/null || bail "backend B Q_M2/Q_M12 failed"
h2=$(bc_hits)
sql shc "$Q_P1" >/dev/null || bail "backend B Q_P1 failed"
h3=$(bc_hits)
sql shc "$Q_P2" >/dev/null || bail "backend B Q_P2 failed"
h4=$(bc_hits)
priv_bytes=$(sql shc "$Q_P12" "SELECT coalesce(sum(total_bytes), 0) FROM pg_backend_memory_contexts WHERE name LIKE 'sift cache%'" | tail -n 1)
h5=$(bc_hits)
m5=$(bc_misses)
diag "block_cache hits: h0=$h0 h1(m1)=$h1 h2(m2+m12)=$h2 h3(p1)=$h3 h4(p2)=$h4 h5(p12)=$h5 misses: m0=$m0 m5=$m5 priv_bytes=$priv_bytes"

check "Backend B hit SHM block_cache on narrow plain query (m1: $h0 -> $h1)" test "$h1" -gt "$h0"
check "Backend B hit SHM block_cache on disjoint+superset plain queries (m2/m12: $h1 -> $h2)" test "$h2" -gt "$h1"
check "Backend B hit SHM block_cache on narrow path query (p1: $h2 -> $h3)" test "$h3" -gt "$h2"
check "Backend B hit SHM block_cache on disjoint path query without shadowing (p2: $h3 -> $h4)" test "$h4" -gt "$h3"
check "Backend B hit SHM block_cache on superset path query without shadowing (p12: $h4 -> $h5)" test "$h5" -gt "$h4"
check "Backend B suffered 0 SHM block_cache misses across all narrow/disjoint/superset queries ($m0 -> $m5)" test "$m5" == "$m0"
check "Backend B private L1 cache bounded <= 4 MB ($priv_bytes bytes)" test "$priv_bytes" -le 4194304

# Helper to verify exact EXCEPT ALL parity vs PG SeqScan (sift.enable_agg = off)
parity_diff() {
	local q="$1"
	sql shc "
	CREATE TEMP TABLE _sift_r AS $q;
	SET sift.enable_agg = off;
	CREATE TEMP TABLE _pg_r AS $q;
	SELECT count(*) FROM ((TABLE _sift_r EXCEPT ALL TABLE _pg_r) UNION ALL (TABLE _pg_r EXCEPT ALL TABLE _sift_r)) d;
	" | tail -n 1
}

check "exact parity for Q_M1 vs SeqScan" test "$(parity_diff "$Q_M1")" == "0"
check "exact parity for Q_M12 vs SeqScan" test "$(parity_diff "$Q_M12")" == "0"
check "exact parity for Q_P1 vs SeqScan" test "$(parity_diff "$Q_P1")" == "0"
check "exact parity for Q_P2 vs SeqScan" test "$(parity_diff "$Q_P2")" == "0"
check "exact parity for Q_P12 vs SeqScan" test "$(parity_diff "$Q_P12")" == "0"

# Live DELETE + INSERT + maintain invalidates SHM entries cleanly with 0 stale rows
sql shc "
DELETE FROM facts WHERE id % 17 = 0;
INSERT INTO facts
SELECT 30000 + g, 1 + (g % 240), date '2026-03-01' + (g % 20), g % 5,
       (g % 100) + 5, (g % 50) + 30,
       jsonb_build_object('p1', ((g % 40) + 9)::float8, 'p2', ((g % 30) + 11)::float8)
FROM generate_series(1, 200) g;
SELECT sift.maintain('facts_col');
" >/dev/null || bail "live dml + maintain failed"
check "exact parity after live DELETE + INSERT + maintain (0 stale SHM rows)" test "$(parity_diff "$Q_P12")" == "0"

# Cancel holder, then TRUNCATE + re-INSERT + parity + DROP (leakcheck runs in finish)
sql shc "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE query LIKE '%pg_sleep(15)%' AND pid <> pg_backend_pid()" >/dev/null
wait "$holder" 2>/dev/null || true

sql shc "
TRUNCATE facts;
INSERT INTO facts
SELECT g, 1 + (g % 240), date '2026-04-01' + (g % 10), g % 5,
       g, g * 2,
       jsonb_build_object('p1', g::float8, 'p2', (g * 3)::float8)
FROM generate_series(1, 500) g;
" >/dev/null || bail "truncate + re-insert failed"
check "exact parity after TRUNCATE + re-INSERT (SHM invalidated cleanly)" test "$(parity_diff "$Q_P12")" == "0"

sql shc "DROP TABLE facts, entity_groups CASCADE;" >/dev/null || bail "drop failed"

finish
