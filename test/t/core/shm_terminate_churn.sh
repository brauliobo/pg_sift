#!/usr/bin/env bash
# Fast (<10s) deterministic regression guard for SHM/DSA exit lifecycle safety under
# pg_terminate_backend() during concurrent sift_table UPDATEs, scoped sift_col reads,
# and active sift maintenance background workers. Guards against SIGSEGV from
# before_shmem_exit LIFO ordering (unmapped DSA snap deref / late DSA re-attach)
# and bgworker fast-shutdown hangs.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init stc 2 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.shared_cache_kb = 65536
sift.async_maintenance = on
sift.maintenance_naptime_ms = 200
shared_buffers = 32MB
max_connections = 40
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start stc || bail "start failed"
D=$(dir stc)

sql stc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "ext failed"

sql stc \
	"SET sift.format_version = '2.1';
	 CREATE TABLE entity_groups (entity_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (entity_id, grp_id)) WITH (autovacuum_enabled = false);
	 INSERT INTO entity_groups SELECT i, 1 + (i - 1) % 8 FROM generate_series(1, 200) i;
	 CREATE TABLE facts_scoped (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamp NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false);
	 INSERT INTO facts_scoped SELECT i, 1 + (i - 1) % 200, TIMESTAMP '2025-01-01' + ((i - 1) % 60) * interval '1 day', i % 100 FROM generate_series(1, 6000) i;
	 CREATE INDEX facts_scoped_idx ON facts_scoped USING sift_col (id, entity_id, event_date, metric) WITH (key_order = 'entity_id, id', scope = 'grp_id: entity_id -> entity_groups(entity_id, grp_id)');
	 CREATE TABLE facts_tbl (id int PRIMARY KEY, entity_id int NOT NULL, metric int NOT NULL, doc jsonb NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
	 INSERT INTO facts_tbl SELECT i, 1 + (i - 1) % 200, i % 100, jsonb_build_object('k', i % 32, 'tag', 't' || (i % 8)) FROM generate_series(1, 6000) i;
	 SELECT sift.promote('facts_tbl');" \
	>/dev/null || bail "fixture setup failed"

# Warm manifest + block_cache + scoped hot cache
want_scoped=$(sql stc "SET sift.agg_force = on" "SELECT sum(f.metric) FROM facts_scoped f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.grp_id = 1")
want_tbl=$(sql stc "SELECT count(*) FROM facts_tbl")
check "initial fixture rows match" test "$want_tbl" = "6000"

# Spawn 6 concurrent sessions pinning SHM manifests/blocks/leases and running maintenance/updates
pids=()
for w in 1 2 3; do
	(
		for iter in $(seq 1 12); do
			sql stc "SET application_name = 'stc_reader_$w'" "SET sift.agg_force = on" \
				"BEGIN; SELECT g.grp_id, count(*), sum(f.metric) FROM facts_scoped f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.grp_id = 1 + ($iter % 8) GROUP BY 1; SELECT count(*) FROM facts_tbl WHERE doc->>'tag' = 't1'; SELECT pg_sleep(0.15); COMMIT;" \
				>/dev/null 2>&1 || true
		done
	) &
	pids+=($!)
done
for w in 1 2; do
	(
		for iter in $(seq 1 8); do
			sql stc "SET application_name = 'stc_writer_$w'" \
				"UPDATE facts_tbl SET metric = metric + 1 WHERE id BETWEEN $(( (iter - 1) * 200 + 1 )) AND $(( iter * 200 ));" \
				"UPDATE facts_scoped SET metric = metric + 1 WHERE id BETWEEN $(( (iter - 1) * 100 + 1 )) AND $(( iter * 100 ));" \
				>/dev/null 2>&1 || true
		done
	) &
	pids+=($!)
done
(
	for iter in $(seq 1 6); do
		sql stc "SET application_name = 'stc_maint'" \
			"SELECT sift.maintain('facts_tbl');" \
			"SELECT sift.maintain('facts_scoped_idx');" \
			>/dev/null 2>&1 || true
	done
) &
pids+=($!)

# Repeatedly terminate active client backends (holding open txns + SHM manifest/block pins) and maintenance workers
termed=0
for round in $(seq 1 8); do
	sleep 0.25
	n=$(sql stc "SELECT count(*) FROM (SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND (application_name LIKE 'stc_%' OR backend_type = 'sift maintenance') LIMIT 3) t" 2>/dev/null || echo 0)
	termed=$((termed + ${n:-0}))
done

for p in "${pids[@]}"; do
	wait "$p" 2>/dev/null || true
done
check "terminated active SHM backends during churn (n=$termed)" test "$termed" -ge 1

# Server must still be alive, zero crashes in log, and both indexes verify clean
alive=$(sql stc "SELECT count(*) FROM facts_tbl" 2>/dev/null || echo "DEAD")
check "server survived termination churn with exact row count" test "$alive" = "6000"

chk_tbl=$(sql stc "SELECT count(*) FROM sift.check('facts_tbl')" 2>/dev/null || echo "ERR")
check "sift.check(facts_tbl) = 0 after churn" test "$chk_tbl" = "0"

chk_sc=$(sql stc "SELECT count(*) FROM sift.check('facts_scoped_idx')" 2>/dev/null || echo "ERR")
check "sift.check(facts_scoped_idx) = 0 after churn" test "$chk_sc" = "0"

# Deterministic regression: FATAL (pg_terminate_backend) after uncommitted FSM allocs must still trigger orphan sweep
sess_open stc leak
sess_say leak "SET application_name = 'stc_leak'; BEGIN; SELECT sift._test_f2_alloc('facts_scoped_idx', 4); SELECT sift._test_f2_meta_alloc('facts_scoped_idx'); \\echo alloc_done"
wait_for "grep -q '^alloc_done$' $D/leak.out" 10
sql stc "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND application_name = 'stc_leak'" >/dev/null 2>&1 || true
sess_close leak 2>/dev/null || true
chk_leak=$(sql stc "SELECT count(*) FROM sift.check('facts_scoped_idx')" 2>/dev/null || echo "ERR")
check "sift.check(facts_scoped_idx) = 0 after FATAL with uncommitted FSM allocs" test "$chk_leak" = "0"

# Clean fast shutdown must finish promptly (no bgworker SIGSEGV / 120s shutdown hang)
t0=$(date +%s)
node_stop stc || bail "node_stop failed"
t1=$(date +%s)
stop_secs=$((t1 - t0))
check "fast shutdown completed promptly (${stop_secs}s <= 15s)" test "$stop_secs" -le 15

crashes=$(grep -cE 'SIGSEGV|was terminated by signal (11|6)|TRAP:|PANIC:' "$D/postgres.log" 2>/dev/null || true)
check "zero SIGSEGV/TRAP/PANIC in server log" test "${crashes:-0}" -eq 0
