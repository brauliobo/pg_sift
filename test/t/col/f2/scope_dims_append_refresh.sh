#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 5
node_init da 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
sift.test_limits = 'f2_granule_rows=256'"
node_start da || bail "start failed"

out=$(sql da <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE members(parent_id int, team int, PRIMARY KEY(parent_id, team));
INSERT INTO members SELECT i, i%4 FROM generate_series(1,64) i;
CREATE TABLE facts(id int PRIMARY KEY, parent_id int NOT NULL, day date NOT NULL, geo text, attr text, amount int);
INSERT INTO facts
 SELECT i, 1+i%64, date '2025-01-01'+(i/64%180), 'g'||(i%376), 'a'||(i%8), i%19
 FROM generate_series(1,16384) i;
VACUUM (FREEZE, ANALYZE) facts, members;
CREATE INDEX facts_col ON facts USING sift_col(id,parent_id,day,geo,attr,amount)
 WITH(key_order='parent_id,day', time_slice='1 month', track_changes='ctid', preagg='off');
CREATE INDEX team_scope ON facts USING sift_scope(parent_id,day)
 WITH(base='facts_col', pairs='members(parent_id,team)', dims='geo,attr', measures='amount', refresh='manual');
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null

-- Append 16 rows introducing new dimension values beyond the initial 384-entry dict.
INSERT INTO facts
 SELECT -i, 1, date '2025-02-10', 'new'||i, 'new_attr'||(i%4), i%19
 FROM generate_series(16,31) i;
SELECT sift.merge('facts_col', true) \g /dev/null
SELECT 'maintain', status FROM sift.maintain('team_scope');
SELECT 'append', full_builds, COALESCE(rebuild_reason, '')
 FROM sift._test_f2_scope_refresh_stats(false);

-- Subsequent small append rounds should stay incremental after the overflow rebuild.
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
INSERT INTO facts
 SELECT -100 - i, 1, date '2025-02-11', 'more'||i, 'more_attr'||(i%4), i%19
 FROM generate_series(1,16) i;
SELECT sift.merge('facts_col', true) \g /dev/null
SELECT 'maintain2', status FROM sift.maintain('team_scope');
SELECT 'append2', full_builds, COALESCE(rebuild_reason, '')
 FROM sift._test_f2_scope_refresh_stats(false);

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
INSERT INTO facts
 SELECT -200 - i, 2, date '2025-02-12', 'more2_'||i, 'more2_attr'||(i%4), i%19
 FROM generate_series(1,16) i;
SELECT sift.merge('facts_col', true) \g /dev/null
SELECT 'maintain3', status FROM sift.maintain('team_scope');
SELECT 'append3', full_builds, COALESCE(rebuild_reason, '')
 FROM sift._test_f2_scope_refresh_stats(false);

-- Parity check against PostgreSQL heap scan.
CREATE TEMP TABLE actual AS
 SELECT attr, count(*), sum(amount) FROM facts
 WHERE parent_id IN (SELECT parent_id FROM members WHERE team=1) GROUP BY 1;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;
CREATE TEMP TABLE expected AS
 SELECT attr, count(*), sum(amount) FROM facts
 WHERE parent_id IN (SELECT parent_id FROM members WHERE team=1) GROUP BY 1;
RESET sift.enable_agg;
RESET sift.enable_scan;
RESET sift.enable_col_scan;
SELECT 'parity', count(*) FROM (
 (TABLE expected EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE expected)
) d;
SELECT 'errors', count(*) FROM sift.check('team_scope', true);
SQL
) || bail "test query failed"
while read -r line; do diag "$line"; done <<<"$out"
check "first append past 384 entries refreshes incrementally" grep -Fxq 'append|0|none' <<<"$out"
check "second small append refreshes incrementally" grep -Fxq 'append2|0|none' <<<"$out"
check "third small append refreshes incrementally" grep -Fxq 'append3|0|none' <<<"$out"
check "parity holds after overflow and incremental appends" grep -Fxq 'parity|0' <<<"$out"
check "scope check passes after overflow and incremental appends" grep -Fxq 'errors|0' <<<"$out"
finish
