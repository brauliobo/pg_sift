#!/usr/bin/env bash
# Accurate standby horizon, tail_policy, and structured reclaim_blocker diagnostics:
# distinguishes safety_window from feedback_xmin and snapshot, suppresses false maint_workers_starved
# on standbys, and switches tail_policy between allowed, standby_deferred, and standby_horizon.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

ROWS=$(knob SIFT_RC9_POLICY_ROWS 60000 30000)
GRANULE_ROWS=$(knob SIFT_RC9_POLICY_GRANULE_ROWS 4096 2048)
plan 18

node_init primary 2 "wal_level = replica
max_wal_senders = 4
wal_keep_size = 256MB
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.standby_conflicts = on
sift.async_maintenance = on
sift.test_phase_gate = 48000
sift.test_limits = 'f2_granule_rows=$GRANULE_ROWS'"
node_start primary || bail "primary start failed"

sql primary "CREATE EXTENSION pg_sift" \
	"CREATE TABLE facts (id int, grp int, val int)" \
	"INSERT INTO facts SELECT g, g % 16, g % 100 FROM generate_series(1, $ROWS) g" \
	"CREATE INDEX facts_ix ON facts USING sift_col (id, grp, val)" >/dev/null || bail "setup failed"

out=$(sql primary "SELECT tail_policy, reclaim_blocker FROM sift_internal.shrink_detail('facts_ix')")
check "without a standby: tail_policy is allowed and reclaim_blocker is none" test "$out" == "allowed|none"

# Hold a local snapshot on primary while deleting rows so MVCC quarantine is blocked by snapshot.
P=$(dir primary)
sess_open primary snap_p
sess_say snap_p "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts; \\echo held"
wait_for "grep -q '^held$' '$P/snap_p.out'" 30 || bail "primary snapshot was not taken"
sql primary "DELETE FROM facts WHERE id BETWEEN 1 AND 5000" "VACUUM facts" >/dev/null || bail "primary delete+vacuum failed"
out=$(sql primary "SELECT tail_policy, reclaim_blocker FROM sift_internal.shrink_detail('facts_ix')")
check "local snapshot pins quarantine: reclaim_blocker is snapshot" test "$out" == "allowed|snapshot"
sess_say snap_p "COMMIT;"
sess_close snap_p
sql primary "VACUUM facts" >/dev/null || bail "vacuum after local snapshot failed"

# Connect a streaming standby AFTER the primary launcher has already been idle, with hot_standby_feedback off.
node_clone primary standby 3 "shared_preload_libraries = 'pg_sift'
hot_standby_feedback = off
wal_receiver_status_interval = 1s"
node_start standby || bail "standby start failed"
catchup primary standby || bail "standby did not catch up"

out=$(sql primary "SELECT tail_policy FROM sift_internal.shrink_detail('facts_ix')")
check "with streaming standby and standby_conflicts=on: tail_policy is standby_deferred" test "$out" == "standby_deferred"

out=$(sql standby "SELECT coalesce(sift_internal.maint_worker_blocker(), 'none'), EXISTS (SELECT 1 FROM sift.health() WHERE check_name = 'maint_workers_starved')")
check "standby suppresses false maint_workers_starved warning" test "$out" == "none|f"

out=$(sql standby "SELECT shared_preloaded, custom_wal_rmgr, in_recovery FROM sift_internal.runtime_capabilities()")
check "standby runtime_capabilities reports preloaded custom WAL and recovery" test "$out" == "t|t|t"

# Delete rows on primary with hot_standby_feedback=off: quarantine waits on safety_window, NOT hot_standby_feedback.
sql primary "DELETE FROM facts WHERE id BETWEEN 5001 AND 12000" "VACUUM facts" >/dev/null || bail "safety_window delete+vacuum failed"
out=$(sql primary "SELECT reclaim_blocker, coalesce((SELECT what FROM sift_internal.shrink_blocker('facts_ix') LIMIT 1), '') FROM sift_internal.shrink_detail('facts_ix')")
check "safety-window lag reports reclaim_blocker=safety_window without misattributing hot_standby_feedback" \
	bash -c '[[ "$1" == "safety_window|"* && "$1" == *"safety window"* && "$1" != *"hot_standby_feedback"* ]]' _ "$out"

# Disable standby_conflicts on primary and drain the safety-window quarantine before testing feedback_xmin.
sql primary "ALTER SYSTEM SET sift.standby_conflicts = off" "SELECT pg_reload_conf()" >/dev/null || bail "disable standby_conflicts failed"
wait_for "[[ \$(sql primary \"SHOW sift.standby_conflicts\") == off ]]" 15 || bail "standby_conflicts reload failed"
for _ in 1 2 3 4 5; do
	catchup primary standby || bail "drain safety_window catchup failed"
	sql primary "SELECT pg_current_xact_id()" "VACUUM facts" >/dev/null || bail "drain safety_window failed"
	[[ $(sql primary "SELECT quarantine_blocks = 0 FROM sift_internal.shrink_detail('facts_ix')") == t ]] && break
done

# Enable hot_standby_feedback on standby and hold a standby REPEATABLE READ snapshot before deleting,
# so DELETE/VACUUM retire blocks with safexid strictly newer than feedback_xmin (never pre-dating snap_s).
sql standby "ALTER SYSTEM SET hot_standby_feedback = on" "SELECT pg_reload_conf()" >/dev/null || bail "enable hot_standby_feedback failed"
S=$(dir standby)
sess_open standby snap_s
sess_say snap_s "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts; \\echo held"
wait_for "grep -q '^held$' '$S/snap_s.out'" 30 || bail "standby snapshot was not taken"
feedback_xmin() { sql primary "SELECT coalesce(xmin::text, 'none') FROM pg_replication_slots WHERE slot_name = 'standby'"; }
feedback_cleared() {
	[[ $(feedback_xmin) == none && $(sql primary "SELECT count(*) FROM pg_stat_replication WHERE backend_xmin IS NOT NULL") == 0 ]]
}
primary_replay_caught_up() {
	local lsn
	lsn=$(sql primary "SELECT pg_current_wal_insert_lsn()")
	catchup primary standby &&
		wait_for "[[ \$(sql primary \"SELECT coalesce(bool_and(replay_lsn >= '$lsn'), false) FROM pg_stat_replication WHERE state = 'streaming'\") == t ]]" 30
}
pinned() { [[ $(feedback_xmin) != none ]]; }
wait_for pinned 30 || bail "standby feedback xmin did not propagate"

sql primary "DELETE FROM facts WHERE id BETWEEN 12001 AND 20000" "VACUUM (TRUNCATE off) facts" >/dev/null || bail "feedback delete+vacuum failed"
out=$(sql primary "SELECT reclaim_blocker, coalesce((SELECT what FROM sift_internal.shrink_blocker('facts_ix') LIMIT 1), '') FROM sift_internal.shrink_detail('facts_ix')")
check "standby hot_standby_feedback xmin reports reclaim_blocker=feedback_xmin" \
	bash -c '[[ "$1" == "feedback_xmin|"* && "$1" == *"hot_standby_feedback"* ]]' _ "$out"

out=$(sql primary "SELECT tail_policy, reclaim_blocker FROM sift_internal.shrink_detail('facts_ix')")
check "with standby_conflicts=off and feedback pinned: tail_policy is standby_horizon and blocker is feedback_xmin" test "$out" == "standby_horizon|feedback_xmin"

# Release standby snapshot and feedback; advance XID and vacuum until quarantine drains cleanly.
sess_say snap_s "COMMIT;"
sess_close snap_s
sql standby "ALTER SYSTEM SET hot_standby_feedback = off" "SELECT pg_reload_conf()" >/dev/null
standby_setting standby hot_standby_feedback off || bail "disable hot_standby_feedback reload failed"
wait_for feedback_cleared 30 || bail "feedback xmin did not clear"
for _ in 1 2 3 4 5; do
	catchup primary standby || bail "drain catchup failed"
	out=$(sql primary "SELECT reclaim_blocker FROM sift_internal.shrink_detail('facts_ix')")
	[[ $out == none ]] && break
	sql primary "SELECT pg_current_xact_id()" "VACUUM facts" >/dev/null || bail "final vacuum failed"
done
catchup primary standby || bail "final drain catchup failed"
out=$(sql primary "SELECT reclaim_blocker FROM sift_internal.shrink_detail('facts_ix')")
check "releasing standby feedback clears reclaim_blocker" test "$out" == "none"

catchup primary standby || bail "final catchup failed"
check "standby query parity after policy transitions" \
	test "$(sql standby "SET enable_seqscan = off" "SELECT count(*), sum(val) FROM facts WHERE id > 0")" == "$(sql primary "SET enable_seqscan = off" "SELECT count(*), sum(val) FROM facts WHERE id > 0")"

# Grow facts with high-entropy val so the 120k-row part spans tens of data blocks regardless of
# granule size, and drain any pre-existing tail so reusable_blocks=0 before testing pinned quarantine + streaming veto.
sql primary "INSERT INTO facts SELECT g, g % 16, hashtext(g::text) & 2147483647 FROM generate_series(100001, 220000) g" >/dev/null || bail "grow facts for reuse test failed"
for _ in 1 2 3 4 5; do
	primary_replay_caught_up || bail "drain catchup before snap_s2 failed"
	sql primary "SELECT pg_current_xact_id()" "VACUUM facts" >/dev/null || bail "drain before snap_s2 failed"
	[[ $(sql primary "SELECT reusable_blocks = 0 AND pending_blocks = 0 AND relation_blocks = high_water FROM sift.space('facts_ix')") == t ]] && break
done
sql primary "CREATE EXTENSION IF NOT EXISTS pg_sift_test" >/dev/null || bail "pg_sift_test setup failed"
# Re-enable standby_conflicts before deleting and opening snap_s2 so background tail_shrink cannot race AccessExclusiveLock while snap_s2 is open.
sql primary "ALTER SYSTEM SET sift.standby_conflicts = on" "SELECT pg_reload_conf()" >/dev/null || bail "re-enable standby_conflicts failed"
wait_for "[[ \$(sql primary \"SHOW sift.standby_conflicts\") == on ]]" 15 || bail "standby_conflicts on reload failed"
sql primary "DELETE FROM facts WHERE id BETWEEN 110001 AND 219999" >/dev/null || bail "bulk delete failed"
catchup primary standby || bail "catchup after delete failed"
sql standby "ALTER SYSTEM SET hot_standby_feedback = on" "SELECT pg_reload_conf()" >/dev/null || bail "re-enable hot_standby_feedback failed"

sess_open standby snap_s2
sess_say snap_s2 "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts; \\echo held2"
wait_for "grep -q '^held2$' '$S/snap_s2.out'" 30 || bail "standby snapshot 2 was not taken"
wait_for pinned 30 || bail "standby feedback xmin 2 did not propagate"

# Compact while snap_s2 holds feedback_xmin (quarantining data blocks); global standby_conflicts=on stays active so streaming vetoes OS truncation.
compact_pinned() {
	sql primary "SET sift.standby_conflicts = off" "SELECT sift._test_f2_compact_step('facts_ix', 0, 2)" >/dev/null || return 1
	[[ $(sql primary "SELECT dead_rows = 0 AND pending_blocks >= 4 FROM sift.space('facts_ix')") == t ]]
}
wait_for compact_pinned 30 || bail "pinned quarantine did not populate"
sql standby "SELECT pg_wal_replay_pause()" >/dev/null || bail "replay pause failed"
size_pinned=$(sql primary "SELECT relation_blocks FROM sift.space('facts_ix')")
sql primary "VACUUM (TRUNCATE off) facts" >/dev/null || bail "vacuum while pinned failed"
sql standby "SELECT pg_wal_replay_resume()" >/dev/null || bail "replay resume failed"
catchup primary standby || bail "catchup after pause failed"

sess_say snap_s2 "SELECT count(*) FROM facts; \\echo alive2"
wait_for "grep -q '^alive2$' '$S/snap_s2.out'" 30 || bail "standby snapshot was cancelled"
size_streaming=$(sql primary "SELECT relation_blocks FROM sift.space('facts_ix')")
check "pinned reader survives replay catchup and streaming vetoes OS truncation even at zero lag" \
	test "$size_streaming" -ge "$size_pinned"

# Release pinned reader: horizons clear -> internal reuse succeeds while OS truncation remains vetoed.
sess_say snap_s2 "COMMIT;"
sess_close snap_s2
sql standby "ALTER SYSTEM SET hot_standby_feedback = off" "SELECT pg_reload_conf()" >/dev/null
standby_setting standby hot_standby_feedback off || bail "disable hot_standby_feedback 2 reload failed"
wait_for feedback_cleared 30 || bail "feedback xmin 2 did not clear"
primary_replay_caught_up || bail "catchup after feedback clear failed"
reclaim_reusable() {
	sql primary "SET sift.standby_conflicts = off" "SELECT pg_current_xact_id()" "SELECT sift._test_f2_reclaim('facts_ix')" >/dev/null || return 1
	reusable=$(sql primary "SELECT reusable_blocks FROM sift.space('facts_ix')")
	((reusable >= 4))
}
reusable=0
wait_for reclaim_reusable 30
sql primary "VACUUM facts" >/dev/null || bail "streaming vacuum after reclaim failed"
check "online internal reuse reclaims blocks under streaming standby once horizons clear" \
	test "$reusable" -ge 4
size_before_reuse=$(sql primary "SELECT relation_blocks FROM sift.space('facts_ix')")
sql primary "INSERT INTO facts SELECT g, g % 16, g % 100 FROM generate_series(300001, 305000) g" "VACUUM facts" >/dev/null || bail "reuse insert failed"
size_after_reuse=$(sql primary "SELECT relation_blocks FROM sift.space('facts_ix')")
check "writes reuse reclaimed internal blocks without growing or truncating under streaming" \
	test "$size_after_reuse" -eq "$size_before_reuse"

# Sender leaves with NO further writes -> deferred shrink is rediscovered automatically and truncates the safe suffix.
node_stop standby || bail "standby stop failed"
wait_for "[[ \$(sql primary \"SELECT count(*) FROM pg_stat_replication\") == 0 ]]" 30 || bail "sender did not disconnect"
shrunk_after_leave() {
	local cur
	cur=$(sql primary "SELECT relation_blocks FROM sift.space('facts_ix')")
	((cur < size_after_reuse))
}
check "sender disconnect with no further writes rediscovers deferred shrink and truncates tail" \
	wait_for shrunk_after_leave 30

# Late sender arriving right at the truncation gate -> truncation safely vetoed, then rediscovered when sender leaves again.
sql primary "CREATE EXTENSION IF NOT EXISTS pg_sift_test" "SELECT sift._test_f2_extend_file('facts_ix', (SELECT relation_blocks + 64 FROM sift.space('facts_ix')))" >/dev/null || bail "extend for late sender failed"
size_late=$(sql primary "SELECT relation_blocks FROM sift.space('facts_ix')")
tap_tx_hold primary trunc_gate "SELECT pg_advisory_lock($((48000 + $(phase SIFT_F2_GATE_TRUNCATE))))"
sql primary "SELECT sift._test_maint_enqueue('facts_ix'::regclass::oid, 8)" >/dev/null || bail "enqueue late sender tail shrink failed"
tap_tx_wait_blocked primary || bail "tail shrink did not reach truncate gate"
node_start standby || bail "standby restart for late sender failed"
catchup primary standby || bail "late standby catchup failed"
wait_for "[[ \$(sql primary \"SELECT count(*) FROM pg_stat_replication WHERE state = 'streaming'\") == 1 ]]" 30 || bail "late standby not streaming"
tap_tx_release trunc_gate
wait_for "[[ \$(sql primary \"SELECT last_skip FROM sift.activity(true) WHERE job = 'tail_shrink' AND kind = 'completed' LIMIT 1\") == standby_stream ]]" 20 || bail "late sender did not report standby_stream"
check "late sender arriving right at the truncation gate safely vetoes OS truncation" \
	test "$(sql primary "SELECT relation_blocks FROM sift.space('facts_ix')")" -eq "$size_late"

# Stop late sender with NO further writes -> deferred shrink is rediscovered again and truncates the extended tail.
node_stop standby || bail "standby stop 2 failed"
wait_for "[[ \$(sql primary \"SELECT count(*) FROM pg_stat_replication\") == 0 ]]" 30 || bail "late sender did not disconnect"
shrunk_late() {
	local cur
	cur=$(sql primary "SELECT relation_blocks FROM sift.space('facts_ix')")
	((cur < size_late))
}
check "deferred shrink after late sender veto is rediscovered with no further writes" \
	wait_for shrunk_late 30

# Restart standby and verify heap parity (EXCEPT ALL), primary/replica consistency, and sift.check.
node_start standby || bail "standby final start failed"
catchup primary standby || bail "standby final catchup failed"
check "primary matches heap via EXCEPT ALL and passes sift.check" \
	test "$(sql primary \
		"CREATE TEMP TABLE hp AS SELECT id, grp, val FROM facts" \
		"SET enable_seqscan = off" \
		"WITH idx AS MATERIALIZED (SELECT id, grp, val FROM facts WHERE id > 0)
		 SELECT NOT EXISTS ((TABLE idx EXCEPT ALL TABLE hp) UNION ALL (TABLE hp EXCEPT ALL TABLE idx))
		    AND NOT EXISTS (SELECT FROM sift.check('facts_ix', true))")" = t
check "primary and replica query results match after deferred shrink" \
	test "$(sql standby "SET enable_seqscan = off" "SELECT count(*), sum(val) FROM facts WHERE id > 0")" == "$(sql primary "SET enable_seqscan = off" "SELECT count(*), sum(val) FROM facts WHERE id > 0")"

finish
