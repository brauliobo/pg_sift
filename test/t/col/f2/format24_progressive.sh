#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# RC9 cluster writer-ceiling GUC (sift.format_write_ceiling) + progressive Format 2.4 online upgrade:
# 1. Under sift.format_write_ceiling = '2.3', new relations (even with session format_version='2.4')
#    and routine maintenance stay capped at 2.3; derived preagg does not emit bit 37 payload slices.
# 2. Reloading sift.format_write_ceiling = '2.4' enables progressive online upgrade during routine
#    maintenance (promote/merge/maintain) WITHOUT forcing REINDEX, and enables bit 37 payload slices.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 14
node_init f24p 7 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
sift.format_write_ceiling = '2.3'
shared_buffers = 64MB"
node_start f24p || bail "start failed"
LOG=$(dir f24p)/postgres.log

sql f24p "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
check "cluster starts with sift.format_write_ceiling = 2.3" test "$(sql f24p "SHOW sift.format_write_ceiling")" == "2.3"

sql f24p \
	"CREATE TABLE facts (id int PRIMARY KEY, grp_id int NOT NULL, metric int NOT NULL)" \
	"INSERT INTO facts SELECT g, 1 + (g % 8), (g * 13) % 200 FROM generate_series(1, 2048) g" \
	"SET sift.test_limits = 'f2_granule_rows=64'; SET sift.format_version = '2.4'; CREATE INDEX facts_col ON facts USING sift_col (id, grp_id, metric) WITH (key_order = 'id', preagg = 'off', track_changes = 'id')" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"SET sift.test_limits = 'f2_granule_rows=64'; SET sift.format_version = '2.4'; CREATE INDEX facts_pa ON facts USING sift_preagg (grp_id) WITH (granularity = 'granule', measures = 'sum(metric)', refresh = 'manual')" \
	"SET sift.format_version = '2.4'; CREATE TABLE items (id int PRIMARY KEY, grp_id int NOT NULL, metric int NOT NULL) USING sift_table" \
	"INSERT INTO items SELECT g, 1 + (g % 8), (g * 7) % 150 FROM generate_series(1, 1024) g" \
	"SELECT sift.promote('items')" >/dev/null || bail "2.3 fixture setup failed"

check "sift_col capped at 2.3 under ceiling 2.3" test "$(sql f24p "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.3"
check "sift_table capped at 2.3 under ceiling 2.3" test "$(sql f24p "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.3"
check "sift_preagg capped at 2.3 under ceiling 2.3" test "$(sql f24p "SELECT major || '.' || minor FROM sift.index_format('facts_pa')")" == "2.3"

# Under ceiling 2.3, dirty-granule incremental refresh and merge keep relations at 2.3
sql f24p \
	"DELETE FROM facts WHERE id = 500" \
	"VACUUM facts" \
	"SELECT sift.maintain('facts_pa')" \
	"INSERT INTO items SELECT g, 1 + (g % 8), g FROM generate_series(1025, 1300) g" \
	"SELECT sift.promote('items')" \
	"SELECT sift.merge('items', true)" >/dev/null || bail "2.3 maint failed"

check "sift_preagg stays 2.3 under ceiling 2.3 after incremental refresh" test "$(sql f24p "SELECT major || '.' || minor FROM sift.index_format('facts_pa')")" == "2.3"
check "sift_table stays 2.3 under ceiling 2.3 after merge" test "$(sql f24p "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.3"

# Raise cluster ceiling to 2.4 via ALTER SYSTEM + pg_reload_conf() (no restart, no REINDEX)
sql f24p "ALTER SYSTEM SET sift.format_write_ceiling = '2.4'" "SELECT pg_reload_conf()" >/dev/null || bail "reload failed"
wait_for "[[ \$(sql f24p 'SHOW sift.format_write_ceiling') == 2.4 ]]" 10 || bail "ceiling did not reload to 2.4"
check "cluster reloaded sift.format_write_ceiling = 2.4" test "$(sql f24p "SHOW sift.format_write_ceiling")" == "2.4"

# Routine maintenance progressively upgrades eligible 2.3 relations to 2.4 online without REINDEX
sql f24p \
	"INSERT INTO facts SELECT g, 1 + (g % 8), g FROM generate_series(2049, 2300) g" \
	"SELECT sift.promote('facts_col')" \
	"SELECT sift.merge('facts_col', true)" \
	"DELETE FROM facts WHERE id = 1000" \
	"VACUUM facts" \
	"SELECT sift.maintain('facts_pa')" \
	"INSERT INTO items SELECT g, 1 + (g % 8), g FROM generate_series(1301, 1500) g" \
	"SELECT sift.promote('items')" \
	"SELECT sift.merge('items', true)" >/dev/null || bail "progressive 2.4 upgrade failed"

check "sift_col progressively upgraded to 2.4 without REINDEX" test "$(sql f24p "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.4"
check "sift_table progressively upgraded to 2.4 without REINDEX" test "$(sql f24p "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.4"
check "sift_preagg progressively upgraded to 2.4 without REINDEX" test "$(sql f24p "SELECT major || '.' || minor FROM sift.index_format('facts_pa')")" == "2.4"

pa_on=$(sql f24p "SET sift.enable_agg = on; SELECT string_agg(grp_id::text || ':' || s::text, ',' ORDER BY grp_id) FROM (SELECT grp_id, sum(metric) AS s FROM facts GROUP BY grp_id) t")
pa_off=$(sql f24p "SET sift.enable_agg = off; SET enable_seqscan = on; SELECT string_agg(grp_id::text || ':' || s::text, ',' ORDER BY grp_id) FROM (SELECT grp_id, sum(metric) AS s FROM facts GROUP BY grp_id) t")
check "post-upgrade preagg parity matches heap" test "$pa_on" == "$pa_off"
check "sift_col check clean after progressive upgrade" test "$(sql f24p "SELECT count(*) FROM sift.check('facts_col', true)")" == 0
check "sift_preagg check clean after progressive upgrade" test "$(sql f24p "SELECT count(*) FROM sift.check('facts_pa', true)")" == 0
check "no backend invariant or crash in server log" test "$(grep -c 'INVARIANT\|terminated by signal' "$LOG")" == 0
