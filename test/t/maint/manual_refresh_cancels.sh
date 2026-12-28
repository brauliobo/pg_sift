#!/usr/bin/env bash
# Switching a derived index (sift_preagg, sift_proj, sift_scope) to refresh = 'manual'
# must immediately cancel an in-flight async derived_refresh and purge queued entries
# without recording a failure or quarantining the index; rolling back the ALTER keeps
# the queued job; switching back to refresh = 'async' resumes normally.
# SIGHUP reloads disabling async maintenance (sift.async_maintenance = off or
# sift.max_maint_workers = 0) must also cancel in-flight workers cleanly without
# failures or quarantine, and re-enabling resumes cleanly.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 20
node_init mrc 13 "autovacuum = off
sift.test_create_format1 = off
sift.test_phase_gate = 9300
shared_preload_libraries = 'pg_sift'
sift.maintenance_naptime = 200
sift.max_maint_workers = 2
sift.async_maintenance = on"
node_start mrc || bail "start failed"
sql mrc "SET sift.async_maintenance = off" \
	"CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE groups (tenant int, grp int, PRIMARY KEY (tenant, grp))" \
	"INSERT INTO groups SELECT g % 5, g FROM generate_series(0, 99) g" \
	"CREATE TABLE events (id bigint, grp int, event_date date, val int)" \
	"INSERT INTO events SELECT i, i % 100, DATE '2025-01-01' + (i % 30), i % 97 FROM generate_series(1, 2000) i" \
	"CREATE INDEX events_base ON events USING sift_col (id, grp, event_date, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid')" \
	"CREATE INDEX events_pa ON events USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'async', refresh_delay = 0)" \
	"CREATE INDEX events_proj ON events USING sift_proj (grp, id) WITH (include = 'explicit', refresh = 'async', refresh_delay = 600000, refresh_threshold = 100000)" \
	"CREATE INDEX events_scope ON events USING sift_scope (grp, event_date) WITH (pairs = 'groups(grp, tenant) using groups_pkey', measures = 'val', refresh = 'async', refresh_delay = 600000, refresh_threshold = 100000)" >/dev/null || bail "setup failed"

# Part 1: Cancel an in-flight derived_refresh on events_pa and purge pending jobs on events_proj/events_scope.
gate=$((9300 + $(phase SIFT_TEST_PHASE_DERIVED_WORKER)))
tap_tx_hold mrc worker "SELECT pg_advisory_lock($gate)"
sql mrc "INSERT INTO events SELECT 2000 + i, i % 100, DATE '2025-01-01' + (i % 30), i % 97 FROM generate_series(1, 4000) i" >/dev/null || bail "trigger insert failed"
tap_tx_wait_blocked mrc || bail "worker did not reach derived refresh boundary"

check "pending jobs queued for proj and scope" wait_for '[[ $(sql mrc "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation IN ('\''events_proj'\''::regclass, '\''events_scope'\''::regclass) AND queued") == 2 ]]' 10

sql mrc "ALTER INDEX events_pa SET (refresh = 'manual')" >"$(dir mrc)/manual.out" 2>&1 &
ddl=$!
tap_tx_wait_blocked mrc 1 relation || bail "ALTER INDEX refresh=manual did not meet active worker"
tap_tx_release worker
check "ALTER INDEX SET (refresh = 'manual') cancels active worker cleanly" wait "$ddl"

quiet_and_clean() {
	local rel=$1
	sql mrc "SELECT NOT w.running AND w.next_run_at IS NULL AND w.failures = 0 AND w.failures_total = 0 AND NOT w.quarantined
		AND NOT EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation = '$rel'::regclass)
		FROM sift.workers w WHERE w.index = '$rel'::regclass"
}
check "events_pa has no pending/running job and no failures immediately after refresh = 'manual'" test "$(quiet_and_clean events_pa)" = t
check "events_pa passes sift.check after cancel" test "$(sql mrc "SELECT count(*) FROM sift.check('events_pa')")" = 0

# Rolling back ALTER INDEX ... SET (refresh = 'manual') must keep the pending queued job intact.
sql mrc "BEGIN" "ALTER INDEX events_proj SET (refresh = 'manual')" "ROLLBACK" >/dev/null || bail "rollback alter failed"
check "rolled-back refresh = 'manual' preserves queued job on events_proj" test "$(sql mrc "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'events_proj'::regclass AND queued")" = 1

# Committing refresh = 'manual' on proj and scope immediately purges their pending entries.
sql mrc "ALTER INDEX events_proj SET (refresh = 'manual')" \
	"ALTER INDEX events_scope SET (refresh = 'manual')" >/dev/null || bail "manual proj/scope failed"
check "events_proj unqueued cleanly after refresh = 'manual'" test "$(quiet_and_clean events_proj)" = t
check "events_scope unqueued cleanly after refresh = 'manual'" test "$(quiet_and_clean events_scope)" = t
check "events_proj and events_scope pass sift.check" test "$(sql mrc "SELECT (SELECT count(*) FROM sift.check('events_proj')) + (SELECT count(*) FROM sift.check('events_scope'))")" = 0

# Switching back to refresh = 'async' resumes async refresh and catches up cleanly.
sql mrc "ALTER INDEX events_pa SET (refresh = 'async')" \
	"ALTER INDEX events_proj SET (refresh = 'async', refresh_delay = 0)" \
	"ALTER INDEX events_scope SET (refresh = 'async', refresh_delay = 0)" >/dev/null || bail "resume async failed"
all_caught_up() {
	sql mrc "SELECT count(*) FROM sift.workers WHERE index IN ('events_pa'::regclass, 'events_proj'::regclass, 'events_scope'::regclass) AND due IS NOT NULL"
}
check "switching back to refresh = 'async' catches up all derived indexes" wait_for '[[ $(all_caught_up) == 0 ]]' 30
check "all derived indexes have 0 failures and pass sift.check after resume" test "$(sql mrc "SELECT count(*) FROM sift.workers WHERE index IN ('events_pa'::regclass, 'events_proj'::regclass, 'events_scope'::regclass) AND (failures_total > 0 OR quarantined)")|$(sql mrc "SELECT (SELECT count(*) FROM sift.check('events_pa')) + (SELECT count(*) FROM sift.check('events_proj')) + (SELECT count(*) FROM sift.check('events_scope'))")" = "0|0"

# Part 2: SIGHUP reloads (sift.async_maintenance = off and sift.max_maint_workers = 0)
# must cancel an in-flight worker mid-step without recording failures or quarantine.
sql mrc "SET sift.async_maintenance = off" \
	"DO \$\$ BEGIN
		FOR b IN 0 .. 19 LOOP
			INSERT INTO events SELECT 10000 + b * 4000 + i, i % 100, DATE '2025-01-01' + (i % 30), i % 97 FROM generate_series(1, 4000) i;
			COMMIT;
		END LOOP;
	END \$\$" >/dev/null || bail "bulk load failed"
sql mrc "ALTER DATABASE $(node_db mrc) SET sift.maintenance_cost_delay = 100" \
	"ALTER DATABASE $(node_db mrc) SET sift.maintenance_wal_rate = 64" >/dev/null || bail "pacing failed"
sql mrc "INSERT INTO events SELECT 200000 + i, i % 100, DATE '2025-01-01' + (i % 30), i % 97 FROM generate_series(1, 4000) i" >/dev/null || bail "trigger 2 failed"

maint_workers() {
	sql mrc "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND backend_type = 'sift maintenance'"
}
wait_for '[[ $(maint_workers) -ge 1 ]]' 30 || bail "maintenance worker did not start"

sql mrc "ALTER SYSTEM SET sift.async_maintenance = off" "SELECT pg_reload_conf()" >/dev/null || bail "reload async off failed"
check "in-flight worker exits promptly on async_maintenance = off reload" wait_for '[[ $(maint_workers) == 0 ]]' 5
check "no failures or quarantine after async_maintenance = off reload" test "$(sql mrc "SELECT count(*) FROM sift.workers WHERE failures_total > 0 OR quarantined")" = 0

sql mrc "ALTER SYSTEM SET sift.async_maintenance = on" "SELECT pg_reload_conf()" >/dev/null || bail "reload async on failed"
wait_for '[[ $(maint_workers) -ge 1 ]]' 30 || bail "maintenance worker did not resume"

sql mrc "ALTER SYSTEM SET sift.max_maint_workers = 0" "SELECT pg_reload_conf()" >/dev/null || bail "reload max_maint_workers = 0 failed"
check "in-flight worker exits promptly on max_maint_workers = 0 reload" wait_for '[[ $(maint_workers) == 0 ]]' 5
check "no failures or quarantine after max_maint_workers = 0 reload" test "$(sql mrc "SELECT count(*) FROM sift.workers WHERE failures_total > 0 OR quarantined")" = 0
check "derived indexes pass sift.check after SIGHUP cancellations" test "$(sql mrc "SELECT (SELECT count(*) FROM sift.check('events_pa')) + (SELECT count(*) FROM sift.check('events_proj')) + (SELECT count(*) FROM sift.check('events_scope'))")" = 0

sql mrc "ALTER DATABASE $(node_db mrc) SET sift.maintenance_cost_delay = 0" \
	"ALTER DATABASE $(node_db mrc) SET sift.maintenance_wal_rate = 0" \
	"ALTER SYSTEM SET sift.max_maint_workers = 2" \
	"SELECT pg_reload_conf()" >/dev/null || bail "restore workers failed"
check "maintenance resumes and catches up after restoring max_maint_workers" wait_for '[[ $(all_caught_up) == 0 ]]' 60
check "zero failures and clean sift.check after final catch-up" test "$(sql mrc "SELECT count(*) FROM sift.workers WHERE failures_total > 0 OR quarantined")|$(sql mrc "SELECT (SELECT count(*) FROM sift.check('events_pa')) + (SELECT count(*) FROM sift.check('events_proj')) + (SELECT count(*) FROM sift.check('events_scope'))")" = "0|0"

# Part 3: Switching a populate = 'async' derived index to refresh = 'manual' while building
# must cancel the in-flight initial build and evict any queued initial build.
sql mrc "ALTER SYSTEM SET sift.max_maint_workers = 1" "SELECT pg_reload_conf()" >/dev/null || bail "set 1 worker failed"
wait_for '[[ $(sql mrc "SELECT workers_max FROM sift_internal.maint_pacer()") == 1 ]]' 10 || bail "max_maint_workers = 1 did not apply"
tap_tx_hold mrc worker2 "SELECT pg_advisory_lock($gate)"
sql mrc "CREATE INDEX events_pa_build_a ON events USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', populate = 'async', refresh = 'async')" >/dev/null || bail "async build_a setup failed"
tap_tx_wait_blocked mrc || bail "worker did not reach building refresh boundary"
sql mrc "CREATE INDEX events_pa_build_b ON events USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', populate = 'async', refresh = 'async')" >/dev/null || bail "async build_b setup failed"
wait_for '[[ $(sql mrc "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = '\''events_pa_build_b'\''::regclass AND queued") == 1 ]]' 10 || bail "events_pa_build_b not queued"
sql mrc "ALTER INDEX events_pa_build_b SET (refresh = 'manual')" >/dev/null || bail "manual build_b failed"
check "queued populate=async build evicted by refresh = 'manual'" test "$(sql mrc "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'events_pa_build_b'::regclass")" = 0
sql mrc "ALTER INDEX events_pa_build_a SET (refresh = 'manual')" >"$(dir mrc)/manual_build.out" 2>&1 &
ddl2=$!
tap_tx_wait_blocked mrc 1 relation || bail "ALTER INDEX refresh=manual did not meet active building worker"
tap_tx_release worker2
check "in-flight populate=async build cancelled by refresh = 'manual'" wait "$ddl2"
check "events_pa_build_a has no pending/running job after cancel" test "$(quiet_and_clean events_pa_build_a)" = t

finish
