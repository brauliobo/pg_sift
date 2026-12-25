#!/usr/bin/env bash
# Enabling sift.async_maintenance = on via ALTER SYSTEM + pg_reload_conf() must
# trigger the same database rescan as launcher startup so pre-existing dirty or
# lagging indexes do not stay stranded forever.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 2
node_init cl 7 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = off
sift.maintenance_naptime = 200ms
log_min_messages = warning"
node_start cl || bail "start failed"
real_node cl "ALTER SYSTEM"
sql cl "CREATE EXTENSION pg_sift" >/dev/null || bail "setup failed"

sql cl \
	"CREATE TABLE facts (id int PRIMARY KEY, k1 int NOT NULL, val int NOT NULL)" \
	"INSERT INTO facts SELECT g, (g % 50) + 1, g % 100 FROM generate_series(1, 5000) g" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, k1, val) WITH (key_order = 'k1')" \
	"CREATE INDEX preagg_a ON facts USING sift_preagg (k1) INCLUDE (val) WITH (base = facts_col, refresh = 'async', refresh_delay = 0)" \
	"VACUUM facts" \
	"UPDATE facts SET val = val + 1 WHERE id <= 100" \
	"DELETE FROM facts WHERE id BETWEEN 101 AND 200" \
	"INSERT INTO facts SELECT 5000 + g, (g % 50) + 1, 50 FROM generate_series(1, 100) g" \
	"SELECT sift.maintain('facts_col')" >/dev/null || bail "fixture load failed"

check "preagg_a starts dirty while async_maintenance is off" \
	test "$(sql cl "SELECT dirty_granules > 0 FROM sift.status('preagg_a')")" = t

sql cl "ALTER SYSTEM SET sift.async_maintenance = on" "SELECT pg_reload_conf()" >/dev/null || bail "reload failed"

check "SIGHUP enable rescans database and refreshes lagging preagg_a" \
	wait_for "test \"\$(sql cl \"SELECT dirty_granules = 0 AND last_maint_at IS NOT NULL FROM sift.status('preagg_a')\")\" = t" 10

finish
