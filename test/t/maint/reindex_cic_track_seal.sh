#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9
node_init cic 1 "autovacuum = off
sift.async_maintenance = on
sift.test_create_format1 = off
sift.max_maint_workers = 2"
node_start cic || bail "start failed"
sql cic "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE TABLE t (id int PRIMARY KEY, amount int)" \
	"INSERT INTO t SELECT i, i FROM generate_series(1, 2000) i" \
	"CREATE INDEX t_col ON t USING sift_col (id, amount) WITH (track_changes = 'id')" >/dev/null || bail "setup failed"

check "reindex with workers seals the replacement" test "$(sql cic "REINDEX INDEX CONCURRENTLY t_col" \
	"SELECT heap_free FROM sift.col_tracking('t_col')")" = t
sql cic "ALTER SYSTEM SET sift.max_maint_workers = 0" "SELECT pg_reload_conf()" >/dev/null
workers_disabled() { [[ $(sql cic "SELECT last_skip FROM sift.activity() WHERE kind = 'summary'") == workers_disabled ]]; }
wait_for workers_disabled 15 || bail "worker setting was not reloaded"
check "reindex with zero workers seals the replacement" test "$(sql cic "REINDEX INDEX CONCURRENTLY t_col" \
	"SELECT heap_free FROM sift.col_tracking('t_col')")" = t
check "the replacement hears deletes" test "$(sql cic "DELETE FROM t WHERE id = 1000" \
	"SET enable_seqscan = off" "SELECT sum(amount) FROM t WHERE id > 0")" = 2000000
check "the queue has no temporary index or outstanding heap probe" test "$(sql cic \
	"SELECT count(*) FROM sift.activity() WHERE relation::text LIKE '%ccnew%' OR job = 'track_probe'")" = 0
tap_tx_hold cic old "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT pg_current_snapshot()"
sql cic "CREATE INDEX pinned_col ON t USING sift_col (id, amount) WITH (track_changes = 'id')" >/dev/null || bail "pinned index setup failed"
PGAPPNAME=sift_cic_pinned sql cic "REINDEX INDEX CONCURRENTLY pinned_col" >"$(dir cic)/reindex.out" 2>&1 &
reindex_pid=$!
waiting_for_swap() { [[ $(sql cic "SELECT count(*) FROM pg_stat_progress_create_index p JOIN pg_stat_activity a USING (pid)
	WHERE a.application_name = 'sift_cic_pinned' AND p.phase = 'waiting for old snapshots'") == 1 ]]; }
wait_for waiting_for_swap 20 || bail "reindex did not wait for the old snapshot"
check "validation leaves the replacement probed and unsealed while the old snapshot is held" test "$(sql cic \
	"SELECT sift._test_f2_state_flags('pinned_col_ccnew') & 40")" = 32
tap_tx_release old
wait "$reindex_pid" || bail "pinned reindex failed"
check "swap seals the replacement after the old snapshot clears" test "$(sql cic \
	"SELECT sift._test_f2_state_flags('pinned_col') & 40")" = 40

sql cic "CREATE INDEX CONCURRENTLY t_other ON t USING sift_col (id, amount) WITH (track_changes = 'id')" \
	"CREATE FUNCTION track_read(regclass, boolean) RETURNS bigint
	 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_track_read'" \
	"CREATE FUNCTION hold_meta(regclass, bigint) RETURNS void
	 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_hold_track_meta'" >/dev/null || bail "micro-seal setup failed"
check "a concurrent create leaves a probed index for the inline seal" test "$(sql cic \
	"SELECT sift._test_f2_state_flags('t_other') & 40")" = 32
tap_tx_hold cic gate "SELECT pg_advisory_lock(41000)"
sql cic "SELECT hold_meta('t_other', 41000)" >"$(dir cic)/held-meta.out" 2>&1 &
holder_pid=$!
tap_tx_wait_blocked cic || bail "metapage holder did not reach the gate"
blocked_read=$(sql cic "SET statement_timeout = '1s'" "SELECT track_read('t_other', false)") # timeout-ok: a blocking metapage read fails the test
check "the inline read returns unsealed within 50 us while the metapage is locked" \
	test "${blocked_read:-0}" -lt 0 -a "${blocked_read:-0}" -ge -50
diag "metapage locked sample: ${blocked_read:-0} (negative elapsed us plus one means unsealed)"
tap_tx_release gate
wait "$holder_pid" || bail "metapage holder failed"
sealed_read=$(sql cic "SELECT triggers FROM sift.col_tracking('t_other')" "SELECT track_read('t_other', true)" | tail -1)
check "the first reader seals and repeated micro-seals have a median under 50 us" test "$sealed_read" -gt 0 -a "$sealed_read" -le 50
diag "inline seal median: $sealed_read (elapsed us plus one)"
finish
