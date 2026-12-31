-- Compute-thread parallel GROUP BY on a dictionary-encoded text key (par/group_dict):
-- verifies threaded folding, zero replay, and parity against parallel-off and seqscan.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.agg_force = on;
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 2;
SET work_mem = '128MB';
SET parallel_setup_cost = 10000000;
SET parallel_tuple_cost = 10000000;
CREATE TABLE gd_facts (
	id int NOT NULL,
	tag text COLLATE "C",
	tag_n text COLLATE "C",
	v float8,
	v_n float8
) WITH (autovacuum_enabled = false);
INSERT INTO gd_facts
SELECT
	i,
	'd_' || (i % 300),
	CASE WHEN i % 100 = 7 THEN NULL ELSE 'd_' || (i % 300) END,
	((i * 29) % 1000)::float8 / 4.0,
	CASE
		WHEN i % 100 = 23 THEN NULL
		WHEN i = 50000 THEN 'NaN'::float8
		ELSE ((i * 29) % 1000)::float8 / 4.0
	END
-- why: compute threads require at least 16 granules of 8,192 rows (SIFT_PAR_ITEMS_MIN)
FROM generate_series(1, 140000) i;
CREATE INDEX gd_facts_col ON gd_facts USING sift_col (id, tag, tag_n, v, v_n) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) gd_facts;
CREATE FUNCTION gd_check(q text, OUT threaded bool, OUT replayed bigint, OUT same_par bool, OUT same_pg bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	got_par text;
	got_ser text;
	want_pg text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('max_parallel_workers_per_gather', '2', true);
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
	threaded := coalesce(jsonb_path_query_first(j, '$.**."Folded By Threads"')::bigint, 0) > 0;
	replayed := coalesce(jsonb_path_query_first(j, '$.**."Replayed After Threading"')::bigint, 0);
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO got_par;
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO got_ser;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO want_pg;
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('max_parallel_workers_per_gather', '2', true);
	same_par := got_par IS NOT DISTINCT FROM got_ser;
	same_pg := got_par IS NOT DISTINCT FROM want_pg;
END $$;
\pset format unaligned
SELECT tag, (gd_check(q)).* FROM (VALUES
	('count_filtered', 'SELECT tag, count(*) FROM gd_facts WHERE v > 100.0 GROUP BY tag'),
	('fsum_fast',      'SELECT tag, count(*), sum(v) FROM gd_facts GROUP BY tag'),
	('fsum_filtered',  'SELECT tag, count(*), sum(v) FROM gd_facts WHERE v >= 50.0 GROUP BY tag'),
	('fsum_null_nan',  'SELECT tag_n, count(*), sum(v_n) FROM gd_facts GROUP BY tag_n')
) AS v(tag, q) ORDER BY tag;
DROP FUNCTION gd_check(text);
DROP TABLE gd_facts;
