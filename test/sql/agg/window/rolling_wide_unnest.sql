-- Rolling ROWS BETWEEN windows (multi-frame single-scan, serial & parallel),
-- wide (>64 column) batch aggregation, and parallel UNNEST with dictionary-encoded text arrays.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

-- 1. Rolling ROWS BETWEEN windows & multi-frame sharing same PARTITION BY / ORDER BY
CREATE TABLE win_facts (
	id int NOT NULL,
	entity_id int NOT NULL,
	event_date int NOT NULL,
	metric_i int,
	metric_f float8
) WITH (autovacuum_enabled = false);

INSERT INTO win_facts
SELECT
	i,
	i % 40 AS entity_id,
	(i * 17) % 200 AS event_date,
	CASE WHEN i % 7 = 0 THEN NULL ELSE ((i * 29) % 100) - 30 END AS metric_i,
	CASE WHEN i % 11 = 0 THEN NULL ELSE ((i * 13) % 50) * 0.5 END AS metric_f
FROM generate_series(1, 8000) AS i;

CREATE INDEX win_facts_col ON win_facts USING sift_col (entity_id, event_date, id, metric_i, metric_f)
	WITH (key_order = 'entity_id');
VACUUM (FREEZE, ANALYZE) win_facts;

CREATE FUNCTION cmp_query(q text)
RETURNS TABLE (rows bigint, differ bigint)
LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'CREATE TEMP TABLE _s AS ' || q;
	SELECT count(*) INTO rows FROM _s;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _h AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) INTO differ FROM (
		(SELECT * FROM _s EXCEPT ALL SELECT * FROM _h)
		UNION ALL
		(SELECT * FROM _h EXCEPT ALL SELECT * FROM _s)
	) d;
	DROP TABLE _s, _h;
	RETURN NEXT;
END $$;

-- Verify Sift Window plans rolling multi-frame queries without falling back to WindowAgg
EXPLAIN (COSTS OFF)
SELECT id,
	sum(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 3 PRECEDING AND CURRENT ROW),
	avg(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING),
	min(metric_f) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 4 PRECEDING AND 1 PRECEDING),
	max(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN CURRENT ROW AND 3 FOLLOWING),
	first_value(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 2 PRECEDING AND CURRENT ROW)
FROM win_facts;

-- Parity in serial and parallel compute-thread modes
SET work_mem = '8MB';
SELECT 'win_serial_multi' AS label, * FROM cmp_query($q$
	SELECT id,
		count(*) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 3 PRECEDING AND CURRENT ROW) AS c3,
		sum(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 3 PRECEDING AND CURRENT ROW) AS s3,
		avg(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING) AS a5,
		sum(metric_f) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING) AS sf5,
		min(metric_f) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 4 PRECEDING AND 1 PRECEDING) AS minp,
		max(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN CURRENT ROW AND 3 FOLLOWING) AS maxf,
		first_value(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) AS fv2
	FROM win_facts
$q$);

SET max_parallel_workers_per_gather = 2;
SELECT 'win_par_multi' AS label, * FROM cmp_query($q$
	SELECT id,
		count(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 3 PRECEDING AND CURRENT ROW) AS c3,
		sum(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 3 PRECEDING AND CURRENT ROW) AS s3,
		avg(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING) AS a5,
		sum(metric_f) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING) AS sf5,
		min(metric_f) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 4 PRECEDING AND 1 PRECEDING) AS minp,
		max(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN CURRENT ROW AND 3 FOLLOWING) AS maxf,
		first_value(metric_i) OVER (PARTITION BY entity_id ORDER BY event_date, id ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) AS fv2
	FROM win_facts
$q$);

-- 2. Wide (>64 column) batch aggregation: 72 columns scanned in one Sift Aggregate batch (Format 2.1 sift_table)
DO $$
DECLARE
	cols text := 'entity_id int NOT NULL';
	ins_expr text := 'i % 25';
BEGIN
	FOR k IN 1..71 LOOP
		cols := cols || format(', m%s int NOT NULL', k);
		ins_expr := ins_expr || format(', (i + %s) %% 100', k);
	END LOOP;
	EXECUTE format('CREATE TABLE wide_facts (%s) USING sift_table WITH (autovacuum_enabled = false)', cols);
	EXECUTE format('INSERT INTO wide_facts SELECT %s FROM generate_series(1, 2000) AS i', ins_expr);
END $$;
VACUUM (FREEZE, ANALYZE) wide_facts;

CREATE FUNCTION check_wide_72()
RETURNS TABLE (label text, saw_sift bool, rows bigint, differ bigint)
LANGUAGE plpgsql AS $$
DECLARE
	aggs text := '';
	q text;
	plan_line text;
BEGIN
	label := 'wide_72_cols';
	saw_sift := false;
	FOR k IN 1..71 LOOP
		aggs := aggs || format(', sum(m%s) AS s%s', k, k);
	END LOOP;
	q := format('SELECT entity_id%s FROM wide_facts GROUP BY entity_id', aggs);
	PERFORM set_config('sift.agg_force', 'on', true);
	FOR plan_line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF position('Sift Aggregate' in plan_line) > 0 THEN
			saw_sift := true;
		END IF;
	END LOOP;
	SELECT c.rows, c.differ INTO rows, differ FROM cmp_query(q) c;
	PERFORM set_config('sift.agg_force', 'off', true);
	RETURN NEXT;
END $$;
SELECT * FROM check_wide_72();
DROP FUNCTION check_wide_72();

-- 3. Parallel UNNEST with dictionary-encoded text arrays (zero thread-0 string deep copy)
CREATE TABLE docs (
	entity_id int NOT NULL,
	metric int NOT NULL,
	items text[] NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO docs
SELECT
	i % 50 AS entity_id,
	(i % 100) + 1 AS metric,
	ARRAY[
		'tag_long_prefix_' || ((i * 7) % 120)::text,
		'tag_long_prefix_' || ((i * 13) % 120)::text,
		'tag_long_prefix_' || ((i * 23) % 120)::text
	] AS items
FROM generate_series(1, 25000) AS i;

CREATE INDEX docs_col ON docs USING sift_col (entity_id, metric, items);
VACUUM (FREEZE, ANALYZE) docs;

SET max_parallel_workers_per_gather = 2;
SELECT 'unnest_par_dict' AS label, * FROM cmp_query($q$
	SELECT item, count(*) AS c, sum(metric) AS sm
	FROM docs, LATERAL unnest(items) AS item
	GROUP BY item
$q$);

SELECT 'unnest_par_left' AS label, * FROM cmp_query($q$
	SELECT entity_id, item, count(*) AS c, sum(metric) AS sm
	FROM docs LEFT JOIN LATERAL unnest(items) AS item ON true
	WHERE entity_id < 10
	GROUP BY entity_id, item
$q$);

DROP FUNCTION cmp_query(text);
DROP TABLE win_facts, wide_facts, docs;
