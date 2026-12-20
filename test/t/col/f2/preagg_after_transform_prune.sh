#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 6
node_init prune 0 "autovacuum = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=128'"
node_start prune || bail "start"

sql prune <<'SQL' >/dev/null || bail "fixture"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.format_version = '2.4';
CREATE TABLE facts(id int PRIMARY KEY, grp int, amount int);
INSERT INTO facts SELECT i, i%4, i FROM generate_series(1,512) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_col ON facts USING sift_col(id,grp,amount)
 WITH(key_order='id', track_changes='ctid', preagg='off');
CREATE INDEX totals ON facts USING sift_preagg(grp) INCLUDE(amount)
 WITH(granularity='part', refresh='manual');
CREATE FUNCTION log_stats(regclass, bool) RETURNS text AS '$libdir/pg_sift', 'sift_test_transform_log_stats' LANGUAGE C;
SQL

refresh() {
	local result
	result=$(node_psql prune -v id="$1" -f "$SIFT_REPO/test/common/sql/col/f2/derived.sql" -f - <<'SQL'
SET sift.agg_force = on;
UPDATE facts SET amount = amount + 1 WHERE id = :id;
DELETE FROM facts WHERE id = :id + 1;
VACUUM (FREEZE, ANALYZE) facts;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('totals') \g /dev/null
\set q 'SELECT grp, count(*), sum(amount) FROM facts GROUP BY grp'
SELECT pg_temp.derived_same(:'q'), pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'totals'),
       value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SQL
	) || bail "refresh $1"
	check "$2 refresh matches PostgreSQL after update and delete" test "${result%%|*}" = t
	check "$2 refresh serves stored totals without rescanning the base" test "${result#*|}" = 't|t'
}

events="SELECT split_part(log_stats('facts_col',false),'|',5)"
refresh 100 first
check "first refresh leaves a transform to prune" test "$(sql prune "$events")" -gt 0
sql prune 'VACUUM facts' >/dev/null || bail "prune"
check "VACUUM pruned all acknowledged transforms" test "$(sql prune "$events")" = 0
refresh 200 second
finish
