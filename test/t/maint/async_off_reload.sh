#!/usr/bin/env bash
# Reloading sift.async_maintenance = off via ALTER SYSTEM + pg_reload_conf()
# must make running background maintenance workers yield promptly, stop claiming
# new jobs, and exit cleanly with maint_failures = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9
node_init aoff 13 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200"
node_start aoff || bail "start failed"
sql aoff "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

sql aoff \
	"SET sift.async_maintenance = off" \
	"CREATE TABLE ledger (id bigint, grp int, cat int, val int)" \
	"CREATE INDEX ledger_base ON ledger USING sift_col (id, grp, cat, val) WITH (key_order = 'id', preagg = 'off')" \
	"CREATE INDEX ledger_pa1 ON ledger USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'async')" \
	"CREATE INDEX ledger_pa2 ON ledger USING sift_preagg (cat) INCLUDE (val) WITH (granularity = 'part', refresh = 'async')" \
	"DO \$\$ BEGIN
		FOR b IN 0 .. 29 LOOP
			INSERT INTO ledger SELECT b * 4000 + i, i % 2000, (i * 5) % 2000, i % 97 FROM generate_series(1, 4000) i;
			COMMIT;
		END LOOP;
	END \$\$" >/dev/null || bail "load failed"

sql aoff \
	"ALTER DATABASE $(node_db aoff) SET sift.maintenance_cost_delay = 100" \
	"ALTER DATABASE $(node_db aoff) SET sift.maintenance_wal_rate = 64" >/dev/null || bail "pacing failed"

# Trigger derived_refresh on both derived indexes.
sql aoff "INSERT INTO ledger SELECT 30 * 4000 + i, i % 2000, (i * 5) % 2000, i % 97 FROM generate_series(1, 4000) i" >/dev/null || bail "trigger insert failed"

maint_workers() {
	sql "$1" "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND backend_type = 'sift maintenance'"
}
wait_for "[[ \$(maint_workers aoff) -ge 1 ]]" 30 || bail "maintenance worker did not start"

# Disable async maintenance via ALTER SYSTEM + pg_reload_conf().
sql aoff "ALTER SYSTEM SET sift.async_maintenance = off" "SELECT pg_reload_conf()" >/dev/null || bail "reload off failed"

check "running maintenance worker exits promptly after async_maintenance = off reload" wait_for "[[ \$(maint_workers aoff) == 0 ]]" 3
sleep 0.6	# sleep-ok: observation window to confirm no late-starting worker lingers after reload off
check "no late-starting worker lingers after async_maintenance = off reload" test "$(maint_workers aoff)" == "0"
check "maint_failures stays 0 on ledger_pa1 after reload stop" test "$(sql aoff "SELECT maint_failures FROM sift.status('ledger_pa1')")" == "0"
check "maint_failures stays 0 on ledger_pa2 after reload stop" test "$(sql aoff "SELECT maint_failures FROM sift.status('ledger_pa2')")" == "0"

# Re-enable with fast pacing and verify maintenance resumes and finishes cleanly.
sql aoff \
	"ALTER DATABASE $(node_db aoff) SET sift.maintenance_cost_delay = 0" \
	"ALTER DATABASE $(node_db aoff) SET sift.maintenance_wal_rate = 0" \
	"ALTER SYSTEM SET sift.async_maintenance = on" \
	"SELECT pg_reload_conf()" >/dev/null || bail "reload on failed"

check "ledger_pa1 finishes after async_maintenance re-enabled" wait_for "[[ \$(sql aoff \"SELECT maint_due FROM sift.status('ledger_pa1')\") == '' ]]" 30
check "ledger_pa2 finishes after async_maintenance re-enabled" wait_for "[[ \$(sql aoff \"SELECT maint_due FROM sift.status('ledger_pa2')\") == '' ]]" 30
node_stop aoff

# Repeat with the preloaded launcher: reload off must stop running workers and keep the launcher from spawning new ones for leftover queued work.
node_init aoff_l 14 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200"
node_start aoff_l || bail "launcher node start failed"
sql aoff_l "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "launcher setup failed"
sql aoff_l \
	"SET sift.async_maintenance = off" \
	"CREATE TABLE ledger (id bigint, grp int, cat int, val int)" \
	"CREATE INDEX ledger_base ON ledger USING sift_col (id, grp, cat, val) WITH (key_order = 'id', preagg = 'off')" \
	"CREATE INDEX ledger_pa1 ON ledger USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'async')" \
	"CREATE INDEX ledger_pa2 ON ledger USING sift_preagg (cat) INCLUDE (val) WITH (granularity = 'part', refresh = 'async')" \
	"DO \$\$ BEGIN
		FOR b IN 0 .. 29 LOOP
			INSERT INTO ledger SELECT b * 4000 + i, i % 2000, (i * 5) % 2000, i % 97 FROM generate_series(1, 4000) i;
			COMMIT;
		END LOOP;
	END \$\$" >/dev/null || bail "launcher load failed"
sql aoff_l \
	"ALTER DATABASE $(node_db aoff_l) SET sift.maintenance_cost_delay = 100" \
	"ALTER DATABASE $(node_db aoff_l) SET sift.maintenance_wal_rate = 64" >/dev/null || bail "launcher pacing failed"
sql aoff_l "INSERT INTO ledger SELECT 30 * 4000 + i, i % 2000, (i * 5) % 2000, i % 97 FROM generate_series(1, 4000) i" >/dev/null || bail "launcher trigger insert failed"
wait_for "[[ \$(maint_workers aoff_l) -ge 1 ]]" 30 || bail "launcher maintenance worker did not start"
sql aoff_l "ALTER SYSTEM SET sift.async_maintenance = off" "SELECT pg_reload_conf()" >/dev/null || bail "launcher reload off failed"
check "launcher-started workers exit promptly after async_maintenance = off reload" wait_for "[[ \$(maint_workers aoff_l) == 0 ]]" 3
sleep 0.6	# sleep-ok: observation window across launcher naps while async_maintenance is off
check "launcher spawns no worker for leftover queued work while async_maintenance is off" test "$(maint_workers aoff_l)" == "0"
sql aoff_l \
	"ALTER DATABASE $(node_db aoff_l) SET sift.maintenance_cost_delay = 0" \
	"ALTER DATABASE $(node_db aoff_l) SET sift.maintenance_wal_rate = 0" \
	"ALTER SYSTEM SET sift.async_maintenance = on" \
	"SELECT pg_reload_conf()" >/dev/null || bail "launcher reload on failed"
check "launcher-backed derived indexes finish after async_maintenance re-enabled" wait_for "[[ \$(sql aoff_l \"SELECT maint_due FROM sift.status('ledger_pa1')\") == '' && \$(sql aoff_l \"SELECT maint_due FROM sift.status('ledger_pa2')\") == '' ]]" 30

finish
