\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '64MB';
SELECT set_config('cube.q', $$SELECT entity, m.key, count(*), count(DISTINCT id), count(DISTINCT entity),
       count(DISTINCT id) FILTER (WHERE m.value::float8 < 6), round(avg(m.value::float8)::numeric, 6)
    FROM events CROSS JOIN LATERAL jsonb_each_text(scores) m$$, false) \g /dev/null
CREATE FUNCTION pg_temp.counters(q text, OUT blocks int8, OUT bytes int8) LANGUAGE plpgsql AS $$
BEGIN
	PERFORM sift._test_f2_preagg_soa_stats(true);
	EXECUTE q;
	SELECT blocks_read, stream_bytes_decoded INTO blocks, bytes FROM sift._test_f2_preagg_soa_stats();
END $$;
-- The query on the rows of the first granule (zone maps drop the others), every cell read from the summary: what
-- decoding the first granule costs.
-- stored: the summary answers; skipped: the query decodes no more than that first granule, nothing of the rest.
CREATE FUNCTION pg_temp.cube_case(label text, cond text, sel text DEFAULT current_setting('cube.q')) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
	q text := sel || ' WHERE ' || cond || ' GROUP BY 1, 2';
	first record;
	s record;
	plan jsonb;
BEGIN
	PERFORM set_config('sift.agg_force', 'on', true);
	first := pg_temp.counters(sel || ' WHERE ' || cond || ' AND id <= 128 GROUP BY 1, 2');
	PERFORM set_config('sift.agg_force', 'off', true);
	PERFORM sift._test_f2_preagg_soa_stats(true);
	plan := pg_temp.derived_plan(q);
	s := sift._test_f2_preagg_soa_stats();
	RETURN concat_ws('|', current_setting('cube.codes') || ' codes ' || label, pg_temp.derived_uses(plan, 'events_pa'),
					 s.blocks_read <= first.blocks AND s.stream_bytes_decoded <= first.bytes, pg_temp.derived_same(q));
END $$;
\set rows 4096
\set span 4096
\set regions 4
\ir test/common/sql/col/f2/map_cube_cost_case.sql
\set regions 16
\ir test/common/sql/col/f2/map_cube_cost_case.sql
\set regions 250
\ir test/common/sql/col/f2/map_cube_cost_case.sql
\set span 128
\set regions 16
\ir test/common/sql/col/f2/map_cube_cost_case.sql
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
