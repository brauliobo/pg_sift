-- count(DISTINCT id) of a unique id over the elements of an array of the row counts each row once in every group, so the group of a coarser grouping set (a ROLLUP's
-- total) is not the sum of the finer groups: a row with two elements of different kinds is in two of them and in the total once.
-- Verified across all 4 format/AM flavors (F2/F1 x sift_col/sift_table).
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE su_src (id int PRIMARY KEY, tenant_id int NOT NULL, items jsonb NOT NULL);
INSERT INTO su_src SELECT g, 1 + g % 7,
	jsonb_build_array(jsonb_build_object('kind', 'k' || g % 4, 'qty', 1 + g % 5), jsonb_build_object('kind', 'k' || (g + 1) % 4, 'qty', 2))
FROM generate_series(1, 20000) g;

SELECT flavor, rel FROM sift_helpers.make_twins(
	'su_src', 'id, tenant_id, items', '{"paths": "items[]{kind text, qty int}"}', prefix => 'su_orders'
) ORDER BY flavor;

SET sift.agg_force = on;
SELECT sift_helpers.assert_parity(
	'rollup distinct',
	$q$SELECT i.kind, grouping(i.kind) AS g_kind, count(*) AS n, count(DISTINCT o.id) AS orders
	   FROM @T o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(kind text, qty int)
	   WHERE o.tenant_id < 6 GROUP BY ROLLUP (i.kind)$q$,
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl'],
	'pushed'
);
SELECT sift_helpers.assert_eq(
	'total orders',
	(SELECT count(DISTINCT o.id) FROM su_orders_f2_col o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(kind text, qty int) WHERE o.tenant_id < 6),
	14286::bigint
);
RESET sift.agg_force;

-- The same per row and per kind as the arms of a UNION ALL, with count(DISTINCT id) and two outputs of the arms above them: the plan sorts the groups of the arms by id, at the
-- rows the arrays of the index hold (two elements a row), not at PostgreSQL's 100 a call to the function, so the arms are scans under page costs that make a sort that spills dear
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SELECT sift_helpers.assert_parity(
	'union all arms',
	$q$SELECT count(DISTINCT id) AS orders, sum(n) AS n, max(q) AS q
	   FROM (SELECT o.id, i.kind, count(*) AS n, sum(i.qty) AS q FROM @T o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(kind text, qty int) GROUP BY 1, 2
	         UNION ALL SELECT o.id, NULL, count(*), sum(i.qty) FROM @T o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(kind text, qty int) GROUP BY 1) x$q$,
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl'],
	'pushed'
);
RESET seq_page_cost;
RESET random_page_cost;

DROP TABLE su_orders_f2_col, su_orders_f1_col, su_orders_f2_tbl, su_orders_f1_tbl, su_src;
DROP EXTENSION pg_sift_helpers;
