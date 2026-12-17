#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 17
node_init fine 13 "autovacuum = off
maintenance_work_mem = 32MB
sift.test_create_format1 = off
sift.test_phase_gate = 9200
shared_preload_libraries = 'pg_sift'
sift.maintenance_naptime = 200
sift.max_derived_workers = 0
sift.async_maintenance = on"
node_start fine || bail "start failed"
sql fine "SET sift.async_maintenance = off" \
	"CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE events (id bigint, grp int, val int)" \
	"INSERT INTO events SELECT i, i % 10, i % 50 FROM generate_series(1, 2000) i" \
	"CREATE INDEX base_idx ON events USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off')" \
	"CREATE INDEX by_grp ON events USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part')" \
	"CREATE INDEX by_val ON events USING sift_preagg (val) INCLUDE (grp) WITH (granularity = 'part')" >/dev/null || bail "setup failed"

locks=$(sql fine "BEGIN" \
	"ALTER INDEX by_grp SET (maintenance_enabled = off)" \
	"ALTER INDEX by_val SET (refresh_delay = 600000, refresh_threshold = 3500, refresh_scale_factor = 0.1)" \
	"ALTER INDEX base_idx SET (maintenance_cost_delay = 1, maintenance_wal_rate = 1024, compact_l0_threshold = 3, dead_scale_factor = 0.2)" \
	"SELECT count(*) FILTER (WHERE mode = 'ShareUpdateExclusiveLock') = 3 AND bool_and(mode <> 'AccessExclusiveLock') FROM pg_locks WHERE pid = pg_backend_pid() AND relation IN ('by_grp'::regclass, 'by_val'::regclass, 'base_idx'::regclass)" "COMMIT") || bail "online controls"
check "all changes use online locks" test "$locks" = t
sql fine "INSERT INTO events SELECT i, 1, 2 FROM generate_series(2001,2200) i" >/dev/null || bail "small insert"
check "small change queued with custom delay" test "$(sql fine "SELECT next_run_at > now() + interval '9 minutes' FROM sift_internal.maint_queue() WHERE relation = 'by_val'::regclass AND queued")" = t
sql fine "ALTER INDEX by_val SET (maintenance_cost_delay = 2)" >/dev/null || bail "adjust pacing"
check "pacing leaves the cooldown intact" test "$(sql fine "SELECT next_run_at IS NOT NULL FROM sift_internal.maint_queue() WHERE relation = 'by_val'::regclass")" = t
sql fine "INSERT INTO events SELECT i, 1, 2 FROM generate_series(2201,6200) i" >/dev/null || bail "burst"
ready() {
	sql fine "SELECT queued AND next_run_at IS NULL FROM sift_internal.maint_queue() WHERE relation = 'by_val'::regclass"
}
check "cap holds ready job" wait_for '[[ $(ready) == t ]]' 10
sql fine "ALTER SYSTEM SET sift.maintenance_work_mem = '16MB'" \
	"ALTER SYSTEM SET sift.max_derived_workers = 1" "SELECT pg_reload_conf()" >/dev/null || bail "reload"
wait_for '[[ $(sql fine "SHOW sift.max_derived_workers") == 1 ]]' 10 || bail "reload"
refreshed() {
	sql fine "SELECT last_ok IS NOT NULL FROM sift.worker_history('by_val')"
}
check "sibling crosses row threshold" wait_for '[[ $(refreshed) == t ]]' 15
check "paused index stays idle" test "$(sql fine "SELECT last_ok IS NULL FROM sift.worker_history('by_grp')")" = t
sql fine "SELECT sift.maintain('by_grp')" >/dev/null || bail "manual maintenance"
check "manual refresh has correct answer" test "$(sql fine "SET sift.agg_force = on; SELECT sum(val) FROM events WHERE grp = 1")" = 12600
check "cluster defaults are reloadable" test "$(sql fine "SELECT count(*) FROM pg_settings WHERE context = 'sighup'
	AND name IN ('sift.derived_refresh_delay','sift.derived_refresh_threshold','sift.derived_refresh_scale_factor',
		'sift.max_derived_workers','sift.maintenance_work_mem')")" = 5
sql fine "ALTER INDEX by_val SET (maintenance_enabled = off)" \
	"ALTER INDEX by_grp SET (maintenance_cost_delay = 17, maintenance_wal_rate = 128, refresh_delay = 0)" \
	"ALTER INDEX by_grp RESET (maintenance_enabled)" >/dev/null || bail "resume"
gate=$((9200 + $(phase SIFT_TEST_PHASE_DERIVED_WORKER)))
tap_tx_hold fine worker "SELECT pg_advisory_lock($gate)"
sql fine "INSERT INTO events SELECT i, 2, 3 FROM generate_series(6201,10200) i" >/dev/null || bail "trigger"
tap_tx_wait_blocked fine || bail "worker did not reach the refresh boundary"
node_log_matches() {
	node_log fine | grep -F 'sift test: derived delay=17 wal=128 memory=16384' >/dev/null
}
check "worker uses per-index pacing and background memory" node_log_matches
sql fine "ALTER INDEX by_grp SET (maintenance_enabled = off)" >"$(dir fine)/pause.out" 2>&1 &
ddl=$!
tap_tx_wait_blocked fine 1 relation || bail "pause did not meet the active worker"
tap_tx_release worker
check "active worker yields to ALTER INDEX" wait "$ddl"
pause_retired() {
	sql fine "SELECT maint_failures = 0 AND NOT EXISTS
		(SELECT FROM sift_internal.maint_queue() WHERE relation = 'by_grp'::regclass) FROM sift.status('by_grp')"
}
check "pause retires the claim without a failure" wait_for '[[ $(pause_retired) == t ]]' 10
check "foreground memory is independent" test "$(sql fine "SELECT current_setting('maintenance_work_mem') = '32MB'")" = t
sql fine "ALTER INDEX by_grp RESET (maintenance_enabled, maintenance_cost_delay, maintenance_wal_rate, refresh_delay)" \
	"ALTER INDEX base_idx RESET (maintenance_cost_delay, maintenance_wal_rate, compact_l0_threshold, dead_scale_factor)" \
	"CREATE TABLE samples (id int) USING sift_table" \
	"SELECT sift.table_set_option('samples', 'compact_l0_threshold', '3')" \
	"SELECT sift.table_set_option('samples', 'dead_scale_factor', '0.25')" >/dev/null || bail "reset and table setup"
check "RESET removes overrides" test "$(sql fine "SELECT NOT EXISTS (SELECT FROM pg_class, unnest(reloptions) opt
	WHERE relname IN ('base_idx','by_grp') AND opt ~ '^(maintenance_|refresh_delay|compact_l0_threshold|dead_scale_factor)')")" = t
check "table compaction options" test "$(sql fine "SELECT sift.table_get_option('samples','compact_l0_threshold'),
	sift.table_get_option('samples','dead_scale_factor')")" = '3|0.25'
sql fine "SET sift.async_maintenance = off" \
	"CREATE TABLE batches (v int)" \
	"CREATE INDEX batches_idx ON batches USING sift_col (v)" \
	"SELECT sift._test_f2_add_part('batches_idx',1,NULL,1000,i*1000,1+i*1000) FROM generate_series(0,1) i" \
	"CREATE TABLE removals (v int)" \
	"CREATE INDEX removals_idx ON removals USING sift_col (v)" \
	"SELECT sift._test_f2_add_part('removals_idx',1,NULL,1000,0,1)" \
	"SELECT sift._test_f2_delete('removals_idx',1,NULL,1,0,200)" \
	"ALTER INDEX removals_idx SET (dead_scale_factor = 0.21)" >/dev/null || bail "compaction fixtures"
due() {
	sql fine "SELECT sift.col_maintenance_due('batches_idx') IS NOT NULL, sift.col_maintenance_due('removals_idx') IS NOT NULL"
}
check "two parts and 20% dead rows below thresholds" test "$(due)" = 'f|f'
sql fine "ALTER INDEX batches_idx SET (compact_l0_threshold = 2)" \
	"ALTER INDEX removals_idx SET (dead_scale_factor = 0.2)" >/dev/null || bail "lower thresholds"
check "both compactions due at the exact thresholds" test "$(due)" = 't|t'
sql fine "SET sift.async_maintenance = off" \
	"CREATE TABLE documents (body text)" \
	"CREATE INDEX words_idx ON documents USING sift (body)" \
	"CREATE TABLE groups (tenant int, grp int, PRIMARY KEY (tenant, grp))" \
	"CREATE TABLE metrics (id int, grp int, event_date date, val int)" \
	"CREATE INDEX metrics_col ON metrics USING sift_col (id, grp, event_date, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid')" \
	"CREATE INDEX projection_idx ON metrics USING sift_proj (grp, id) WITH (include = 'explicit')" \
	"CREATE INDEX scope_idx ON metrics USING sift_scope (grp, event_date) WITH (pairs = 'groups(grp, tenant) using groups_pkey', measures = 'val')" >/dev/null || bail "other index fixtures"
locks=$(sql fine "BEGIN" \
	"ALTER INDEX words_idx SET (maintenance_enabled = off, maintenance_wal_rate = 256)" \
	"ALTER INDEX projection_idx SET (maintenance_enabled = off, refresh_scale_factor = 0.2)" \
	"ALTER INDEX scope_idx SET (maintenance_enabled = off, refresh_delay = 1)" \
	"ALTER INDEX words_idx RESET (maintenance_enabled, maintenance_wal_rate)" \
	"ALTER INDEX projection_idx RESET (maintenance_enabled, refresh_scale_factor)" \
	"ALTER INDEX scope_idx RESET (maintenance_enabled, refresh_delay)" \
	"SELECT count(*) FILTER (WHERE mode = 'ShareUpdateExclusiveLock') = 3 AND bool_and(mode <> 'AccessExclusiveLock')
	FROM pg_locks WHERE pid = pg_backend_pid() AND relation IN ('words_idx'::regclass, 'projection_idx'::regclass, 'scope_idx'::regclass)" "COMMIT") || bail "other index controls"
check "text, projection and scope indexes change online" test "$locks" = t
finish
