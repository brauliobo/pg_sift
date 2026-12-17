#!/usr/bin/env bash
# A lagging async physical standby must NEVER throttle primary maintenance WAL rate,
# halve step budgets, or defer P2/P3 maintenance (L2 compaction, derived refresh),
# while keeping safety fences (replay_floor, standby_conflicts tail protection) intact.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10

node_init primary 2 "wal_level = replica
max_wal_senders = 4
wal_keep_size = 256MB
synchronous_standby_names = ''
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.standby_conflicts = on
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.test_limits = 'f2_granule_rows=512'"
node_start primary || bail "primary start failed"

sql primary "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE facts (id int, grp int, val int)" \
	"INSERT INTO facts SELECT g, g % 16, g % 100 FROM generate_series(1, 8000) g" \
	"CREATE INDEX facts_ix ON facts USING sift_col (id, grp, val)" \
	"CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'async')" \
	>/dev/null || bail "setup failed"

# Connect an async streaming standby.
node_clone primary standby 3 "shared_preload_libraries = 'pg_sift'
hot_standby_feedback = off
wal_receiver_status_interval = 1s"
node_start standby || bail "standby start failed"
catchup primary standby || bail "standby did not catch up"

out=$(sql primary "SELECT state, sync_state FROM pg_stat_replication")
check "async standby is connected and streaming" test "$out" == "streaming|async"

# Pause WAL replay on the async standby and generate > 64 MiB of real WAL lag on primary
# (exceeding both SIFT_STANDBY_SLOW_LAG = 16 MiB and SIFT_STANDBY_DEFER_LAG = 64 MiB).
sql standby "SELECT pg_wal_replay_pause()" >/dev/null || bail "replay pause failed"
sql primary "SELECT count(*) FROM (SELECT pg_logical_emit_message(true, 'rc11_lag', repeat('x', 1048576)) FROM generate_series(1, 72)) s" \
	>/dev/null || bail "WAL lag generation failed"

lag_ready() {
	local lag
	lag=$(sql primary "SELECT coalesce(pg_wal_lsn_diff(pg_current_wal_insert_lsn(), replay_lsn)::bigint, 0) FROM pg_stat_replication LIMIT 1")
	((lag >= 67108864))
}
wait_for lag_ready 30 || bail "async standby replay lag did not exceed 64 MiB"

# 1. Primary maintenance WAL rate and F2 step budget stay at full unthrottled ceilings.
wal_rate=$(sql primary "SELECT sift._test_pacer_wal_rate()")
check "lagging async standby does not halve or cap primary maintenance WAL rate ($wal_rate KiB/s)" test "$wal_rate" -eq 8192

step_budget=$(sql primary "SELECT sift._test_f2_step_budget()")
check "lagging async standby does not halve F2 step budget ($step_budget B)" test "$step_budget" -eq 67108864

# 2. Trigger P0/P1 L0 compaction, P2 L2 compaction, and P2 sift_preagg derived refresh while async standby is lagged > 64 MiB.
for b in 1 2 3 4; do
	sql primary "INSERT INTO facts SELECT 8000 + $b * 2000 + g, g % 16, g % 100 FROM generate_series(1, 2000) g" >/dev/null || bail "batch insert $b failed"
done
# Enqueue explicit P2 compact_l2 (SIFT_MK_COMPACT_L2 = 11) in addition to automatic L0 and derived_refresh jobs.
sql primary "SELECT sift._test_maint_enqueue('facts_ix'::regclass::oid, 11)" >/dev/null || bail "enqueue compact_l2 failed"

queue_drained() {
	[[ $(sql primary "SELECT count(*) FROM sift_internal.maint_queue()") == 0 ]]
}
check "L0 compaction, P2 L2 compaction, and derived_refresh drain while async standby lags > 64 MiB" \
	wait_for queue_drained 30

preagg_caught_up() {
	[[ $(sql primary "SELECT maint_due FROM sift.status('facts_pa')") == '' ]]
}
check "sift_preagg refresh completes while async standby lags > 64 MiB" \
	wait_for preagg_caught_up 30

standby_lag_skips=$(sql primary "SELECT count(*) FROM sift.activity(true) WHERE last_skip = 'standby_lag'")
check "zero standby_lag deferrals recorded with lagging async standby" test "$standby_lag_skips" -eq 0

diff_cnt=$(sql primary "SET sift.enable_agg = off;
	CREATE TEMP TABLE exp AS SELECT grp, sum(val) AS s, count(*) AS c FROM facts GROUP BY grp;
	SET sift.enable_agg = on;
	SET sift.agg_force = on;
	SELECT count(*) FROM (
		(SELECT grp, sum(val) AS s, count(*) AS c FROM facts GROUP BY grp)
		EXCEPT ALL TABLE exp
	) d" | tail -1)
check "sift_preagg answers match stock PostgreSQL after refresh under async lag" test "$diff_cnt" == "0"

# 3. Safety fences remain intact across async standbys when sift.standby_conflicts = on.
tail_pol=$(sql primary "SELECT tail_policy FROM sift_internal.shrink_detail('facts_ix')")
check "standby_conflicts=on still sets tail_policy=standby_deferred for async standby" test "$tail_pol" == "standby_deferred"

sql primary "SELECT sift._test_f2_extend_file('facts_ix', (SELECT relation_blocks + 32 FROM sift.space('facts_ix')))" >/dev/null || bail "extend failed"
veto=$(sql primary "SELECT lock_skipped = false AND blocks_truncated = 0 AND file_blocks > high_water FROM sift._test_f2_tail_shrink('facts_ix')")
check "tail_shrink OS truncation remains vetoed under async standby with standby_conflicts=on" test "$veto" == "t"

# Resume async standby replay and verify clean catchup, query parity, and sift.check.
sql standby "SELECT pg_wal_replay_resume()" >/dev/null || bail "replay resume failed"
catchup primary standby || bail "standby did not catch up after resume"

check "standby replays cleanly with full query parity and passes sift.check" \
	test "$(sql standby "SET enable_seqscan = off" "SELECT count(*), sum(val) FROM facts WHERE id > 0")" == \
	     "$(sql primary "SET enable_seqscan = off" "SELECT count(*), sum(val) FROM facts WHERE id > 0")" \
	-a "$(sql primary "SELECT count(*) FROM sift.check('facts_ix', true)")" == "0"

finish
