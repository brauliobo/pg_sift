-- The quals of a sift_table whose constant its store cannot test exactly (a timestamptz against a timestamp column, a NaN, a numeric past the scale or the range of its leaf): the store
-- tests them as IS NOT NULL and leaves them to a recheck no scan of a table makes, so neither Sift Hybrid nor Sift Aggregate takes them as decided. Every answer is that of the query with
-- sift.enable_agg off and of the query the nodes refuse (a volatile qual is added); the node is shown for each, the hybrid one for the qual of the column's own type.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE tik (id int NOT NULL, tenant int NOT NULL, region int NOT NULL, ts timestamp NOT NULL, m numeric(10, 2), v float8, body text NOT NULL) USING sift_table;
INSERT INTO tik SELECT i, (i - 1) / 10, i % 7, timestamp '2026-01-01' + i * interval '1 minute', CASE WHEN i % 50 = 0 THEN 'NaN' ELSE (i % 100) / 4.0 END,
	CASE WHEN i % 40 = 0 THEN 'NaN'::float8 ELSE i % 9 END, concat_ws(' ', CASE WHEN i % 2 = 0 THEN 'common' END, 'tok' || i % 13, 'base')
FROM generate_series(1, 100000) i; -- the tenants of the queries in a few granules: the size at which the planner takes the hybrid node for them
CREATE INDEX tik_text ON tik USING sift (body);
ANALYZE tik;
SELECT busy FROM sift.table_maintain('tik') \gset
RESET client_min_messages;
SET effective_cache_size = '8kB';
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION tik_node(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; n text := 'other';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift (Hybrid|Aggregate)' THEN n := substring(l from 'Custom Scan \((Sift [A-Za-z ]+)\)'); END IF;
	END LOOP;
	RETURN n;
END $$;

CREATE FUNCTION tik_rows(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE 'SELECT x::text FROM (' || q || ') x';
END $$;

CREATE FUNCTION tik_diff(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE a text[]; b text[]; c text[]; agg text := current_setting('sift.enable_agg');
BEGIN
	a := ARRAY(SELECT tik_rows(q) ORDER BY 1);
	b := ARRAY(SELECT tik_rows(regexp_replace(q, 'WHERE ', 'WHERE random() < 2 AND ')) ORDER BY 1);
	PERFORM set_config('sift.enable_agg', 'off', true);
	c := ARRAY(SELECT tik_rows(q) ORDER BY 1);
	PERFORM set_config('sift.enable_agg', agg, true);
	RETURN (a IS DISTINCT FROM b)::int + (a IS DISTINCT FROM c)::int;
END $$;

CREATE DOMAIN tik_date_arr AS date[];
CREATE TABLE tik_q (name text PRIMARY KEY, q text);
INSERT INTO tik_q VALUES
	('ts_same_type',	$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND ts > '2026-01-01 02:00'::timestamp AND body @@> 'common' GROUP BY region$q$),
	('ts_tstz',		$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND ts > '2026-01-01 02:00'::timestamptz AND body @@> 'common' GROUP BY region$q$),
	('m_nan',		$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND m = 'NaN'::numeric AND body @@> 'common' GROUP BY region$q$),
	('m_past_range',	$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND m > 1e20::numeric AND body @@> 'common' GROUP BY region$q$),
	('m_in_nan',		$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND m IN (1.00, 'NaN'::numeric) AND body @@> 'common' GROUP BY region$q$),
	('m_digits',		$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND m = 2.505 AND body @@> 'common' GROUP BY region$q$),
	('v_nan',		$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND v = 'NaN'::float8 AND body @@> 'common' GROUP BY region$q$),
	('v_in_nan',		$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND v IN (1.0, 'NaN'::float8) AND body @@> 'common' GROUP BY region$q$),
	('ts_in_tstz',		$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND ts = ANY(ARRAY['2026-01-01 02:00'::timestamptz, '2026-01-01 03:30'::timestamptz]) GROUP BY region$q$),
	('ts_in_date',		$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND ts = ANY(ARRAY['2026-01-01'::date, '2026-01-02'::date]) GROUP BY region$q$),
	('ts_in_date_dom',	$q$SELECT region, count(*) FROM tik WHERE tenant < 300 AND ts = ANY(ARRAY['2026-01-01', '2026-01-02']::tik_date_arr) GROUP BY region$q$),
	('ts_tstz_count',	$q$SELECT count(*) FROM tik WHERE ts > '2026-02-01'::timestamptz AND body @@> 'common'$q$),
	('or_tstz',		$q$SELECT count(*) FROM (SELECT id FROM tik WHERE (body @@> 'tok3' OR id = 5) AND ts > '2026-02-01'::timestamptz OFFSET 0) s$q$),
	('or_v_in_nan',		$q$SELECT count(*) FROM (SELECT id FROM tik WHERE (body @@> 'tok3' OR id = 5) AND v IN (1.0, 'NaN'::float8) OFFSET 0) s$q$);
SELECT name, tik_node(q) AS node, tik_diff(q) AS diff FROM tik_q ORDER BY name;

DROP TABLE tik, tik_q;
DROP FUNCTION tik_node(text), tik_rows(text), tik_diff(text);
DROP DOMAIN tik_date_arr;
