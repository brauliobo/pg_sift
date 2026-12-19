-- per_fact rollup cubes do not store a cell that has a single child in the full cube; readers take it from the child.
-- One order per store-day with three items: most (store, day, label) cells hold one (label, tier) child.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;

CREATE TABLE orders (id bigint PRIMARY KEY, store int NOT NULL, day date NOT NULL, body jsonb NOT NULL)
  WITH (autovacuum_enabled = false);
INSERT INTO orders
SELECT i, 1 + i % 16, date '2024-01-01' + (i / 16) % 64,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('label', 'l' || abs(hashint4(i)) % 6, 'tier', 't' || (abs(hashint4(i)) % 6),
                            'val', (5 + i % 6)::float8),
         jsonb_build_object('label', 'l' || abs(hashint4(i + 2)) % 6, 'tier', 't' || (abs(hashint4(i + 2)) % 6),
                            'val', (4 + (i + 2) % 7)::float8),
         jsonb_build_object('label', 'l' || abs(hashint4(i + 4)) % 6, 'tier', 't' || (abs(hashint4(i + 4)) % 6 + CASE WHEN i % 11 = 0 THEN 6 ELSE 0 END),
                            'val', CASE WHEN i % 97 = 0 THEN NULL ELSE (6 + (i + 3) % 5)::float8 END)))
FROM generate_series(1, 8192) i;
CREATE INDEX orders_col ON orders USING sift_col (id, store, day, body)
  WITH (key_order = 'store, day', paths = 'body.items[]{label astext, tier astext, val float8}');
CREATE INDEX orders_daily ON orders USING sift_preagg (store, day)
  WITH (base = orders_col, unnest = 'body.items', dims = 'label, tier',
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact', granularity = granule);
VACUUM (FREEZE, ANALYZE) orders;

-- Storing every rollup cell takes 6.2x the bytes of the column index; leaving out the (store, day, label) cells with a
-- single child takes 4.3x (the (store, day) level has several children per cell and stays whole).
SELECT (SELECT sum(bytes) FROM sift.parts('orders_daily')) <=
       4.5 * (SELECT sum(bytes) FROM sift.parts('orders_col')) AS cube_bytes_within_bound;

\i test/common/sql/agg/parity_default.sql

CREATE FUNCTION pg_temp.per_fact(dims text) RETURNS text LANGUAGE sql AS $$
  SELECT format('WITH pf AS (SELECT o.id, o.store, o.day, %1$s avg(it.val) v, count(it.val) n
                 FROM orders o, LATERAL jsonb_to_recordset(o.body->''items'') it(label text, tier text, val float8)
                 WHERE o.day BETWEEN date ''2024-02-01'' AND date ''2025-03-31'' AND it.val IS NOT NULL
                 GROUP BY o.id, o.store, o.day %2$s)
                 SELECT store, day, %1$s round(avg(v)::numeric, 6) av, sum(n) tn, count(*) fc FROM pf GROUP BY store, day %2$s',
                CASE WHEN dims = '' THEN '' ELSE dims || ',' END, CASE WHEN dims = '' THEN '' ELSE ',' || dims END)
$$;

CREATE FUNCTION pg_temp.reads_cubes(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE p text;
BEGIN
  SET LOCAL sift.enable_agg = on;
  FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
    IF p ~ 'Pre-Aggregated Granules: [1-9]' THEN RETURN true; END IF;
  END LOOP;
  RETURN false;
END $$;

SELECT pg_temp.check_parity(pg_temp.per_fact('label')) AS by_label;
SELECT pg_temp.check_parity(pg_temp.per_fact('')) AS by_day;
SELECT pg_temp.check_parity(pg_temp.per_fact('label, tier')) AS by_tier;
SELECT dims, pg_temp.reads_cubes(pg_temp.per_fact(dims)) AS reads_cubes
FROM (VALUES ('label'), (''), ('label, tier')) d(dims);

-- An update of one store leaves a live delta over the cubes that readers merge with the filled rollup cells.
UPDATE orders SET body = jsonb_set(body, '{items,0,label}', '"l9"') WHERE store = 1 AND id % 5 = 0;
SELECT pg_temp.check_parity(pg_temp.per_fact('label')) AS by_label;
SELECT pg_temp.check_parity(pg_temp.per_fact('')) AS by_day;
SELECT pg_temp.check_parity(pg_temp.per_fact('label, tier')) AS by_tier;
VACUUM (FREEZE, ANALYZE) orders;
SELECT pg_temp.check_parity(pg_temp.per_fact('label')) AS by_label;
SELECT pg_temp.check_parity(pg_temp.per_fact('')) AS by_day;
SELECT pg_temp.check_parity(pg_temp.per_fact('label, tier')) AS by_tier;
-- Small granules give the rebuilt index several granules per batch.
SET sift.test_limits = 'f2_granule_rows=128';
REINDEX INDEX orders_col;
REINDEX INDEX orders_daily;
SELECT pg_temp.check_parity(pg_temp.per_fact('label')) AS by_label;
SELECT pg_temp.check_parity(pg_temp.per_fact('')) AS by_day;
SELECT pg_temp.check_parity(pg_temp.per_fact('label, tier')) AS by_tier;

-- Deleting one order makes the refresh rebuild its granule and copy the clean ones from their stored sections.
DELETE FROM orders WHERE id = 4000;
VACUUM orders;
SELECT sift.maintain('orders_col') \g /dev/null
SELECT sift.maintain('orders_daily') \g /dev/null
SELECT pg_temp.check_parity(pg_temp.per_fact('label')) AS by_label;
SELECT pg_temp.check_parity(pg_temp.per_fact('')) AS by_day;
SELECT pg_temp.check_parity(pg_temp.per_fact('label, tier')) AS by_tier;

SELECT resource_id, backend_visits > 0 AS visited
FROM sift._test_phases()
WHERE phase_id = 'col.preagg.rollup_elide' AND unit = 'count' AND resource_id IN (
	'children.visits',
	'elide_granule.visits',
	'group_end.visits',
	'same_refs.visits',
	'elide.visits',
	'fill.visits',
	'read_filled.visits')
ORDER BY resource_id;

DROP TABLE orders;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
