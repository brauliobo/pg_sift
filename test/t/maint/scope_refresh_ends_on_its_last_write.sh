#!/usr/bin/env bash
# A scope refresh that leaves free pages it cannot truncate (not at its tail) ends with that write: it asks for no further step,
# since a scope has no idle tail to move and the next step could only find nothing to do.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 3
node_init ends 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.maintenance_naptime = 200
sift.derived_refresh_delay = '30min'
log_min_messages = debug1
sift.test_limits = 'f2_granule_rows=64'"
node_start ends || bail "start"
sql ends <<'SQL' >/dev/null || bail "fixture"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
CREATE TABLE memberships(member_id int, bucket int, PRIMARY KEY(member_id, bucket));
INSERT INTO memberships SELECT i, i%4 FROM generate_series(1,32) i;
CREATE INDEX membership_log ON memberships USING sift_col(member_id, bucket) WITH(track_changes='ctid');
CREATE TABLE samples(id int PRIMARY KEY, member_id int, day date, val int);
CREATE INDEX source_idx ON samples USING sift_col(id, member_id, day, val) WITH(key_order='id', preagg='off', track_changes='ctid');
INSERT INTO samples SELECT i, 1+i%32, date '2025-01-01'+i%7, i%13 FROM generate_series(1,2048) i;
VACUUM (FREEZE, ANALYZE) samples;
CREATE INDEX slice ON samples USING sift_scope(member_id, day)
 WITH(pairs='memberships(member_id,bucket)', measures='val', refresh='async');
SQL
version() { sql ends "SELECT manifest_version FROM sift._test_f2_meta('slice')"; }
before=$(version)
sql ends "INSERT INTO samples SELECT i, 1+i%32, date '2025-01-01'+i%7, i%13 FROM generate_series(2049,2176) i" >/dev/null || bail "changes"
base_idle() {
	[[ $(sql ends "SELECT NOT EXISTS(SELECT FROM sift_internal.maint_queue() WHERE relation='source_idx'::regclass)") == t ]]
}
wait_for base_idle 30 || bail "base jobs did not settle"
off=$(node_log ends | wc -l)
sql ends "SELECT sift._test_maint_enqueue('slice', 10)" >/dev/null || bail "make the refresh due"
drained() { [[ $(sql ends "SELECT pending FROM sift._test_maint_stats()") == 0 ]]; }
wait_for drained 30 || bail "the refresh did not drain"
slice=$(sql ends "SELECT 'slice'::regclass::oid")
read -r claims empty <<<"$(node_log ends | tail -n "+$((off+1))" |
	awk -v c="claim=$slice " 'index($0, "sift derived " c) {split($0, a, "wal="); n++; z += a[2]+0 == 0} END {print n+0, z+0}')"
diag "slice manifest before=$before after=$(version) claims=$claims zero-WAL=$empty"
check "the scope refreshes" test "$(version)" != "$before"
check "no refresh claim finds nothing to do" test "$empty" -eq 0
check "the scope checks clean" test "$(sql ends "SELECT count(*) FROM sift.check('slice', true)")" = 0
finish
