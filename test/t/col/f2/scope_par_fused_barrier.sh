#!/usr/bin/env bash
# tap: pooled
# Verifies Phase 3 parallel scope merge barrier in fused ranged CREATE INDEX
# and CREATE INDEX CONCURRENTLY (Format 2.0):
#   1. Parallel fused builds with max_parallel_maintenance_workers = 2, 3, 4
#      (single-scope and dual-scope) activate the Phase 3 barrier (DEBUG1),
#      produce exact key/ring parity vs serial (0 workers) AND bit-for-bit
#      identical digests vs serial rebuild on the same parts, zero
#      reread_granules, 0 EXCEPT ALL diffs vs PG SeqScan, pg_ls_tmpdir() = 0,
#      and sift.check(idx, true) = 0.
#   2. Parallel fused CREATE INDEX CONCURRENTLY with 3 workers activates Phase 3
#      and flips the prebuilt summary cleanly.
#   3. Canceling the leader (pg_cancel_backend) while 4 workers are parked inside
#      the Phase 3 barrier (held at SIFT_F2_GATE_SCOPE = GATE + 13) aborts
#      without deadlock, leaks 0 temp files, and a retry build succeeds cleanly.
#   4. Terminating a parallel worker (pg_terminate_backend) while parked inside
#      the Phase 3 barrier propagates the failure cleanly without deadlock or
#      crashes, leaks 0 temp files, and a retry build succeeds cleanly.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 20
node_init pfb 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
max_parallel_workers_per_gather = 0"
node_start pfb || bail "start failed"

psql_run() {
	psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock pfb)" -p "$(port pfb)" -U postgres -d "$(node_db pfb)" "$@"
}

sql pfb "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

sql pfb \
	"CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO entity_groups SELECT e, 1 + (e * 31 + j * 13) % 32 FROM generate_series(1, 2000) e, generate_series(0, 2) j WHERE j <= e % 3 ON CONFLICT DO NOTHING" \
	"CREATE TABLE entity_regions (entity_id int NOT NULL, region_id int NOT NULL, PRIMARY KEY (entity_id, region_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO entity_regions SELECT e, 1 + (e * 17) % 16 FROM generate_series(1, 2000) e" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, metric int NOT NULL, payload text NOT NULL) WITH (autovacuum_enabled = false, parallel_workers = 4)" \
	"INSERT INTO facts SELECT i, 1 + ((i::int8 * 7919) % 2000)::int, timestamptz '2025-01-01 00:00:00+00' + i * interval '2 minutes', i % 1000, md5(i::text) FROM generate_series(1, 120000) i" \
	"VACUUM (FREEZE, ANALYZE) facts, entity_groups, entity_regions" >/dev/null || bail "setup failed"

D=$(dir pfb)

# 1. Serial baseline cubes & Top-K checksum (max_parallel_maintenance_workers = 0)
psql_run <<-SQL >"$D/serial.out" 2>"$D/serial.err" || bail "serial build failed"
	SET TimeZone = 'UTC';
	SET jit = off;
	SET client_min_messages = warning;
	SET maintenance_work_mem = '4MB';
	SET max_parallel_maintenance_workers = 0;
	CREATE INDEX facts_s0 ON facts USING sift_col (id, entity_id, event_date, metric, payload)
		WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
	SELECT 'KEYS|' || md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || coalesce(time_max::text, '') || ':' || sums::text, '|' ORDER BY scope_key))
		FROM sift._test_f2_scope_keys('facts_s0', 0);
	SELECT 'NEWEST|' || md5(string_agg(k || ':' || sift._test_f2_scope_latest('facts_s0', 0, k, 32)::text, ',' ORDER BY k))
		FROM generate_series(1, 32) k;
	DROP INDEX facts_s0;
SQL

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }
parse_kv() { sed -n "s/.*$1=\([0-9]*\).*/\1/p" <<<"$2" | tail -n 1; }

serial_out=$(cat "$D/serial.out")
base_keys=$(parse_val KEYS "$serial_out")
base_newest=$(parse_val NEWEST "$serial_out")
check "serial baseline cubes and rings established" test -n "$base_keys" -a -n "$base_newest"

# 2. Parallel fused CREATE INDEX across max_parallel_maintenance_workers = 2, 3, 4
for w in 2 3 4; do
	psql_run <<-SQL >"$D/par_${w}.out" 2>"$D/par_${w}.err" || bail "parallel build w=$w failed"
		SET TimeZone = 'UTC';
		SET jit = off;
		SET client_min_messages = debug1;
		SET maintenance_work_mem = '4MB';
		SET min_parallel_table_scan_size = 0;
		SET max_parallel_maintenance_workers = ${w};
		CREATE INDEX facts_p${w} ON facts USING sift_col (id, entity_id, event_date, metric, payload)
			WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
		SET client_min_messages = warning;
		SELECT 'WORKERS|' || workers_launched FROM sift._test_build_stats();
		SELECT 'DIGEST|' || sift._test_f2_scope_digest('facts_p${w}', 0);
		SELECT 'KEYS|' || md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || coalesce(time_max::text, '') || ':' || sums::text, '|' ORDER BY scope_key))
			FROM sift._test_f2_scope_keys('facts_p${w}', 0);
		SELECT 'NEWEST|' || md5(string_agg(k || ':' || sift._test_f2_scope_latest('facts_p${w}', 0, k, 32)::text, ',' ORDER BY k))
			FROM generate_series(1, 32) k;
		SELECT 'INFO|' || sift._test_f2_scope_info('facts_p${w}', 0);
		SELECT 'CHECK|' || count(*) FROM sift.check('facts_p${w}', true);
		SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
		SET max_parallel_maintenance_workers = 0;
		SET maintenance_work_mem = '64MB';
		SELECT sift._test_f2_scope_rebuild('facts_p${w}') \g /dev/null
		SELECT 'REBUILD_DIGEST|' || sift._test_f2_scope_digest('facts_p${w}', 0);
		DROP INDEX facts_p${w};
	SQL
	out=$(cat "$D/par_${w}.out")
	info=$(parse_val INFO "$out")
	diag "w=${w}: workers=$(parse_val WORKERS "$out") fused=$(parse_kv fused "$info") reread=$(parse_kv reread_granules "$info") srcs=$(parse_kv fused_sources "$info") peak=$(parse_kv merge_peak_bytes "$info")B tmp=$(parse_val TMPDIR "$out") chk=$(parse_val CHECK "$out")"
	check "w=${w}: Phase 3 parallel scope merge barrier activated in DEBUG1" \
		grep -q "sift scope fused parallel merge: scope 0, participants=" "$D/par_${w}.err"
	check "w=${w}: digest matches serial rebuild, cubes/rings match baseline, reread=0, check=0, tmpdir=0" \
		test "$(parse_val WORKERS "$out")" -ge 1 \
		-a "$(parse_val DIGEST "$out")" = "$(parse_val REBUILD_DIGEST "$out")" \
		-a "$(parse_val KEYS "$out")" = "$base_keys" \
		-a "$(parse_val NEWEST "$out")" = "$base_newest" \
		-a "$(parse_kv fused "$info")" -ge 1 \
		-a "$(parse_kv reread_granules "$info")" -eq 0 \
		-a "$(parse_val CHECK "$out")" -eq 0 \
		-a "$(parse_val TMPDIR "$out")" -eq 0
done

# 3. Dual-scope parallel fused build with 4 workers + exact SeqScan parity
psql_run <<-SQL >"$D/dual.out" 2>"$D/dual.err" || bail "dual-scope build failed"
	SET TimeZone = 'UTC';
	SET jit = off;
	SET client_min_messages = debug1;
	SET maintenance_work_mem = '4MB';
	SET min_parallel_table_scan_size = 0;
	SET max_parallel_maintenance_workers = 4;
	CREATE INDEX facts_dual ON facts USING sift_col (id, entity_id, event_date, metric, payload)
		WITH (key_order = 'entity_id, id',
			  scope = 'group_id: entity_id -> entity_groups(entity_id, group_id); region_id: entity_id -> entity_regions(entity_id, region_id)');
	SET client_min_messages = warning;
	SELECT 'KEYS0|' || md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || coalesce(time_max::text, '') || ':' || sums::text, '|' ORDER BY scope_key))
		FROM sift._test_f2_scope_keys('facts_dual', 0);
	SELECT 'CHECK|' || count(*) FROM sift.check('facts_dual', true);
	SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
	CREATE TEMP TABLE _s_res AS
	SELECT r.region_id, count(*) AS c, sum(f.metric) AS s
	FROM facts f JOIN entity_regions r ON r.entity_id = f.entity_id
	WHERE r.region_id IN (1, 5, 11) GROUP BY 1 ORDER BY 1;
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	SET enable_indexscan = off;
	SET enable_bitmapscan = off;
	SET enable_indexonlyscan = off;
	CREATE TEMP TABLE _b_res AS
	SELECT r.region_id, count(*) AS c, sum(f.metric) AS s
	FROM facts f JOIN entity_regions r ON r.entity_id = f.entity_id
	WHERE r.region_id IN (1, 5, 11) GROUP BY 1 ORDER BY 1;
	SELECT 'DIFF|' ||
		((SELECT count(*) FROM (SELECT * FROM _s_res EXCEPT ALL SELECT * FROM _b_res) x) +
		 (SELECT count(*) FROM (SELECT * FROM _b_res EXCEPT ALL SELECT * FROM _s_res) y));
	DROP INDEX facts_dual;
SQL
dual_out=$(cat "$D/dual.out")
check "dual-scope w=4: Phase 3 activated for both scopes 0 and 1" \
	bash -c 'grep -q "sift scope fused parallel merge: scope 0," "$1" && grep -q "sift scope fused parallel merge: scope 1," "$1"' _ "$D/dual.err"
check "dual-scope w=4: keys0 matches, diff=0, check=0, tmpdir=0" \
	test "$(parse_val KEYS0 "$dual_out")" = "$base_keys" \
	-a "$(parse_val DIFF "$dual_out")" -eq 0 \
	-a "$(parse_val CHECK "$dual_out")" -eq 0 \
	-a "$(parse_val TMPDIR "$dual_out")" -eq 0

# 4. Parallel fused CREATE INDEX CONCURRENTLY with 3 workers
psql_run <<-SQL >"$D/cic.out" 2>"$D/cic.err" || bail "CIC build failed"
	SET TimeZone = 'UTC';
	SET jit = off;
	SET client_min_messages = debug1;
	SET maintenance_work_mem = '4MB';
	SET min_parallel_table_scan_size = 0;
	SET max_parallel_maintenance_workers = 3;
	CREATE INDEX CONCURRENTLY facts_cic ON facts USING sift_col (id, entity_id, event_date, metric, payload)
		WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
	SET client_min_messages = warning;
	SELECT 'KEYS|' || md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || coalesce(time_max::text, '') || ':' || sums::text, '|' ORDER BY scope_key))
		FROM sift._test_f2_scope_keys('facts_cic', 0);
	SELECT 'NEWEST|' || md5(string_agg(k || ':' || sift._test_f2_scope_latest('facts_cic', 0, k, 32)::text, ',' ORDER BY k))
		FROM generate_series(1, 32) k;
	SELECT 'INFO|' || sift._test_f2_scope_info('facts_cic', 0);
	SELECT 'CHECK|' || count(*) FROM sift.check('facts_cic', true);
	SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
	DROP INDEX facts_cic;
SQL
cic_out=$(cat "$D/cic.out")
cic_info=$(parse_val INFO "$cic_out")
check "CIC w=3: Phase 3 parallel scope merge barrier activated" \
	grep -q "sift scope fused parallel merge: scope 0, participants=" "$D/cic.err"
check "CIC w=3: cubes/rings match baseline, fused>=1, reread=0, check=0, tmpdir=0" \
	test "$(parse_val KEYS "$cic_out")" = "$base_keys" \
	-a "$(parse_val NEWEST "$cic_out")" = "$base_newest" \
	-a "$(parse_kv fused "$cic_info")" -ge 1 \
	-a "$(parse_kv reread_granules "$cic_info")" -eq 0 \
	-a "$(parse_val CHECK "$cic_out")" -eq 0 \
	-a "$(parse_val TMPDIR "$cic_out")" -eq 0

# 5. Cancel leader while 4 workers are parked inside Phase 3 barrier (SIFT_F2_GATE_SCOPE = GATE + 13)
GATE=7300
SCOPE_LOCK=$((GATE + $(phase SIFT_F2_GATE_SCOPE)))
tap_tx_hold pfb phase3_cancel "SELECT pg_advisory_lock($SCOPE_LOCK)"
psql_run -c "SET TimeZone = 'UTC'" \
	-c "SET jit = off" \
	-c "SET maintenance_work_mem = '4MB'" \
	-c "SET min_parallel_table_scan_size = 0" \
	-c "SET max_parallel_maintenance_workers = 4" \
	-c "SET sift.test_phase_gate = $GATE" \
	-c "CREATE INDEX facts_cancel ON facts USING sift_col (id, entity_id, event_date, metric, payload) WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)')" \
	>"$D/cancel.out" 2>"$D/cancel.err" &
builder_pid=$!

leader_pid=
worker_cnt=0
wait_for 'leader_pid=$(sql pfb "SELECT pid FROM pg_stat_activity WHERE backend_type = '\''client backend'\'' AND wait_event_type = '\''Lock'\'' AND wait_event = '\''advisory'\'' AND query LIKE '\''%facts_cancel%'\'' LIMIT 1" 2>/dev/null); [[ -n $leader_pid ]]' 30 || true
if [[ -n $leader_pid ]]; then
	worker_cnt=$(sql pfb "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'parallel worker' AND leader_pid = $leader_pid" 2>/dev/null || echo 0)
fi
diag "cancel test: leader_pid=${leader_pid:-none} workers_parked=$worker_cnt"
check "cancel: leader paused at Phase 3 barrier with active parallel workers ($worker_cnt)" \
	test -n "$leader_pid" -a "${worker_cnt:-0}" -ge 1

if [[ -n $leader_pid ]]; then
	sql pfb "SELECT pg_cancel_backend($leader_pid)" >/dev/null || true
fi
tap_tx_release phase3_cancel
wait "$builder_pid" && cancel_rc=0 || cancel_rc=$?
check "cancel: CREATE INDEX aborted cleanly without deadlock (rc=$cancel_rc)" test "$cancel_rc" -ne 0
check "cancel: no index left and pg_ls_tmpdir() = 0" \
	test "$(sql pfb "SELECT to_regclass('facts_cancel') IS NULL")" = t \
	-a "$(sql pfb "SELECT count(*) FROM pg_ls_tmpdir()")" -eq 0

# Retry after cancel succeeds cleanly
psql_run <<-SQL >"$D/retry_cancel.out" 2>"$D/retry_cancel.err" || bail "retry after cancel failed"
	SET TimeZone = 'UTC';
	SET jit = off;
	SET maintenance_work_mem = '4MB';
	SET min_parallel_table_scan_size = 0;
	SET max_parallel_maintenance_workers = 4;
	CREATE INDEX facts_cancel ON facts USING sift_col (id, entity_id, event_date, metric, payload)
		WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
	SELECT 'KEYS|' || md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || coalesce(time_max::text, '') || ':' || sums::text, '|' ORDER BY scope_key))
		FROM sift._test_f2_scope_keys('facts_cancel', 0);
	SELECT 'CHECK|' || count(*) FROM sift.check('facts_cancel', true);
	DROP INDEX facts_cancel;
SQL
check "cancel retry: cubes match baseline and check=0" \
	test "$(parse_val KEYS "$(cat "$D/retry_cancel.out")")" = "$base_keys" \
	-a "$(parse_val CHECK "$(cat "$D/retry_cancel.out")")" -eq 0

# 6. Terminate a worker while parked inside Phase 3 barrier
tap_tx_hold pfb phase3_term "SELECT pg_advisory_lock($SCOPE_LOCK)"
psql_run -c "SET TimeZone = 'UTC'" \
	-c "SET jit = off" \
	-c "SET maintenance_work_mem = '4MB'" \
	-c "SET min_parallel_table_scan_size = 0" \
	-c "SET max_parallel_maintenance_workers = 4" \
	-c "SET sift.test_phase_gate = $GATE" \
	-c "CREATE INDEX facts_term ON facts USING sift_col (id, entity_id, event_date, metric, payload) WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)')" \
	>"$D/term.out" 2>"$D/term.err" &
builder_pid=$!

leader_pid=
worker_pid=
wait_for 'leader_pid=$(sql pfb "SELECT pid FROM pg_stat_activity WHERE backend_type = '\''client backend'\'' AND wait_event_type = '\''Lock'\'' AND wait_event = '\''advisory'\'' AND query LIKE '\''%facts_term%'\'' LIMIT 1" 2>/dev/null); [[ -n $leader_pid ]]' 30 || true
if [[ -n $leader_pid ]]; then
	worker_pid=$(sql pfb "SELECT pid FROM pg_stat_activity WHERE backend_type = 'parallel worker' AND leader_pid = $leader_pid LIMIT 1" 2>/dev/null || true)
fi
diag "worker terminate test: leader_pid=${leader_pid:-none} worker_pid=${worker_pid:-none}"
check "worker-term: found leader and parked Phase 3 worker" test -n "$leader_pid" -a -n "$worker_pid"

if [[ -n $worker_pid ]]; then
	sql pfb "SELECT pg_terminate_backend($worker_pid)" >/dev/null || true
fi
tap_tx_release phase3_term
wait "$builder_pid" && term_rc=0 || term_rc=$?
check "worker-term: CREATE INDEX propagated worker error without deadlock (rc=$term_rc)" test "$term_rc" -ne 0
check "worker-term: no index left and pg_ls_tmpdir() = 0" \
	test "$(sql pfb "SELECT to_regclass('facts_term') IS NULL")" = t \
	-a "$(sql pfb "SELECT count(*) FROM pg_ls_tmpdir()")" -eq 0

# Retry after worker termination succeeds cleanly
psql_run <<-SQL >"$D/retry_term.out" 2>"$D/retry_term.err" || bail "retry after worker-term failed"
	SET TimeZone = 'UTC';
	SET jit = off;
	SET maintenance_work_mem = '4MB';
	SET min_parallel_table_scan_size = 0;
	SET max_parallel_maintenance_workers = 4;
	CREATE INDEX facts_term ON facts USING sift_col (id, entity_id, event_date, metric, payload)
		WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
	SELECT 'KEYS|' || md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || coalesce(time_max::text, '') || ':' || sums::text, '|' ORDER BY scope_key))
		FROM sift._test_f2_scope_keys('facts_term', 0);
	SELECT 'CHECK|' || count(*) FROM sift.check('facts_term', true);
	DROP INDEX facts_term;
SQL
check "worker-term retry: cubes match baseline and check=0" \
	test "$(parse_val KEYS "$(cat "$D/retry_term.out")")" = "$base_keys" \
	-a "$(parse_val CHECK "$(cat "$D/retry_term.out")")" -eq 0

sql pfb "DROP TABLE facts, entity_groups, entity_regions" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log pfb) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0

finish
