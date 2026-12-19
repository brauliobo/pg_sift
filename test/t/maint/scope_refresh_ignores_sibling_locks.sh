#!/usr/bin/env bash
# A scope refresh locks the tables it reads and their btrees and journals, not the other summaries of its fact table: one held
# exclusively (a truncation of its tail, an ALTER INDEX) does not hold the scope refresh back.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 2
node_init sibling 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.maintenance_naptime = 200
sift.derived_refresh_delay = '30min'
sift.test_limits = 'f2_granule_rows=64'"
node_start sibling || bail "start"
sql sibling <<'SQL' >/dev/null || bail "fixture"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
CREATE TABLE memberships(member_id int, bucket int, PRIMARY KEY(member_id, bucket));
INSERT INTO memberships SELECT i, i%4 FROM generate_series(1,32) i;
CREATE INDEX membership_log ON memberships USING sift_col(member_id, bucket) WITH(track_changes='ctid');
CREATE TABLE samples(id int PRIMARY KEY, member_id int, day date, val int);
CREATE INDEX source_idx ON samples USING sift_col(id, member_id, day, val) WITH(key_order='id', preagg='off', track_changes='ctid');
INSERT INTO samples SELECT i, 1+i%32, date '2025-01-01'+i%7, i%13 FROM generate_series(1,2048) i;
VACUUM (FREEZE, ANALYZE) samples;
CREATE INDEX totals ON samples USING sift_preagg(member_id) INCLUDE(val) WITH(granularity='granule', refresh='async');
CREATE INDEX slice ON samples USING sift_scope(member_id, day)
 WITH(pairs='memberships(member_id,bucket)', measures='val', refresh='async');
SQL
version() { sql sibling "SELECT manifest_version FROM sift._test_f2_meta('slice')"; }
before=$(version)
sql sibling "INSERT INTO samples SELECT i, 1+i%32, date '2025-01-01'+i%7, i%13 FROM generate_series(2049,2176) i" >/dev/null || bail "changes"
base_idle() {
	[[ $(sql sibling "SELECT NOT EXISTS(SELECT FROM sift_internal.maint_queue() WHERE relation='source_idx'::regclass)") == t ]]
}
wait_for base_idle 30 || bail "base jobs did not settle"
tap_tx_hold sibling holder "BEGIN; ALTER INDEX totals SET TABLESPACE pg_default"
sql sibling "SELECT * FROM sift._test_maint_rel_stats('slice', true, 'derived_refresh')" >/dev/null || bail "watch"
sql sibling "SELECT sift._test_maint_enqueue('slice', 10)" >/dev/null || bail "make the refresh due"
refreshed() { [[ $(version) != "$before" ]]; }
wait_for refreshed 15
read -r attempts <<<"$(sql sibling "SELECT attempts FROM sift._test_maint_rel_stats('slice', false, 'derived_refresh')")"
diag "slice manifest before=$before after=$(version) attempts=$attempts"
check "the scope refreshes while another summary of its table is locked" refreshed
tap_tx_release holder
check "the scope checks clean" test "$(sql sibling "SELECT count(*) FROM sift.check('slice', true)")" = 0
finish
