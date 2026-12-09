\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE review_orders (id int, vendor int, amount int, active bool, ordered_at timestamp);
INSERT INTO review_orders
SELECT g, g % 5, g % 41, g % 3 = 0,
       CASE WHEN g % 11 <> 0 THEN timestamp '2025-01-01' + g * interval '1 hour' END
FROM generate_series(1, 24000) g;
CREATE INDEX review_base ON review_orders USING sift_col (id, vendor, amount, active, ordered_at)
WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) review_orders;

CREATE FUNCTION pg_temp.review_summary(q text, OUT parity bool, OUT planned text, OUT derived text)
LANGUAGE plpgsql AS $$
DECLARE
	accel jsonb;
	native jsonb;
	plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO plan;
	planned := jsonb_path_query_first(plan, '$.**."Derived Index"') #>> '{}';
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	derived := jsonb_path_query_first(plan, '$.**."Derived Index"') #>> '{}';
	EXECUTE 'SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) FROM (' || q || ') t' INTO accel;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) FROM (' || q || ') t' INTO native;
	RESET sift.enable_agg;
	parity := accel IS NOT DISTINCT FROM native;
END $$;

CREATE INDEX review_day ON review_orders USING sift_preagg (date_trunc('day', ordered_at))
INCLUDE (amount) WITH (granularity = 'granule');
CREATE INDEX review_month ON review_orders USING sift_preagg (date_trunc('month', ordered_at))
INCLUDE (amount) WITH (granularity = 'granule');
SELECT bucket, op, result.*
FROM (VALUES ('day'), ('month')) AS b(bucket)
CROSS JOIN (VALUES ('=', '''2025-01-02 12:00'''), ('<>', '''2025-01-02 12:00'''),
                   ('IN', '(''2025-01-02 12:00'', ''2025-02-02 03:00'')'),
                   ('NOT IN', '(''2025-01-02 12:00'', ''2025-02-02 03:00'')'),
                   ('IS NULL', ''), ('IS NOT NULL', '')) q(op, rhs)
CROSS JOIN LATERAL pg_temp.review_summary(format(
  'SELECT date_trunc(%L, ordered_at), sum(amount) FROM review_orders WHERE ordered_at %s %s GROUP BY 1',
  bucket, op, rhs)) result;
DROP INDEX review_day, review_month;

CREATE INDEX review_filtered ON review_orders USING sift_preagg (vendor) INCLUDE (amount) WHERE active;
SELECT * FROM pg_temp.review_summary('SELECT vendor, sum(amount) FROM review_orders WHERE active AND false GROUP BY vendor');
DROP INDEX review_filtered;
CREATE INDEX review_filtered ON review_orders USING sift_preagg (vendor) INCLUDE (amount)
WHERE amount IS DISTINCT FROM 10;
SELECT * FROM pg_temp.review_summary('SELECT vendor, sum(amount) FROM review_orders WHERE amount IS DISTINCT FROM 10 GROUP BY vendor');
INSERT INTO review_orders VALUES (24001, 3, 1, true, '2025-01-01'), (24002, 3, 99, true, '2025-01-01');
SELECT * FROM pg_temp.review_summary('SELECT vendor, sum(amount) FROM review_orders WHERE amount IS DISTINCT FROM 10 GROUP BY vendor');
DROP INDEX review_filtered;

CREATE INDEX review_granule ON review_orders USING sift_preagg (vendor) INCLUDE (amount) WITH (granularity = 'granule');
CREATE INDEX review_count ON review_orders USING sift_preagg (vendor) WITH (granularity = 'granule', measures = 'count(*)');
SELECT * FROM pg_temp.review_summary('SELECT vendor, count(*) FROM review_orders GROUP BY vendor');
DROP INDEX review_count;
SELECT * FROM pg_temp.review_summary('SELECT vendor, sum(amount) FROM review_orders WHERE vendor = 2 GROUP BY vendor');
SELECT * FROM pg_temp.review_summary('SELECT vendor, sum(amount) FROM review_orders WHERE vendor = 2 OR vendor > 3 GROUP BY vendor');
SELECT * FROM pg_temp.review_summary('SELECT vendor, sum(amount) FROM review_orders WHERE vendor = 2 OR id > 23000 GROUP BY vendor');
SELECT * FROM pg_temp.review_summary('SELECT vendor, sum(amount) FROM review_orders WHERE amount > 2 GROUP BY vendor');
SELECT * FROM pg_temp.review_summary('SELECT vendor, count(*) FROM review_orders WHERE vendor = 2 GROUP BY vendor LIMIT 1');
SET sift.enable_scan = off;
SELECT * FROM pg_temp.review_summary('SELECT vendor, sum(amount) FROM review_orders GROUP BY vendor');
RESET sift.enable_scan;
DROP INDEX review_granule;
\set VERBOSITY sqlstate
CREATE INDEX review_bad_order ON review_orders USING sift_preagg (vendor DESC);
\set VERBOSITY default

SELECT sift.stats_reset();
SELECT vendor FROM review_orders GROUP BY vendor ORDER BY vendor;
SELECT ddl FROM sift.suggest_indexes()
WHERE ddl LIKE '% USING sift_preagg (vendor)%' AND ddl LIKE '%measures = ''count(*)''%' LIMIT 1 \gexec
SELECT count(*) = 1 AS group_index_created
FROM pg_indexes WHERE tablename = 'review_orders' AND indexdef LIKE '%measures=%count(*)%';
SELECT * FROM pg_temp.review_summary('SELECT vendor FROM review_orders GROUP BY vendor');
CREATE INDEX review_proj ON review_orders USING sift_proj (vendor DESC NULLS LAST);

CREATE TABLE review_groups (vendor int, group_id int, PRIMARY KEY (group_id, vendor));
INSERT INTO review_groups SELECT g, g % 2 FROM generate_series(0, 4) g;
ANALYZE review_groups;
SELECT vendor, sum(amount) FROM review_orders JOIN review_groups USING (vendor)
WHERE group_id = 1 GROUP BY vendor ORDER BY vendor;
SELECT ddl FROM sift.suggest_indexes() WHERE ddl LIKE '% USING sift_scope (vendor)%' LIMIT 1 \gexec
SELECT count(*) = 1 AS scope_index_created
FROM pg_indexes WHERE tablename = 'review_orders' AND indexdef LIKE '%USING sift_scope%';
SELECT vendor, sum(amount) FROM review_orders JOIN review_groups USING (vendor)
WHERE group_id = 1 GROUP BY vendor ORDER BY vendor;

CREATE TABLE review_rows (id int PRIMARY KEY, kind int, value int) USING sift_table;
INSERT INTO review_rows SELECT i, i % 5, i FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) review_rows;
CREATE INDEX review_quantiles ON review_rows USING sift_preagg (kind)
	WITH (granularity = 'global', refresh = 'manual', sketches = 'kll(value)');
SELECT sift.approx_percentile('review_quantiles', 'value', 1) AS initial_max;
INSERT INTO review_rows VALUES (32769, 0, 1000000);
SELECT sift.approx_percentile('review_quantiles', 'value', 1) AS approximate_max,
	sift.approx_percentile('review_quantiles', 'value', 1, 'true') AS exact_max;
DROP TABLE review_rows;
DROP TABLE review_groups, review_orders;
DROP EXTENSION pg_sift;
