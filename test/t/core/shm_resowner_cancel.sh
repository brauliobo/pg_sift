#!/usr/bin/env bash
# Fast (<10s) deterministic regression gate for ResourceOwner DSA release under
# query cancellation (57014): Session A pins SHM manifest snapshots and SHM block
# cache entries inside REPEATABLE READ (via held cursors + active scans) while
# Session B forces new DSA segments beyond segment 0 and retires snapshots; then
# repeated pg_cancel_backend() triggers AbortTransaction -> ResourceOwnerReleaseInternal
# callbacks (snap_pin_release / bc_resowner_release) which must never hit
# [XX000] ERROR: ResourceOwnerEnlarge called after release started.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init rc 2 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.shared_cache_kb = 65536
shared_buffers = 32MB
max_connections = 40
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start rc || bail "start failed"
D=$(dir rc)

sql rc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "ext failed"

sql rc \
	"SET sift.format_version = '2.1';
	 CREATE TABLE facts_tbl (
	   id int PRIMARY KEY,
	   grp int NOT NULL,
	   v int NOT NULL,
	   metrics jsonb NOT NULL,
	   payload text NOT NULL
	 ) USING sift_table WITH (autovacuum_enabled = false);
	 INSERT INTO facts_tbl
	   SELECT i, 1 + (i - 1) % 16, i % 100,
	          jsonb_build_object('n', i % 50, 'tag', 't' || (i % 8)),
	          repeat(md5(i::text), 36)
	   FROM generate_series(1, 2500) i;
	 SELECT sift.promote('facts_tbl');

	 CREATE TABLE facts_col (
	   id int PRIMARY KEY,
	   grp int NOT NULL,
	   v int NOT NULL,
	   metrics jsonb NOT NULL,
	   payload text NOT NULL
	 ) WITH (autovacuum_enabled = false);
	 INSERT INTO facts_col
	   SELECT i, 1 + (i - 1) % 16, i % 100,
	          jsonb_build_object('n', i % 50, 'tag', 't' || (i % 8)),
	          repeat(md5(i::text), 36)
	   FROM generate_series(1, 2500) i;
	 CREATE INDEX facts_col_idx ON facts_col USING sift_col (id, grp, v, metrics, payload) WITH (key_order = 'grp, id');

	 CREATE TABLE facts_churn (
	   id int PRIMARY KEY,
	   grp int NOT NULL,
	   v int NOT NULL,
	   metrics jsonb NOT NULL,
	   payload text NOT NULL
	 ) USING sift_table WITH (autovacuum_enabled = false);
	 INSERT INTO facts_churn
	   SELECT i, 1 + (i - 1) % 32, i % 100,
	          jsonb_build_object('n', i % 50, 'k', md5((i * 7)::text)),
	          repeat(md5((i * 13)::text), 48)
	   FROM generate_series(1, 2000) i;
	 SELECT sift.promote('facts_churn');" \
	"VACUUM facts_col" \
	>/dev/null || bail "fixture setup failed"

init_counts=$(sql rc "SELECT (SELECT count(*) FROM facts_tbl) || '|' || (SELECT count(*) FROM facts_col)")
check "initial Format 2.1 fixture rows match (2500|2500)" test "$init_counts" = "2500|2500"

# Warm initial DSA segment 0 in manifest + block_cache
sql rc "SET sift.agg_force = on" \
	"SELECT count(*), sum(v) FROM facts_tbl; SELECT count(*), sum(v) FROM facts_col WHERE grp BETWEEN 1 AND 8;" \
	>/dev/null || bail "warmup failed"

# Spawn 3 Session-A readers that hold REPEATABLE READ cursors pinning manifest +
# block-cache entries in CurrentResourceOwner, plus active scans, ready to cancel.
pids=()
for w in 1 2 3; do
	(
		for iter in $(seq 1 12); do
			sql rc "SET application_name = 'rc_reader_$w'" "SET sift.agg_force = on" \
				"BEGIN ISOLATION LEVEL REPEATABLE READ;
				 DECLARE c_tbl CURSOR FOR SELECT id, grp, v, payload FROM facts_tbl WHERE grp BETWEEN 1 AND 16;
				 FETCH 1 FROM c_tbl;
				 DECLARE c_col CURSOR FOR SELECT id, grp, v, payload FROM facts_col WHERE grp BETWEEN 1 AND 16;
				 FETCH 1 FROM c_col;
				 SELECT count(*), sum(v) FROM facts_tbl WHERE grp = 1 + ($iter % 16);
				 SELECT count(*), sum(v) FROM facts_col WHERE grp = 1 + ($iter % 16);
				 SELECT pg_sleep(0.35);
				 COMMIT;" >/dev/null 2>&1 || true
		done
	) &
	pids+=($!)
done

# Session B: rapid wide-row INSERT/UPDATE + promote + scans to force new DSA
# segments beyond segment 0 and retire pinned manifest snapshots concurrently.
(
	for iter in $(seq 1 10); do
		lo=$((2500 + (iter - 1) * 150 + 1))
		hi=$((2500 + iter * 150))
		sql rc "SET application_name = 'rc_writer'" "SET sift.format_version = '2.1'" \
			"INSERT INTO facts_tbl
			   SELECT i, 1 + (i - 1) % 16, i % 100,
			          jsonb_build_object('n', i % 50, 'tag', 't' || (i % 8)),
			          repeat(md5((i + $iter)::text), 40)
			   FROM generate_series($lo, $hi) i;
			 UPDATE facts_tbl SET v = v + 1 WHERE id BETWEEN $(( (iter - 1) * 80 + 1 )) AND $(( iter * 80 ));
			 SELECT sift.promote('facts_tbl');
			 INSERT INTO facts_col
			   SELECT i, 1 + (i - 1) % 16, i % 100,
			          jsonb_build_object('n', i % 50, 'tag', 't' || (i % 8)),
			          repeat(md5((i + $iter)::text), 40)
			   FROM generate_series($lo, $hi) i;
			 UPDATE facts_col SET v = v + 1 WHERE id BETWEEN $(( (iter - 1) * 80 + 1 )) AND $(( iter * 80 ));
			 SELECT count(*), sum(length(payload)) FROM facts_churn WHERE grp = 1 + ($iter % 32);
			 SELECT count(*), sum(v) FROM facts_tbl;
			 SELECT count(*), sum(v) FROM facts_col;" \
			>/dev/null 2>&1 || true
	done
) &
pids+=($!)

# Repeatedly cancel active Session-A readers (57014) to drive AbortTransaction ->
# ResourceOwnerReleaseInternal -> snap_pin_release / bc_resowner_release.
cancelled=0
for round in $(seq 1 30); do
	sleep 0.08
	n=$(sql rc "SELECT count(*) FROM (SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND application_name LIKE 'rc_reader_%' AND state = 'active') t" 2>/dev/null || echo 0)
	cancelled=$((cancelled + ${n:-0}))
done

for p in "${pids[@]}"; do
	wait "$p" 2>/dev/null || true
done

check "cancelled active SHM-pinned readers under DSA growth (n=$cancelled >= 15)" test "$cancelled" -ge 15

# Zero ResourceOwnerEnlarge / XX000 / DSA attach / crash errors in server log
errs=$(grep -cE 'ResourceOwnerEnlarge|\[XX000\]|could not attach to dynamic shared area|SIGSEGV|was terminated by signal (11|6)|TRAP:|PANIC:' "$D/postgres.log" 2>/dev/null || true)
check "zero ResourceOwnerEnlarge/XX000/TRAP/PANIC in server log (got ${errs:-0})" test "${errs:-0}" -eq 0

# Structural integrity of both Format 2.1 relations
chk_tbl=$(sql rc "SELECT count(*) FROM sift.check('facts_tbl')" 2>/dev/null || echo "ERR")
check "sift.check(facts_tbl) = 0 after cancel churn" test "$chk_tbl" = "0"

chk_col=$(sql rc "SELECT count(*) FROM sift.check('facts_col_idx')" 2>/dev/null || echo "ERR")
check "sift.check(facts_col_idx) = 0 after cancel churn" test "$chk_col" = "0"

# 0-row differential parity vs PG SeqScan on facts_col and exact parity on facts_tbl
sift_col=$(sql rc "SET sift.agg_force = on" \
	"SELECT grp || '|' || count(*) || '|' || sum(v) || '|' || sum((metrics->>'n')::int) FROM facts_col GROUP BY grp ORDER BY grp")
pg_col=$(sql rc "SET enable_indexscan = off" "SET enable_bitmapscan = off" "SET sift.enable_agg = off" \
	"SELECT grp || '|' || count(*) || '|' || sum(v) || '|' || sum((metrics->>'n')::int) FROM facts_col GROUP BY grp ORDER BY grp")
tbl_cnt=$(sql rc "SELECT count(*) FROM facts_tbl")
col_cnt=$(sql rc "SELECT count(*) FROM facts_col")
check "0-row differential parity vs PG SeqScan (tbl=$tbl_cnt col=$col_cnt)" \
	test "$sift_col" = "$pg_col" -a "$tbl_cnt" = "$col_cnt" -a "$tbl_cnt" -gt 2500

# Drop tables and verify 0 leaked SHM manifest snapshots or block-cache bytes
sql rc "DROP TABLE facts_tbl, facts_col, facts_churn;" >/dev/null || bail "drop failed"
wait_for "[[ \$(sql rc \"SELECT sift._test_shm_manifest_stat('snaps_live')\") == 0 ]]" 5 || true
final_snaps=$(sql rc "SELECT sift._test_shm_manifest_stat('snaps_live')")
final_bytes=$(sql rc "SELECT coalesce(sum(used_bytes), 0) FROM sift.shared_memory() WHERE name IN ('sift_shm_block_cache', 'sift_shm_manifest')")
check "zero leaked SHM pins/bytes after DROP (snaps=$final_snaps bytes=$final_bytes)" \
	test "$final_snaps" = "0" -a "$final_bytes" = "0"

t0=$(date +%s)
node_stop rc || bail "node_stop failed"
t1=$(date +%s)
stop_secs=$((t1 - t0))
check "fast shutdown completed promptly (${stop_secs}s <= 15s)" test "$stop_secs" -le 15
