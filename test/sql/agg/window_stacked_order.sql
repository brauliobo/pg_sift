-- Windows stacked over the groups of a Sift Aggregate, in sub-selects (CTEs) and in one query block, under an outer order the groups can be sorted for: each
-- window must still see its input in its own order (partition keys, then ORDER BY with its direction and NULLS placement), whatever order a parent asks the
-- groups for. A window whose order is not compatible with its parent's keeps the Sort between them. Every query runs with and without the pushdown: the
-- rows must be the same, and so must the sequence of the keys of the outer ORDER BY (column k), whose ties may come in any order.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = on;

CREATE TABLE events (entity_id int, cat text, subcat text, period date, val float8) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT g, 'c' || g % 3, CASE WHEN g % 47 = 0 THEN NULL ELSE 's' || g % 5 END,
	CASE WHEN g % 53 = 0 THEN NULL ELSE DATE '2024-01-01' + (g / 7 % 12) * 31 END, CASE WHEN g % 29 = 0 THEN NULL ELSE g * 37 % 101 END
	FROM generate_series(1, 6000) g;
CREATE INDEX events_col ON events USING sift_col (entity_id, cat, subcat, period, val);
VACUUM ANALYZE events;

\ir test/common/sql/agg/rows.sql

-- rows: the rows of q, each as text, sorted; keys: the values of its column k in the order q returns them
CREATE FUNCTION stacked_run(q text, OUT rows text[], OUT keys text[]) LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
	rows := '{}';
	keys := '{}';
	FOR r IN EXECUTE q LOOP
		rows := rows || r::text;
		keys := keys || r.k::text;
	END LOOP;
	rows := ARRAY(SELECT x FROM unnest(rows) x ORDER BY x);
END $$;

CREATE FUNCTION stacked_parity(q text, OUT nrows int, OUT same_rows bool, OUT same_order bool) LANGUAGE plpgsql AS $$
DECLARE pushed record;
	heap record;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	pushed := stacked_run(q);
	PERFORM set_config('sift.enable_agg', 'off', true);
	heap := stacked_run(q);
	PERFORM set_config('sift.enable_agg', 'on', true);
	nrows := cardinality(heap.rows);
	same_rows := pushed.rows IS NOT DISTINCT FROM heap.rows;
	same_order := pushed.keys IS NOT DISTINCT FROM heap.keys;
END $$;

CREATE TABLE stacked_cases (id int PRIMARY KEY, label text, q text);
INSERT INTO stacked_cases VALUES
	(1, 'conflicting: w2 by cat, period over lag by cat, subcat, period desc; order by cat', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val FROM grouped),
	w2 AS (SELECT *, jsonb_agg(jsonb_build_object('subcat', subcat, 'prev', prev_val)) OVER (PARTITION BY cat, period ORDER BY subcat) AS js FROM w1)
	SELECT cat AS k, * FROM w2 ORDER BY cat $q$),
	(2, 'conflicting: w2 by cat, period; order by cat, period', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val FROM grouped),
	w2 AS (SELECT *, count(prev_val) OVER (PARTITION BY cat, period) AS n FROM w1)
	SELECT cat || '/' || period AS k, * FROM w2 ORDER BY cat, period $q$),
	(3, 'compatible: w2 by cat; order by cat', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val FROM grouped),
	w2 AS (SELECT *, sum(prev_val) OVER (PARTITION BY cat) AS s FROM w1)
	SELECT cat AS k, * FROM w2 ORDER BY cat $q$),
	(4, 'compatible: w2 by cat; order by cat, subcat, period desc', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val FROM grouped),
	w2 AS (SELECT *, sum(prev_val) OVER (PARTITION BY cat) AS s FROM w1)
	SELECT (cat, subcat, period)::text AS k, * FROM w2 ORDER BY cat, subcat, period DESC $q$),
	(5, 'w2 by subcat; order by subcat desc', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val FROM grouped),
	w2 AS (SELECT *, count(*) OVER (PARTITION BY subcat) AS n FROM w1)
	SELECT subcat AS k, * FROM w2 ORDER BY subcat DESC $q$),
	(6, 'w2 by subcat; order by subcat desc nulls last', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val FROM grouped),
	w2 AS (SELECT *, count(*) OVER (PARTITION BY subcat) AS n FROM w1)
	SELECT subcat AS k, * FROM w2 ORDER BY subcat DESC NULLS LAST $q$),
	(7, 'w2 by subcat; order by subcat nulls first; lag by period nulls first', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period NULLS FIRST) AS prev_val FROM grouped),
	w2 AS (SELECT *, count(*) OVER (PARTITION BY subcat) AS n FROM w1)
	SELECT subcat AS k, * FROM w2 ORDER BY subcat NULLS FIRST $q$),
	(8, 'w2 by subcat; order by subcat; lag by period desc nulls last', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC NULLS LAST) AS prev_val FROM grouped),
	w2 AS (SELECT *, count(*) OVER (PARTITION BY subcat) AS n FROM w1)
	SELECT subcat AS k, * FROM w2 ORDER BY subcat $q$),
	(9, 'triple: w3 by subcat over w2 by subcat; order by subcat desc', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val FROM grouped),
	w2 AS (SELECT *, count(*) OVER (PARTITION BY subcat) AS n FROM w1),
	w3 AS (SELECT *, sum(prev_val) OVER (PARTITION BY subcat) AS s FROM w2)
	SELECT subcat AS k, * FROM w3 ORDER BY subcat DESC $q$),
	(10, 'triple: w3 by cat; order by cat', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val FROM grouped),
	w2 AS (SELECT *, count(*) OVER (PARTITION BY cat) AS n FROM w1),
	w3 AS (SELECT *, sum(prev_val) OVER (PARTITION BY cat) AS s FROM w2)
	SELECT cat AS k, * FROM w3 ORDER BY cat $q$),
	(11, 'triple: w3 by cat; order by period', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val FROM grouped),
	w2 AS (SELECT *, lead(prev_val) OVER (PARTITION BY cat, period ORDER BY subcat) AS next_prev FROM w1),
	w3 AS (SELECT *, sum(next_prev) OVER (PARTITION BY cat) AS s FROM w2)
	SELECT period::text AS k, * FROM w3 ORDER BY period $q$),
	(12, 'one block: lag by cat, subcat, period desc and sum by cat, period; order by cat', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val,
		sum(avg_val) OVER (PARTITION BY cat ORDER BY period) AS run FROM grouped)
	SELECT cat AS k, * FROM w ORDER BY cat $q$),
	(13, 'one block: lag by subcat, cat, period and count by subcat; order by subcat desc', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w AS (SELECT *, lag(avg_val) OVER (PARTITION BY subcat, cat ORDER BY period) AS prev_val,
		count(*) OVER (PARTITION BY subcat) AS n FROM grouped)
	SELECT subcat AS k, * FROM w ORDER BY subcat DESC $q$),
	(14, 'one block: lag by period desc and lead by period (a Sort between); w2 by subcat; order by subcat desc', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val,
		lead(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period) AS next_val FROM grouped),
	w2 AS (SELECT *, count(*) OVER (PARTITION BY subcat) AS n FROM w1)
	SELECT subcat AS k, * FROM w2 ORDER BY subcat DESC $q$),
	(15, 'one block: lag by cat, subcat, period desc and count by subcat; w2 by subcat; order by subcat desc', $q$
	WITH grouped AS (SELECT cat, subcat, period, round(avg(val)::numeric, 6) AS avg_val FROM events GROUP BY cat, subcat, period),
	w1 AS (SELECT *, lag(avg_val) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val,
		count(*) OVER (PARTITION BY subcat) AS n FROM grouped),
	w2 AS (SELECT *, sum(prev_val) OVER (PARTITION BY subcat) AS s FROM w1)
	SELECT subcat AS k, * FROM w2 ORDER BY subcat DESC $q$),
	(16, 'top level: lag by cat, subcat, period desc; order by cat', $q$
	SELECT cat AS k, cat, subcat, period, lag(round(avg(val)::numeric, 6)) OVER (PARTITION BY cat, subcat ORDER BY period DESC) AS prev_val
	FROM events GROUP BY cat, subcat, period ORDER BY cat $q$);

SELECT id, label, agg_pushed(q) AS pushed, (stacked_parity(q)).* FROM stacked_cases ORDER BY id;

-- the case that dropped the order of the lag: the groups leave sorted for both windows, with no Sort between them (without the lines that name the windows,
-- which PostgreSQL 18 prints and 17 does not)
CREATE FUNCTION stacked_plan(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l NOT LIKE '%Window: %' THEN RETURN NEXT l; END IF;
	END LOOP;
END $$;
SELECT stacked_plan(q) FROM stacked_cases WHERE id = 5;

DROP TABLE events, stacked_cases;
DROP FUNCTION stacked_plan, stacked_parity, stacked_run, agg_rows, agg_pushed;
