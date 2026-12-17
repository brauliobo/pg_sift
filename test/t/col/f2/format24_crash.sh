#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# RC9 Format 2.4 progressive upgrade & derived payload slice crash recovery:
# Creates 2.3 relations under sift.format_write_ceiling = '2.3', reloads ceiling to '2.4',
# runs progressive online upgrades + dirty-granule payload-slice refresh, crashes immediately,
# and verifies WAL recovery preserves Format 2.4, exact digests, and zero sift.check() errors.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 11
node_init f24c 8 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
sift.format_write_ceiling = '2.3'
shared_buffers = 64MB"
node_start f24c || bail "start failed"
LOG=$(dir f24c)/postgres.log

sql f24c "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE facts (id int PRIMARY KEY, grp_id int NOT NULL, metric int NOT NULL)" \
	"INSERT INTO facts SELECT g, 1 + (g % 8), (g * 11) % 250 FROM generate_series(1, 2048) g" \
	"SET sift.test_limits = 'f2_granule_rows=64'; CREATE INDEX facts_col ON facts USING sift_col (id, grp_id, metric) WITH (key_order = 'id', preagg = 'off', track_changes = 'id')" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"SET sift.test_limits = 'f2_granule_rows=64'; CREATE INDEX facts_pa ON facts USING sift_preagg (grp_id) WITH (granularity = 'granule', measures = 'sum(metric)', refresh = 'manual')" \
	"CREATE TABLE items (id int PRIMARY KEY, grp_id int NOT NULL, metric int NOT NULL) USING sift_table" \
	"INSERT INTO items SELECT g, 1 + (g % 8), (g * 5) % 150 FROM generate_series(1, 1024) g" \
	"SELECT sift.promote('items')" >/dev/null || bail "setup failed"

# Raise ceiling to 2.4, progressively upgrade and write Format 2.4 parts + derived payload slices
sql f24c "ALTER SYSTEM SET sift.format_write_ceiling = '2.4'" "SELECT pg_reload_conf()" >/dev/null || bail "reload failed"
wait_for "[[ \$(sql f24c 'SHOW sift.format_write_ceiling') == 2.4 ]]" 10 || bail "ceiling reload failed"

sql f24c \
	"INSERT INTO facts SELECT g, 1 + (g % 8), g FROM generate_series(2049, 2248) g" \
	"SELECT sift.promote('facts_col')" \
	"DELETE FROM facts WHERE id = 700" \
	"VACUUM facts" \
	"SELECT sift.maintain('facts_pa')" \
	"INSERT INTO items SELECT g, 1 + (g % 8), g FROM generate_series(1025, 1224) g" \
	"SELECT sift.promote('items')" \
	"SELECT sift.merge('items', true)" >/dev/null || bail "pre-crash 2.4 writes failed"

digest_sql="SELECT
	(SELECT string_agg(grp_id::text || ':' || s::text, ',' ORDER BY grp_id) FROM (SELECT grp_id, sum(metric) AS s FROM facts GROUP BY grp_id) a) || '|' ||
	(SELECT count(*)::text || ':' || sum(metric)::text FROM items)"
d_before=$(sql f24c "SET sift.enable_agg = on; $digest_sql")

check "facts_col upgraded to 2.4 before crash" test "$(sql f24c "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.4"
check "facts_pa upgraded to 2.4 before crash" test "$(sql f24c "SELECT major || '.' || minor FROM sift.index_format('facts_pa')")" == "2.4"
check "items upgraded to 2.4 before crash" test "$(sql f24c "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.4"

# Immediate crash and WAL recovery
pg_ctl -D "$(dir f24c)/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start f24c || bail "recovery start failed"

check "facts_col remains 2.4 after crash recovery" test "$(sql f24c "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.4"
check "facts_pa remains 2.4 after crash recovery" test "$(sql f24c "SELECT major || '.' || minor FROM sift.index_format('facts_pa')")" == "2.4"
check "items remains 2.4 after crash recovery" test "$(sql f24c "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.4"

d_after=$(sql f24c "SET sift.enable_agg = on; $digest_sql")
d_heap=$(sql f24c "SET sift.enable_agg = off; SET enable_seqscan = on; $digest_sql")
check "digests match after crash recovery" test "$d_after" == "$d_before"
check "post-crash digest matches heap" test "$d_after" == "$d_heap"

# Post-crash incremental refresh and verification
sql f24c "DELETE FROM facts WHERE id = 1100" "VACUUM facts" "SELECT sift.maintain('facts_pa')" >/dev/null || bail "post-crash refresh failed"
check "facts_col check clean after recovery" test "$(sql f24c "SELECT count(*) FROM sift.check('facts_col', true)")" == 0
check "facts_pa check clean after recovery" test "$(sql f24c "SELECT count(*) FROM sift.check('facts_pa', true)")" == 0
check "items check clean after recovery" test "$(sql f24c "SELECT count(*) FROM sift.check('items', true)")" == 0
