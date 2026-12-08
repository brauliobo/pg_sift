#!/usr/bin/env bash
# Track 61-D: Multi-tenant registry stress test (600 tables / 1,200+ partitions).
# Verifies zero manifest combiner collisions past 512 queues, zero lease overflow,
# zero floor=0 VACUUM freeze stall, and zero leaked SHM bytes after DROP.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7
node_init mt 2 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.shared_cache_kb = 65536
shared_buffers = 64MB
max_locks_per_transaction = 2048
max_connections = 40"
node_start mt || bail "start failed"
D=$(dir mt)

sql mt "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "ext failed"
base_manifest=$(sql mt "SELECT used_bytes FROM sift.shared_memory_pools() WHERE pool = 'manifest'")

# 1. Create 600 sift_table tables + 600 range-partitioned tables with 2 partitions each = 1,200+ partition relations
# Using 300 partitioned tables x 4 partitions = 1,200 leaf partitions + 600 standalone tables would take too long to DDL;
# create 600 sift_table relations (300 standalone + 300 partitioned parents with 1,200 leaf partitions total -> 1,500 physical tables)
# Batch in 6 parallel workers (100 tables + 200 partitions each) so setup finishes in ~3-5s!
pids=()
for w in 1 2 3 4 5 6; do
	(
		sql mt "CREATE SCHEMA mt_w${w};
DO \$\$
DECLARE
	i int;
	p int;
BEGIN
	FOR i IN 1..100 LOOP
		EXECUTE format('CREATE TABLE mt_w%s.facts_%s (entity_id int, metric int) USING sift_table WITH (autovacuum_enabled = false)', $w, i);
		EXECUTE format('INSERT INTO mt_w%s.facts_%s SELECT g, g %% 100 FROM generate_series(1, 20) g', $w, i);
	END LOOP;
	FOR i IN 1..50 LOOP
		EXECUTE format('CREATE TABLE mt_w%s.events_%s (entity_id int, bucket int, metric int) PARTITION BY LIST (bucket)', $w, i);
		FOR p IN 1..4 LOOP
			EXECUTE format('CREATE TABLE mt_w%s.events_%s_p%s PARTITION OF mt_w%s.events_%s FOR VALUES IN (%s) USING sift_table WITH (autovacuum_enabled = false)',
				$w, i, p, $w, i, p);
			EXECUTE format('INSERT INTO mt_w%s.events_%s_p%s VALUES (1, %s, %s), (2, %s, %s)', $w, i, p, p, i, p, i + 1);
		END LOOP;
	END LOOP;
END \$\$;" >"$D/setup_$w.out" 2>&1
	) &
	pids+=($!)
done
wait "${pids[@]}"
setup_err=$(cat "$D"/setup_*.out)
check "created 600 tables and 1,200 partitions across 6 parallel sessions with no error" test -z "$setup_err"

rel_counts=$(sql mt "SELECT
	(SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname LIKE 'mt_w%' AND c.relname LIKE 'facts_%' AND c.relkind = 'r') || '|' ||
	(SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname LIKE 'mt_w%' AND c.relname LIKE 'events_%_p%' AND c.relkind = 'r')")
check "verified 600 tables and 1,200 leaf partitions" test "$rel_counts" == "600|1200"

# 2. Concurrent multi-tenant writes + queries across all 600 tables and 1,200 partitions (exercises >512 dynamic manifest combiners & sharded leases)
pids=()
for w in 1 2 3 4 5 6; do
	(
		sql mt "DO \$\$
DECLARE
	i int;
	p int;
	cnt bigint;
BEGIN
	FOR i IN 1..100 LOOP
		EXECUTE format('INSERT INTO mt_w%s.facts_%s VALUES (1000, 42)', $w, i);
		EXECUTE format('SELECT count(*) FROM mt_w%s.facts_%s', $w, i) INTO cnt;
		IF cnt <> 21 THEN RAISE EXCEPTION 'facts_%s count %', i, cnt; END IF;
	END LOOP;
	FOR i IN 1..50 LOOP
		FOR p IN 1..4 LOOP
			EXECUTE format('INSERT INTO mt_w%s.events_%s_p%s VALUES (99, %s, 7)', $w, i, p, p);
		END LOOP;
		EXECUTE format('SELECT count(*) FROM mt_w%s.events_%s', $w, i) INTO cnt;
		IF cnt <> 12 THEN RAISE EXCEPTION 'events_%s count %', i, cnt; END IF;
	END LOOP;
END \$\$;" >"$D/work_$w.out" 2>&1
	) &
	pids+=($!)
done
wait "${pids[@]}"
work_err=$(cat "$D"/work_*.out)
check "concurrent writes and queries across 600 tables + 1,200 partitions succeeded" test -z "$work_err"

# 3. VACUUM FREEZE on sample tables across all 6 schemas must not hit floor=0 stall
vac_err=$(sql mt "VACUUM (FREEZE) mt_w1.facts_1, mt_w2.facts_50, mt_w3.facts_100, mt_w4.events_1_p1, mt_w5.events_25_p2, mt_w6.events_50_p4;" 2>&1)
check "VACUUM FREEZE completes cleanly without floor=0 stall" test -z "$vac_err"

# 4. Also stress >1,200 manifest registry publications & peeks directly
pub_ok=$(sql mt "SELECT count(*) FILTER (WHERE sift._test_shm_manifest_publish(rel::oid, 1, 2, true)) FROM generate_series(970000, 971499) rel")
check "1,500 manifest registry slots published cleanly" test "$pub_ok" == "1500"
sql mt "SELECT count(sift._test_shm_manifest_invalidate(rel::oid, false)) FROM generate_series(970000, 971499) rel" >/dev/null

# 5. Drop all 6 schemas in parallel and verify 0 leaked manifest SHM bytes
pids=()
for w in 1 2 3 4 5 6; do
	sql mt "DROP SCHEMA mt_w${w} CASCADE" >"$D/drop_$w.out" 2>&1 &
	pids+=($!)
done
wait "${pids[@]}"
drop_err=$(cat "$D"/drop_*.out)
check "dropped all 600 tables and 1,200 partitions cleanly" test -z "$drop_err"

after_manifest=$(sql mt "SELECT used_bytes FROM sift.shared_memory_pools() WHERE pool = 'manifest'")
check "zero leaked manifest SHM bytes after dropping 1,800 relations ($base_manifest -> $after_manifest)" test "$after_manifest" -le "$base_manifest"

finish
