\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.agg_force = on;
CREATE SCHEMA live_delta;
SET search_path = live_delta, public;
SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'), split_part(current_setting('unix_socket_directories'), ',', 1))) \g /dev/null
SELECT dblink_exec('writer', 'SET sift.async_maintenance = off') \g /dev/null

CREATE FUNCTION pg_temp.coverage(label text, q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	p jsonb := pg_temp.derived_plan(q);
	c jsonb := p->'Sift'->'Derived Coverage';
BEGIN
	RETURN concat_ws('|', label, pg_temp.derived_same(q), p->>'Derived Index', c->>'Direct Granules',
		c->>'Corrected Granules', c->>'Column Delta Rows', c->>'Deleted Rows Subtracted',
		c->>'Unrelated Updates Ignored', c->>'Inserted Rows Scanned', (c->>'Overlay Peak Bytes')::bigint > 0,
		p->'Sift'->'Preaggregate Rollups'->>'Global Rollups Used', c->>'Fallback Reason');
END $$;
\set q 'SELECT grp, count(*), sum(v), avg(v), min(v), max(v) FROM facts GROUP BY grp'
\set grain part
\ir test/common/sql/col/f2/live_delta.sql
\set grain granule
\ir test/common/sql/col/f2/live_delta.sql
\set grain global
\ir test/common/sql/col/f2/live_delta.sql
SELECT 'owners', bool_and(backend_visits > 0) AND count(*) = 17
FROM sift._test_phases()
WHERE phase_id = 'col.preagg.overlay' AND unit = 'count' AND resource_id IN (
    'live_apply.visits', 'patch_open.visits', 'patch_close.visits', 'patch_changes.visits', 'stage.visits', 'flush.visits',
    'adjust_part.visits',
    'append_row.visits',
    'changed_rows.visits',
    'correction_view.visits',
    'fold_global.visits',
    'live_parts.visits',
    'part_baseline.visits',
    'pending_mask.visits',
    'preagg_live.visits',
    'predicate_rows.visits',
    'prepare_live.visits');
SELECT dblink_disconnect('writer') \g /dev/null
DROP SCHEMA live_delta CASCADE;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
