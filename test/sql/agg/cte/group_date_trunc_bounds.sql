-- Multi-arm UNION ALL reading a CTE with a bounded date column and GROUP BY date_trunc(...)
-- must inline the CTE on both PG17 (no RTE_GROUP) and PG18+ (RTE_GROUP), while keeping an
-- unbounded date_trunc CTE materialized so out-of-range errors match PostgreSQL.
-- requires: build col
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE gdt_orders (id int PRIMARY KEY, placed date, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO gdt_orders
SELECT g, date '2025-01-01' + (g % 90),
       jsonb_build_array(jsonb_build_object('qty', g % 5 + 1))
FROM generate_series(1, 600) g;
CREATE INDEX gdt_orders_col ON gdt_orders USING sift_col (id, placed, items) WITH (paths = 'items[]{qty int4}');
VACUUM (FREEZE, ANALYZE) gdt_orders;

CREATE FUNCTION gdt_check(label text, q text)
RETURNS TABLE (case_label text, inlined bool, same bool) LANGUAGE plpgsql AS $$
DECLARE
	l text;
	has_sift bool := false;
	has_cte bool := false;
	r_on text;
	r_off text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift ' THEN has_sift := true; END IF;
		IF l ~ 'CTE Scan' THEN has_cte := true; END IF;
	END LOOP;
	EXECUTE 'SELECT md5(coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''')) FROM (' || q || ') t' INTO r_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''')) FROM (' || q || ') t' INTO r_off;
	RETURN QUERY SELECT label, has_sift AND NOT has_cte, r_on = r_off;
END $$;

SELECT * FROM gdt_check('bounded date_trunc timestamptz', $q$
WITH b AS (
  SELECT o.id, o.placed, i.qty
  FROM gdt_orders o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(qty int)
  WHERE o.placed BETWEEN date '1900-01-01' AND date '2100-01-01'
)
SELECT 'day' AS g, placed AS d, count(DISTINCT id) AS n, sum(qty) AS q FROM b GROUP BY 2
UNION ALL
SELECT 'month', date_trunc('month', placed)::date, count(DISTINCT id), sum(qty) FROM b GROUP BY 2
$q$);

SELECT * FROM gdt_check('bounded date_trunc timestamp', $q$
WITH b AS (
  SELECT o.id, o.placed, i.qty
  FROM gdt_orders o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(qty int)
  WHERE o.placed BETWEEN date '1900-01-01' AND date '2100-01-01'
)
SELECT 'day' AS g, placed AS d, count(DISTINCT id) AS n, sum(qty) AS q FROM b GROUP BY 2
UNION ALL
SELECT 'week', date_trunc('week', placed::timestamp)::date, count(DISTINCT id), sum(qty) FROM b GROUP BY 2
$q$);

SELECT * FROM gdt_check('unbounded date_trunc stays materialized', $q$
WITH b AS (
  SELECT o.id, o.placed, i.qty
  FROM gdt_orders o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(qty int)
)
SELECT 'day' AS g, placed AS d, count(DISTINCT id) AS n, sum(qty) AS q FROM b GROUP BY 2
UNION ALL
SELECT 'month', date_trunc('month', placed)::date, count(DISTINCT id), sum(qty) FROM b GROUP BY 2
$q$);

DROP TABLE gdt_orders;
DROP FUNCTION gdt_check(text, text);
