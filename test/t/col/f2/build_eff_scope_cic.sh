#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 13
node_init cic 0 "wal_level = replica
autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 0
maintenance_work_mem = '64MB'
max_wal_size = '256MB'"
node_start cic || bail "start failed"
D=$(dir cic)

sql cic "CREATE EXTENSION pg_sift_test CASCADE" "CREATE EXTENSION pg_walinspect" \
	"CREATE TABLE pairs (member int NOT NULL, tenant int NOT NULL, label text NOT NULL DEFAULT 'scope', PRIMARY KEY (member, tenant))" \
	"INSERT INTO pairs (member, tenant) SELECT g, g % 64 FROM generate_series(1, 400000) g" \
	"SET sift.test_create_format1 = on" \
	"CREATE INDEX pairs_col ON pairs USING sift_col (member, tenant) WITH (track_changes = 'ctid')" \
	"SET sift.test_create_format1 = off" \
	"CREATE TABLE facts (id int PRIMARY KEY, member int NOT NULL, day date, kind int, amount int, active bool)
		USING sift_table WITH (parallel_workers = 2)" \
	"SELECT sift._test_f2_split_many('facts', 1, NULL, 7, 4096)" \
	"INSERT INTO facts SELECT g, g % 1024 + 1, date '2025-01-01' + g % 120, g % 4, g % 97, g % 7 <> 0
		FROM generate_series(1, 32768) g" \
	"VACUUM (FREEZE, ANALYZE) facts, pairs" \
	"CREATE TABLE seed_facts (member int NOT NULL, amount int)" \
	"INSERT INTO seed_facts VALUES (1, 1)" \
	"CREATE INDEX seed_scope ON seed_facts USING sift_col (member, amount)
		WITH (scope = 'tenant: member -> pairs(member, tenant) using pairs_pkey')" \
	"SELECT pg_stat_force_next_flush()" \
	"SELECT pg_stat_reset_single_table_counters('facts'::regclass)" >/dev/null || bail "setup failed"

sess_open cic snapshot
sess_say snapshot "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SELECT pg_current_snapshot(); SELECT 'pinned';"
wait_for "grep -qx pinned '$D/snapshot.out'" 10 || bail "snapshot was not pinned"

G=6700
sess_open cic gate
sess_say gate "SELECT pg_advisory_lock($((G + $(phase SIFT_TEST_PHASE_COL_BUILD_SCAN)))); SELECT 'held';"
wait_for "grep -qx held '$D/gate.out'" 30 || bail "scope build gate was not held"

start_lsn=$(sql cic "SELECT pg_current_wal_insert_lsn()")
sess_open cic build
sess_say build "\\set ON_ERROR_STOP on"
sess_say build "SET application_name = 'scope_cic'; SET sift.test_phase_gate = $G; SET sift.test_par_workers = 0;" \
	"CREATE INDEX CONCURRENTLY facts_scope ON facts USING sift_scope (member, day)
		WITH (pairs = 'pairs(member, tenant) using pairs_pkey',
			dims = 'kind', measures = 'amount', ring_cols = 'id, kind, amount', topk = 16, refresh = 'manual')
		WHERE active;" \
	"SELECT 'workers|' || current_setting('sift.test_par_workers'); SELECT 'built';"

scope_workers_wait() {
	[[ $(sql cic "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'scope_cic'
		AND backend_type = 'parallel worker' AND wait_event = 'advisory'") -ge 2 ]]
}
wait_for scope_workers_wait 60 || bail "parallel scope workers did not reach the scan gate: $(tail -12 "$D/build.out")"

sql cic "SET lock_timeout = '2s'" "INSERT INTO facts VALUES (32769, 1, '2025-08-01', 1, 999, true)" >"$D/facts-writer.out" 2>&1 & fact_writer=$! # timeout-ok: the gated build must allow fact writes.
sql cic "SET lock_timeout = '2s'" "INSERT INTO pairs (member, tenant) VALUES (2, 1)" >"$D/pairs-writer.out" 2>&1 & pair_writer=$! # timeout-ok: the gated build uses an established journal and must allow pair writes.
check "CIC allows fact writes within lock_timeout" wait "$fact_writer"
check "CIC allows pair writes within lock_timeout" wait "$pair_writer"
sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_TEST_PHASE_COL_BUILD_SCAN))));"
sess_close gate

old_snapshot_wait() {
	[[ $(sql cic "SELECT EXISTS (SELECT FROM pg_stat_progress_create_index WHERE relid = 'facts'::regclass
		AND command = 'CREATE INDEX CONCURRENTLY' AND phase = 'waiting for old snapshots')") == t ]]
}
wait_for old_snapshot_wait 30 || bail "CIC did not reach the snapshot wait: $(tail -12 "$D/build.out")"

sess_say snapshot "COMMIT;"
sess_close snapshot
wait_for "grep -qx built '$D/build.out'" 30 || bail "CIC failed: $(tail -12 "$D/build.out")"
sess_close build

workers=$(sed -n 's/^workers|//p' "$D/build.out")
parts=$(sql cic "SELECT count(*) FROM sift.parts('facts_scope')")
bytes=$(sql cic "SELECT pg_relation_size('facts_scope')")
base_bytes=$(sql cic "SELECT pg_relation_size('facts')")
end_lsn=$(sql cic "SELECT pg_logical_emit_message(true, 'facts', 'scope built')")
wal=$(sql cic "SELECT coalesce(sum(record_length), 0) FROM (
	SELECT DISTINCT start_lsn, record_length FROM pg_get_wal_block_info('$start_lsn', '$end_lsn', false)
	WHERE relfilenode = pg_relation_filenode('facts_scope')
		AND reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
) records")
scans=$(sql cic "SELECT seq_scan FROM pg_stat_user_tables WHERE relid = 'facts'::regclass")
diag "workers=$workers parts=$parts bytes=$bytes base_bytes=$base_bytes wal_bytes=$wal fact_seq_scans=$scans"
check "CIC launches at least two scope workers" test "$workers" -ge 2
check "CIC packs scope into at most 64 parts" test "$parts" -ge 1 -a "$parts" -le 64
check "CIC scope size is at most 1.60 times the base size" test "$((bytes * 100))" -le "$((base_bytes * 160))"
check "CIC scope WAL is at most 1.60 times the index size" test "$wal" -ge 1 -a "$((wal * 100))" -le "$((bytes * 160))"
check "CIC scans no fact heap sequentially" test "$scans" -eq 0
check "CIC validates the index" test "$(sql cic "SELECT indisready AND indisvalid FROM pg_index WHERE indexrelid = 'facts_scope'::regclass")" = t

query="SELECT count(*), sum(f.amount) FROM facts f JOIN pairs p USING (member) WHERE f.active AND p.tenant = 1"
scope_plan=$(sql cic "SET sift.agg_force = on" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) $query")
check "CIC uses the scope summary" grep -q 'Scope Source: Stored summary' <<<"$scope_plan"
check "CIC scope agrees with the heap and sees both writes" 	test "$(sql cic "SET sift.agg_force = on" "$query")" = "$(sql cic "SET sift.enable_agg = off; SET sift.enable_scan = off" "$query")"
check "CIC scope passes sift.check" test "$(sql cic "SELECT count(*) FROM sift.check('facts_scope', true)")" -eq 0
# The heap exceeds the pair-map budget and the member-leading partial index supplies no rows.
empty=$(sql cic "CREATE INDEX pairs_empty ON pairs (member, label) WHERE member < 0" \
	"SET sift.test_par_workers = 0" \
	"CREATE INDEX facts_empty ON facts USING sift_scope (member, day)
		WITH (pairs = 'pairs(member, label) using pairs_empty', dims = 'kind', measures = 'amount', refresh = 'manual')
		WHERE active" \
	"SELECT current_setting('sift.test_par_workers')::int >= 2 AND (sift._test_f2_scope_build_stats(false)).last_mode = 'parallel'")
check "replica WAL allows a parallel build with an empty pairs probe" test "$?|$empty" = '0|t'
check "empty probed scope passes sift.check" test "$(sql cic "SELECT count(*) FROM sift.check('facts_empty', true)")" -eq 0
finish
