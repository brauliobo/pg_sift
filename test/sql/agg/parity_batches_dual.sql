\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET enable_seqscan = off;
SET work_mem = '1MB';
SET jit = off;
SET max_parallel_workers_per_gather = 2;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;

CREATE TABLE docs (id int, category_id int, counter_a int[], items jsonb);
WITH values AS (
	SELECT array_agg(nullif(i % 13, 0)) AS counter_a,
	       jsonb_agg(jsonb_build_object('type', i % 5, 'value_num', nullif(i % 13, 0))) AS items
	FROM generate_series(1, 1025) i
)
INSERT INTO docs
SELECT i, i % 3, CASE WHEN i % 11 = 0 THEN '{}' ELSE counter_a END,
       CASE WHEN i % 11 = 0 THEN '[]' ELSE items END
FROM generate_series(1, 65) i CROSS JOIN values;
CREATE INDEX docs_idx ON docs USING sift_col (id, category_id, counter_a, items)
	WITH (paths = 'items[]{type int4, value_num int4}');

CREATE TABLE facts (id int, category_id int, value_num int, value_txt text COLLATE "C");
INSERT INTO facts
SELECT i, i % 7, CASE WHEN i % 11 = 0 THEN NULL WHEN i % 5 = 0 THEN i % 97 ELSE 0 END,
       lpad((i / 8)::text, 5, '0') || repeat('x', 160)
FROM generate_series(1, 66048) i; -- The limit exceeds 65535, with enough input left to prune and a tie across the boundary.
CREATE INDEX facts_idx ON facts USING sift_col (id, category_id, value_num, value_txt);
VACUUM (FREEZE, ANALYZE) docs, facts;

CREATE FUNCTION pg_temp.same(q text, ordered boolean, plan_pattern text, mem text, setup_cost text)
RETURNS TABLE(matching boolean, pushed boolean) LANGUAGE plpgsql AS $$
DECLARE stock text; sifted text;
BEGIN
	PERFORM set_config('work_mem', mem, true), set_config('parallel_setup_cost', setup_cost, true);
	SET LOCAL sift.enable_agg = off;
	IF ordered THEN EXECUTE format('SELECT array_agg(r::text)::text FROM (%s) r', q) INTO stock;
	ELSE stock := sift_helpers.sorted_rows(q); END IF;
	SET LOCAL sift.enable_agg = on;
	IF ordered THEN EXECUTE format('SELECT array_agg(r::text)::text FROM (%s) r', q) INTO sifted;
	ELSE sifted := sift_helpers.sorted_rows(q); END IF;
	matching := stock IS NOT NULL AND stock = sifted;
	pushed := sift_helpers.plan_text(q) ~ plan_pattern;
	RETURN NEXT;
END $$;

SELECT name, matching, pushed
FROM (VALUES
	('array expansion', $$SELECT category_id, e, count(*) FROM docs CROSS JOIN LATERAL unnest(counter_a) e
		WHERE e > 3 GROUP BY category_id, e$$, false, 'Expansion: Lateral unnest', '24MB', '1000000'),
	('JSONB expansion', $$SELECT category_id, e.type, count(*), sum(e.value_num) FROM docs
		LEFT JOIN LATERAL jsonb_to_recordset(items) e(type int, value_num int) ON e.value_num > 3
		GROUP BY category_id, e.type$$, false, 'Expansion: Left lateral jsonb_to_recordset', '24MB', '1000000'),
	('ordered aggregates', $$SELECT category_id, mode() WITHIN GROUP (ORDER BY value_num),
		percentile_cont(0.83) WITHIN GROUP (ORDER BY value_num),
		percentile_cont(ARRAY[0.25, 0.83, 0.99]) WITHIN GROUP (ORDER BY value_num),
		percentile_disc(0.91) WITHIN GROUP (ORDER BY value_num) FROM facts GROUP BY category_id$$,
		false, 'Parallel Custom Scan \(Sift Aggregate\)', '1MB', '0'),
	('skewed mode', $$SELECT mode() WITHIN GROUP (ORDER BY (CASE WHEN id < 33024 THEN 0 ELSE id END)) FROM facts$$,
		false, 'Custom Scan \(Sift Aggregate\)', '128kB', '0'),
	('sort', $$SELECT value_txt, count(*) FROM facts GROUP BY value_txt ORDER BY count(*) DESC, value_txt$$,
		true, 'Custom Scan \(Sift Sort\)', '1MB', '1000000'),
	('rank', $$SELECT * FROM (SELECT id, category_id, rank() OVER
		(PARTITION BY category_id ORDER BY value_num DESC NULLS LAST) FROM facts WHERE id < 2049) f
		WHERE rank <= 5 ORDER BY category_id, rank, id$$, true, 'Custom Scan \(Sift Window\)', '1MB', '0'),
	('latest', $$SELECT * FROM (SELECT category_id, ROW(id, value_num),
		row_number() OVER (PARTITION BY category_id ORDER BY value_num + 1 DESC NULLS LAST, id) AS counter_a
		FROM facts WHERE id < 2049) f WHERE counter_a <= 2 ORDER BY category_id, counter_a$$,
		true, 'array_agg', '1MB', '0'),
	('integer top-n ties', $$SELECT id FROM facts ORDER BY value_num DESC NULLS LAST FETCH FIRST 10000 ROWS WITH TIES$$,
		false, 'Custom Scan \(Sift Top-N\)', '1MB', '1000000'),
	('large tournament', $$SELECT id, category_id FROM facts ORDER BY value_num DESC NULLS LAST, id LIMIT 65537$$,
		true, 'Custom Scan \(Sift Top-N\)', '24MB', '1000000'),
	('wide top-n', $$SELECT id, category_id FROM facts ORDER BY value_txt, id LIMIT 65537$$,
		true, 'Custom Scan \(Sift Ordered Scan\)', '24MB', '1000000'),
	('wide top-n ties', $$SELECT id, category_id FROM facts ORDER BY value_txt FETCH FIRST 65537 ROWS WITH TIES$$,
		false, 'Custom Scan \(Sift Ordered Scan\)', '1MB', '1000000')
) AS cases(name, q, ordered, plan_pattern, mem, setup_cost)
CROSS JOIN LATERAL pg_temp.same(q, ordered, plan_pattern, mem, setup_cost)
ORDER BY name;

DROP TABLE docs, facts;
DROP EXTENSION pg_sift_helpers, pg_sift;
