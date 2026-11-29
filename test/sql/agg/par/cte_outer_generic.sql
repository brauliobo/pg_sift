-- Generic aggregates referencing columns of a preserved outer-join side (including a pulled-up CTE with an outer join and COALESCE key, and a materialized CTE) must deparse their Parallel Restriction reason against the query range table without a bogus varno error.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;

CREATE TABLE dim_b (set_id int, value_num int);
INSERT INTO dim_b SELECT i % 12, CASE WHEN i % 7 = 0 THEN NULL ELSE (i * 7) % 40 END FROM generate_series(1, 30) i;

CREATE TABLE dim_a (id int PRIMARY KEY, set_id int, value_num int);
INSERT INTO dim_a SELECT i, i % 12, CASE WHEN i % 3 = 0 THEN NULL ELSE i % 40 END FROM generate_series(1, 60) i;
CREATE INDEX dim_a_col ON dim_a USING sift_col (id, set_id, value_num);

CREATE TABLE events (id int, dim_a_id int, kind text, qty int, tags text[]);
INSERT INTO events
SELECT i, CASE WHEN i % 11 = 0 THEN NULL ELSE 1 + i % 60 END, 'k' || (i % 5), i % 13,
       ARRAY['t' || (i % 3), 't' || (i % 5)]
FROM generate_series(1, 300) i;
CREATE INDEX events_col ON events USING sift_col (id, dim_a_id, kind, qty);
CREATE INDEX events_dim_a ON events (dim_a_id);

CREATE TABLE events_tbl (LIKE events) USING sift_table;
INSERT INTO events_tbl SELECT * FROM events;
CREATE INDEX events_tbl_dim_a ON events_tbl (dim_a_id);

VACUUM ANALYZE dim_a;
VACUUM ANALYZE dim_b;
VACUUM ANALYZE events;
VACUUM ANALYZE events_tbl;

CREATE FUNCTION parity_ok(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'SELECT string_agg(r::text, E''\n'') FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT string_agg(r::text, E''\n'') FROM (' || q || ') r' INTO b;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

SET max_parallel_workers_per_gather = 2;

-- left/cte_oj/coalesce_s on sift_table and on heap+sift_col, plus materialized CTE fact
SELECT
	parity_ok($q$
		WITH s AS (
			SELECT a.id AS k0, coalesce(a.value_num, g.value_num) AS k, g.value_num AS k2, a.set_id AS g
			FROM dim_a a LEFT JOIN dim_b g ON g.set_id = a.set_id
			WHERE a.id < 40
		)
		SELECT f.kind, array_agg(f.id ORDER BY f.id), string_agg(DISTINCT f.tags[1], ',' ORDER BY f.tags[1])
		FROM (SELECT * FROM events_tbl) f LEFT JOIN s ON f.dim_a_id = coalesce(s.k, s.k2)
		WHERE f.tags && ARRAY['t0', 't4']
		GROUP BY f.kind ORDER BY 1
	$q$) AS cte_oj_coalesce_tbl,
	parity_ok($q$
		WITH s AS (
			SELECT a.id AS k0, coalesce(a.value_num, g.value_num) AS k, g.value_num AS k2, a.set_id AS g
			FROM dim_a a LEFT JOIN dim_b g ON g.set_id = a.set_id
			WHERE a.id < 40
		)
		SELECT f.kind, array_agg(f.id ORDER BY f.id), string_agg(DISTINCT f.tags[1], ',' ORDER BY f.tags[1])
		FROM (SELECT * FROM events) f LEFT JOIN s ON f.dim_a_id = coalesce(s.k, s.k2)
		WHERE f.tags && ARRAY['t0', 't4']
		GROUP BY f.kind ORDER BY 1
	$q$) AS cte_oj_coalesce_col,
	parity_ok($q$
		WITH s AS (
			SELECT a.id AS k0, coalesce(a.value_num, g.value_num) AS k, g.value_num AS k2, a.set_id AS g
			FROM dim_a a LEFT JOIN dim_b g ON g.set_id = a.set_id
			WHERE a.id < 40
		), fc AS MATERIALIZED (SELECT * FROM events)
		SELECT f.kind, array_agg(f.id ORDER BY f.id), string_agg(DISTINCT f.tags[1], ',' ORDER BY f.tags[1])
		FROM fc f LEFT JOIN s ON f.dim_a_id = s.k AND f.qty = s.g
		WHERE f.tags && ARRAY['t0', 't4']
		GROUP BY f.kind ORDER BY 1
	$q$) AS cte_oj_mat_fact;

-- Verify Parallel Restriction deparses a generic aggregate over a preserved dimension column cleanly
CREATE FUNCTION serial_reason(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (VERBOSE, COSTS OFF) ' || q LOOP
		IF l LIKE '%Parallel Restriction:%' THEN RETURN btrim(l); END IF;
	END LOOP;
	RETURN 'none';
END $$;

SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET seq_page_cost = 10000;

SELECT serial_reason($q$
	WITH s AS (
		SELECT a.id AS k0, coalesce(a.value_num, g.value_num) AS k, g.value_num AS k2
		FROM dim_a a LEFT JOIN dim_b g ON g.set_id = a.set_id
		WHERE a.id < 40
	)
	SELECT f.kind, array_agg(f.id ORDER BY f.id)
	FROM (SELECT * FROM events WHERE id <= 20) f LEFT JOIN s ON f.dim_a_id = coalesce(s.k, s.k2)
	GROUP BY f.kind ORDER BY 1
$q$) AS preserved_agg_serial_because;

DROP FUNCTION parity_ok(text), serial_reason(text);
DROP TABLE events_tbl, events, dim_a, dim_b;
DROP EXTENSION pg_sift;
