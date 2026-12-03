-- sift_table Top-N tournament: lift !spec->is_table restriction and verify MVCC,
-- col_delta updates, deletes, write-buffer inserts, OFFSET, and WITH TIES parity.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET sift.agg_force = on;

CREATE TABLE facts (
	id int NOT NULL,
	entity_id int,
	metric_i int8,
	metric_f float8,
	event_date date,
	event_ts timestamp,
	dim_code text
) USING sift_table;

INSERT INTO facts
SELECT
	i,
	CASE WHEN i % 23 = 0 THEN NULL ELSE (i * 37) % 100 END,
	CASE WHEN i % 19 = 0 THEN NULL ELSE ((i * 7919) % 50000)::int8 - 25000 END,
	CASE WHEN i % 997 = 0 THEN 'NaN'::float8 WHEN i % 29 = 0 THEN NULL WHEN i % 41 = 0 THEN -0.0 ELSE ((i * 13) % 10000) / 3.0 END,
	CASE WHEN i % 31 = 0 THEN NULL ELSE date '2024-01-01' + ((i * 17) % 400) END,
	timestamp '2024-01-01 00:00:00' + ((i * 29) % 1000000) * interval '1 second',
	'd' || (i % 15)
FROM generate_series(1, 20000) i;

VACUUM (ANALYZE) facts;

CREATE FUNCTION tn_check(tag text, q text, OUT tournament bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	got text;
	want text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
	tournament := jsonb_path_query_first(j, '$.**."Top-N Candidate Rows"') IS NOT NULL;
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO got;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO want;
	same := got IS NOT DISTINCT FROM want;
END $$;

CREATE TABLE cases (n serial, tag text, q text);
INSERT INTO cases (tag, q) VALUES
	('i8_desc',      'SELECT id, metric_i, dim_code FROM facts ORDER BY metric_i DESC NULLS LAST, id LIMIT 10 OFFSET 2'),
	('i8_asc_nf',    'SELECT id, metric_i, dim_code FROM facts ORDER BY metric_i ASC NULLS FIRST, id LIMIT 10 OFFSET 1'),
	('f8_desc_nan',  'SELECT id, metric_f FROM facts ORDER BY metric_f DESC NULLS LAST, id LIMIT 15'),
	('f8_asc',       'SELECT id, metric_f FROM facts ORDER BY metric_f ASC, id LIMIT 15'),
	('date_offset',  'SELECT id, event_date, dim_code FROM facts WHERE entity_id > 20 ORDER BY event_date DESC NULLS LAST, id LIMIT 8 OFFSET 5'),
	('ts_multi_key', 'SELECT id, entity_id, event_ts FROM facts ORDER BY entity_id NULLS LAST, event_ts DESC, id LIMIT 12'),
	('with_ties',    'SELECT id, entity_id FROM facts ORDER BY entity_id DESC NULLS LAST FETCH FIRST 5 ROWS WITH TIES');

-- 1) Cold columnar parts
SELECT 'cold' AS phase, n, tag, (tn_check(tag, q)).* FROM cases ORDER BY n;

-- 2) Unvacuumed write-buffer inserts + col_delta updates + deletes
INSERT INTO facts VALUES
	(20001, 999, 999999, 1e9, date '2026-01-01', timestamp '2026-01-01 00:00:00', 'wb_top'),
	(20002, -5, -999999, -1e9, date '2020-01-01', timestamp '2020-01-01 00:00:00', 'wb_bot');
UPDATE facts SET metric_i = 888888, dim_code = 'patched' WHERE id = 100;
DELETE FROM facts WHERE id IN (SELECT id FROM facts ORDER BY metric_i DESC NULLS LAST, id LIMIT 3);

SELECT 'dml' AS phase, n, tag, (tn_check(tag, q)).* FROM cases ORDER BY n;

-- 3) Rolled-back transaction must remain invisible
BEGIN;
INSERT INTO facts VALUES (30001, 10000, 9999999, 1e12, date '2030-01-01', timestamp '2030-01-01 00:00:00', 'rolled_back');
UPDATE facts SET metric_i = 7777777 WHERE id = 200;
ROLLBACK;

SELECT 'rollback' AS phase, n, tag, (tn_check(tag, q)).* FROM cases ORDER BY n;

DROP FUNCTION tn_check(text, text);
DROP TABLE cases, facts;
