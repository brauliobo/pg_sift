CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET TIME ZONE 'UTC';
\pset format unaligned
SET seq_page_cost = 10000;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '24MB';

CREATE TABLE fact (item_id int, ts date, deleted_at timestamptz, meta jsonb,
	c1 text, c2 text, c3 text, c4 text, c5 text, c6 text, c7 text, c8 text, c9 text, c10 text);
INSERT INTO fact
SELECT i % 8, DATE '2024-01-01' + (i / 8) % 150,
       CASE WHEN i / 8 % 11 = 0 THEN TIMESTAMPTZ '2024-01-01 UTC' END,
       CASE WHEN i / 8 % 19 = 0 THEN '{}'::jsonb ELSE jsonb_build_object('score', (i / 8 % 128) * 0.25) END,
       'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j'
FROM generate_series(1, 100000) i; -- 13 granules across two parts, with mixed NULLs in each full granule
VACUUM (FREEZE, ANALYZE) fact;

CREATE FUNCTION check_granule_reads(idx regclass, OUT same bool, OUT bounded bool, OUT windowed bool)
LANGUAGE plpgsql AS $$
DECLARE
	q constant text := $q$
		SELECT date_trunc('month', ts), count(*), avg((meta->>'score')::float8)
		FROM fact WHERE item_id IN (0, 1, 2, 3, 4, 5, 6, 7) AND ts >= DATE '2024-01-16' AND deleted_at IS NULL GROUP BY 1
	$q$;
	plan jsonb;
	got jsonb;
	want jsonb;
	blocks int;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY r.date_trunc) FROM (' || q || ') r' INTO got;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
	plan := plan #> '{0,Plan}';
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY r.date_trunc) FROM (' || q || ') r' INTO want;
	same := got = want;
	SELECT ceil(sum(bytes) / current_setting('block_size')::numeric) INTO blocks
	FROM sift.col_sections(idx)
	WHERE (section = 'chunks' AND (leaf IN ('item_id', 'ts', 'deleted_at', 'score') OR leaf LIKE 'meta.%'))
	   OR section IN ('granule_tid', 'dicts', 'zones_tstride', 'scope_meta', 'tid_index', 'manifest_meta');
	bounded := (plan->>'Custom Plan Provider' = 'Sift Aggregate'
		AND (plan->>'Shared Hit Blocks')::int + (plan->>'Shared Read Blocks')::int <= 1.6 * blocks);
	windowed := coalesce((plan #>> '{Sift,I/O and Memory,Windowed Granules}')::int >= 12
		AND (plan #>> '{Sift,I/O and Memory,Windowed Parts}')::int >= 2
		AND (plan #>> '{Sift,I/O and Memory,Granule Read Batches}')::int >= 2, false);
END
$$;

CREATE INDEX fact_col ON fact USING sift_col (item_id, ts, deleted_at, meta, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10)
	WITH (key_order = 'item_id, ts', paths = 'meta.* float8');
SELECT * FROM check_granule_reads('fact_col');
DROP INDEX fact_col;

CREATE INDEX fact_col ON fact USING sift_col (item_id, ts, deleted_at, meta, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10)
	WITH (key_order = 'item_id, ts', paths = 'meta.score float8');
SELECT * FROM check_granule_reads('fact_col');

DROP FUNCTION check_granule_reads(regclass);
DROP TABLE fact;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
