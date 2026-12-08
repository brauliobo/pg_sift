-- A CTE that several aggregates read, at several granularities of one series, is planned inline when the scans cost less than the work they replace
-- (agg/cte/hook.c), the arms read the index in one pass, and the rows are the normal plan's. The per-item form with two distinct counts (the rows, and another
-- column of them that the arms group by) is one scan too.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE orders (id int PRIMARY KEY, tenant_id int, placed_at date, deleted_at timestamptz, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO orders
SELECT i, 1 + i % 30, date '2025-01-01' + (i * 7919) % 400, CASE WHEN i % 31 = 0 THEN now() END,
       (SELECT jsonb_agg(jsonb_build_object('category', 'cat' || (i + j) % 4, 'qty', (i + j) % 7)) FROM generate_series(1, 1 + i % 4) j)
FROM generate_series(1, 4000) i;
CREATE INDEX orders_col ON orders USING sift_col (id, tenant_id, placed_at, deleted_at, items) WITH (paths = 'items[]{category text, qty int4}');
VACUUM (FREEZE, ANALYZE) orders;

-- the rows of the query with the extension on and off, how many differ, the scans of the index in the plan, whether a CTE is still read as a table, and the arms of one pass
CREATE FUNCTION check_query(q text) RETURNS TABLE (n bigint, diff bigint, scans int, cte_scan bool, one_pass int) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
	SELECT count(*) INTO n FROM r_off;
	SET LOCAL sift.enable_agg = on;
	scans := 0;
	cte_scan := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN scans := scans + 1; END IF;
		IF l ~ 'CTE Scan' THEN cte_scan := true; END IF;
	END LOOP;
	one_pass := sift_helpers.agg_arms_in_one_pass(q);
	DROP TABLE r_on, r_off;
	RETURN NEXT;
END $$;

-- a calendar series at four granularities: every arm groups the same CTE independently of TimeZone
SELECT * FROM check_query($q$WITH base AS (
  SELECT o.id AS order_id, o.placed_at, i.qty FROM orders o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(category text, qty int)
  WHERE o.tenant_id IN (1, 2, 3, 4, 5, 6, 7, 8) AND o.deleted_at IS NULL
    AND o.placed_at BETWEEN date '1900-01-01' AND date '2100-01-01')
SELECT 'day' AS grain, placed_at AS bucket, count(DISTINCT order_id) AS orders, sum(qty) AS units FROM base GROUP BY 2
UNION ALL SELECT 'week', date_trunc('week', placed_at::timestamp)::date, count(DISTINCT order_id), sum(qty) FROM base GROUP BY 2
UNION ALL SELECT 'month', date_trunc('month', placed_at::timestamp)::date, count(DISTINCT order_id), sum(qty) FROM base GROUP BY 2
UNION ALL SELECT 'quarter', date_trunc('quarter', placed_at::timestamp)::date, count(DISTINCT order_id), sum(qty) FROM base GROUP BY 2$q$);
-- two granularities with another measure in each arm (F2 proves paths_exact so arm 2 has raise_mask=0; F1 has no paths_exact so arm 2 carries FUSE_RAISE_UNNEST and refuses to fuse behind arm 1's FUSE_RAISE_DATE)
SELECT n, diff, scans, cte_scan,
       one_pass = CASE WHEN coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on' THEN 0 ELSE 2 END AS one_pass_ok
FROM check_query($q$WITH base AS (
  SELECT o.id AS order_id, o.placed_at, i.category, i.qty FROM orders o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(category text, qty int)
  WHERE o.deleted_at IS NULL AND o.placed_at BETWEEN date '1900-01-01' AND date '2100-01-01')
SELECT 'month' AS grain, date_trunc('month', placed_at)::date AS bucket, count(*) AS n, max(qty) AS m FROM base GROUP BY 2
UNION ALL SELECT 'category', NULL, count(*), max(qty) FROM base GROUP BY category$q$);

-- per-item arms with a second count(DISTINCT) over another column of the row: the rows and the tenant, in one scan
SELECT * FROM check_query($q$WITH b AS (
  SELECT o.id AS rid, o.tenant_id AS pid, i.category AS k, i.qty AS n FROM orders o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(category text, qty int)
  WHERE o.deleted_at IS NULL)
SELECT k, sum(a) AS s, count(DISTINCT rid) AS rows, count(DISTINCT pid) AS tenants
FROM (SELECT rid, pid, k, sum(n) AS a FROM b GROUP BY rid, pid, k UNION ALL SELECT rid, pid, NULL::text, sum(n) FROM b GROUP BY rid, pid) x GROUP BY k$q$);
SELECT * FROM check_query($q$WITH b AS (
  SELECT o.id AS rid, o.tenant_id AS pid, i.category AS k, i.qty AS n FROM orders o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(category text, qty int)
  WHERE o.deleted_at IS NULL)
SELECT count(DISTINCT rid) AS rows, count(DISTINCT pid) AS tenants, sum(a) AS s
FROM (SELECT rid, pid, k, sum(n) AS a FROM b GROUP BY rid, pid, k UNION ALL SELECT rid, pid, NULL::text, sum(n) FROM b GROUP BY rid, pid) x$q$);

\pset format unaligned
DROP INDEX orders_col;
CREATE INDEX orders_col ON orders USING sift_col (id, tenant_id, placed_at, deleted_at, items)
WITH (key_order = 'tenant_id, id', paths = 'items[]{category astext, qty float8}', buckets = 'items[].qty: [2, 4]');
SELECT $q$
SELECT k, count(DISTINCT id), min(units) AS units
FROM (
  SELECT o.id, i.category AS k, min(i.qty) AS units
  FROM orders o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(category text, qty float8)
  GROUP BY o.id, i.category
) a GROUP BY k
$q$ AS rollup \gset
SELECT $q$
SELECT i.category AS k, count(DISTINCT o.id), min(i.qty) AS units
FROM orders o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(category text, qty float8)
GROUP BY i.category
$q$ || ' UNION ALL ' || :'rollup' AS sibling \gset
SELECT n, diff FROM check_query(:'sibling');
SELECT current_setting('sift.test_create_format1', true) = 'on' OR
       sift_helpers.plan_text(:'rollup', true) ~ 'Pre-Aggregated Granules: [1-9]' AS preagg_eligible;
WITH plan AS MATERIALIZED (SELECT sift_helpers.plan_text(:'sibling', true) AS body)
SELECT body ~ 'Custom Scan \(Sift Aggregate\)' AND body ~ 'Custom Scan \(Sift Two-Level Aggregate\)' AS sibling_plans,
       body !~ 'Aggregates Sharing Scan: 1\M' AND
       (current_setting('sift.test_create_format1', true) = 'on' OR body ~ 'Aggregates Sharing Scan: 2\M') AS sharing_ok
FROM plan;

-- TimeZone-dependent startup pruning keeps the sibling scans separate.
CREATE TABLE prune_fact (id int PRIMARY KEY, k int);
INSERT INTO prune_fact VALUES (1, 1), (2, 1), (3, 2);
CREATE INDEX prune_fact_col ON prune_fact USING sift_col (id, k);
CREATE TABLE prune_dim (day date, k int, payload int) PARTITION BY LIST (day);
CREATE TABLE prune_dim_2 PARTITION OF prune_dim FOR VALUES IN ('2025-01-02');
CREATE TABLE prune_dim_3 PARTITION OF prune_dim FOR VALUES IN ('2025-01-03');
INSERT INTO prune_dim VALUES ('2025-01-02', 1, 10), ('2025-01-03', 1, 20);
CREATE INDEX prune_dim_k ON prune_dim (k);
VACUUM (FREEZE, ANALYZE) prune_fact, prune_dim;

CREATE FUNCTION pg_temp.prune_check(ordering text, node text, removed int DEFAULT NULL)
RETURNS TABLE (pruned bool, scans int, shared bool, sift_rows text, pg_rows text)
LANGUAGE plpgsql SET sift.enable_agg = on SET sift.agg_force = on
SET seq_page_cost = 100 SET random_page_cost = 4 SET enable_sort = off
SET enable_hashjoin = off SET enable_mergejoin = off SET enable_nestloop = off AS $fn$
DECLARE
  arm text := format($q$
    SELECT count(*) AS n, sum(d.payload) AS total
    FROM prune_fact f JOIN (
      SELECT k, payload FROM prune_dim WHERE day >= %s %s
    ) d ON d.k = f.k
  $q$, CASE WHEN removed IS NULL THEN $$date '2025-01-02'$$
            ELSE $$timestamptz '2025-01-04 02:00+00'::date$$ END, ordering);
  q text := arm || ' UNION ALL ' || arm;
  plan text := sift_helpers.plan_text(q, true);
BEGIN
  pruned := plan ~ ('->  ' || node || '[^\n]*\n( +Sort Key:[^\n]*\n)? +Subplans Removed: ' || removed);
  scans := regexp_count(plan, 'Custom Scan \(Sift Aggregate\)');
  shared := plan ~ 'Aggregates Sharing Scan: 2\M';
  sift_rows := sift_helpers.answer(q, true);
  pg_rows := sift_helpers.answer(q, false);
  RETURN NEXT;
END $fn$;

SELECT a.shared AS append_shares, m.shared AS merge_append_shares
FROM pg_temp.prune_check('', 'Append') a, pg_temp.prune_check('ORDER BY k LIMIT 10', 'Merge Append') m;
SET TimeZone = 'UTC';
SELECT 'Append' AS node, * FROM pg_temp.prune_check('', 'Append', 2);
SELECT 'Merge Append' AS node, * FROM pg_temp.prune_check('ORDER BY k LIMIT 10', 'Merge Append', 2);
SET TimeZone = 'America/Sao_Paulo';
SELECT 'Append' AS node, * FROM pg_temp.prune_check('', 'Append', 1);
SELECT 'Merge Append' AS node, * FROM pg_temp.prune_check('ORDER BY k LIMIT 10', 'Merge Append', 1);
RESET TimeZone;
DROP TABLE prune_fact, prune_dim;

DROP FUNCTION check_query(text);
DROP TABLE orders;
DROP EXTENSION pg_sift_helpers;
