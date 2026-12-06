-- An aggregate over the rows of a UNION ALL is the aggregate of the groups of each arm (src/agg/plan/union_partial.c): each arm is a GROUP BY the aggregate scan answers, the query sums
-- the counts and the exact sums of the arms and takes the min or the max of theirs. Each statement runs with the scan and without it (sift.enable_agg off): pushed says the plan has a
-- SiftAgg node, differences counts the rows that differ. Empty arms, NULL keys, HAVING, FILTER, a WHERE of the query, a key expression, an arm over a plain table and a parallel plan
-- give the rows of the normal plan, and so does an average, the sum of the arms' sums over the sum of their counts, and a single DISTINCT expression; a float sum and multiple DISTINCT expressions keep the normal plan.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE events (id bigint PRIMARY KEY, tenant_id int, status text, counter_a int, value_num numeric(12,2), value_f float8, flag_a bool, created_at timestamptz NOT NULL);
INSERT INTO events SELECT g, 1 + (g * 7) % 40, CASE WHEN g % 31 = 0 THEN NULL ELSE (ARRAY['open', 'paid', 'void', 'late'])[1 + g % 4] END,
       CASE WHEN g % 17 = 0 THEN NULL ELSE (g * 11) % 51 END, CASE WHEN g % 19 = 0 THEN NULL ELSE ((g * 37) % 100000)::numeric / 100 END, ((g * 17) % 1000)::float8 / 100,
       CASE WHEN g % 13 = 0 THEN NULL ELSE g % 3 = 0 END, timestamptz '2024-01-01' + (g % 700) * interval '1 day'
FROM generate_series(1, 3000) g;
CREATE TABLE facts (id bigint PRIMARY KEY, status text, counter_a int);
INSERT INTO facts SELECT g, (ARRAY['open', 'gone'])[1 + g % 2], g % 7 FROM generate_series(1, 50) g;
CREATE INDEX events_col ON events USING sift_col (id, tenant_id, status, counter_a, value_num, value_f, flag_a, created_at);
VACUUM (FREEZE, ANALYZE) events, facts;

CREATE FUNCTION check_rows(q text) RETURNS TABLE (pushed bool, differences bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	SET LOCAL sift.agg_force = on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO differences FROM ((TABLE r_off EXCEPT ALL TABLE r_on) UNION ALL (TABLE r_on EXCEPT ALL TABLE r_off)) d;
	pushed := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP pushed := pushed OR l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)'; END LOOP;
	DROP TABLE r_off, r_on;
	RETURN NEXT;
END $$;

CREATE TABLE cases (n serial, slug text, q text);
INSERT INTO cases (slug, q) VALUES
	('count_by_key', $q$SELECT status, count(*) AS n FROM (SELECT status FROM events WHERE counter_a < 10 UNION ALL SELECT status FROM events WHERE counter_a > 40) u GROUP BY 1$q$),
	('null_keys_aggs', $q$SELECT status, count(counter_a) AS c, sum(counter_a) AS s, sum(value_num) AS v, min(status) AS lo, max(created_at) AS hi
		FROM (SELECT status, counter_a, value_num, created_at FROM events WHERE flag_a UNION ALL SELECT status, counter_a, value_num, created_at FROM events WHERE flag_a IS NULL) u GROUP BY 1$q$),
	('empty_arm_grouped', $q$SELECT status, count(*) AS n, sum(counter_a) AS s FROM (SELECT status, counter_a FROM events WHERE counter_a > 1000 UNION ALL SELECT status, counter_a FROM events WHERE id < 100) u GROUP BY 1$q$),
	('empty_arms_grouped', $q$SELECT status, count(*) AS n FROM (SELECT status FROM events WHERE counter_a > 1000 UNION ALL SELECT status FROM events WHERE id < 0) u GROUP BY 1$q$),
	('empty_arms_scalar', $q$SELECT count(*) AS n, sum(counter_a) AS s, min(value_num) AS lo FROM (SELECT counter_a, value_num FROM events WHERE counter_a > 1000 UNION ALL SELECT counter_a, value_num FROM events WHERE id < 0) u$q$),
	('scalar', $q$SELECT count(*) AS n, sum(value_num) AS v, max(status) AS hi FROM (SELECT status, value_num FROM events WHERE tenant_id < 5 UNION ALL SELECT status, value_num FROM events WHERE tenant_id > 30) u$q$),
	('having', $q$SELECT status, count(*) AS n FROM (SELECT status FROM events WHERE counter_a < 25 UNION ALL SELECT status FROM events WHERE counter_a >= 20) u GROUP BY 1 HAVING count(*) > 300$q$),
	('filter', $q$SELECT tenant_id, count(*) FILTER (WHERE flag_a) AS f, sum(counter_a) FILTER (WHERE status = 'paid') AS p
		FROM (SELECT tenant_id, flag_a, counter_a, status FROM events WHERE id % 2 = 0 UNION ALL SELECT tenant_id, flag_a, counter_a, status FROM events WHERE id % 3 = 0) u GROUP BY 1$q$),
	('outer_where', $q$SELECT status, count(*) AS n FROM (SELECT status, tenant_id FROM events WHERE counter_a < 10 UNION ALL SELECT status, tenant_id FROM events WHERE counter_a > 40) u WHERE tenant_id <> 7 GROUP BY 1$q$),
	('key_expression', $q$SELECT upper(status) AS k, counter_a % 5 AS b, count(*) AS n FROM (SELECT status, counter_a FROM events WHERE counter_a < 10 UNION ALL SELECT status, counter_a FROM events WHERE counter_a > 40) u GROUP BY 1, 2$q$),
	('three_arms_plain_table', $q$SELECT status, count(*) AS n, sum(counter_a) AS s FROM (SELECT status, counter_a FROM events WHERE counter_a < 5 UNION ALL SELECT status, counter_a FROM facts UNION ALL SELECT status, counter_a FROM events WHERE counter_a > 45) u GROUP BY 1$q$),
	('order_limit', $q$SELECT tenant_id, count(*) AS n FROM (SELECT tenant_id FROM events WHERE counter_a < 10 UNION ALL SELECT tenant_id FROM events WHERE counter_a > 40) u GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 5$q$),
	('float_sum_stays', $q$SELECT status, sum(value_f) AS f FROM (SELECT status, value_f FROM events WHERE counter_a < 10 UNION ALL SELECT status, value_f FROM events WHERE counter_a > 40) u GROUP BY 1$q$),
	('distinct_pushed', $q$SELECT status, count(DISTINCT tenant_id) AS d FROM (SELECT status, tenant_id FROM events WHERE counter_a < 10 UNION ALL SELECT status, tenant_id FROM events WHERE counter_a > 40) u GROUP BY 1$q$),
	('two_distinct_stays', $q$SELECT status, count(DISTINCT tenant_id) AS d, sum(DISTINCT counter_a) AS s FROM (SELECT status, tenant_id, counter_a FROM events WHERE counter_a < 10 UNION ALL SELECT status, tenant_id, counter_a FROM events WHERE counter_a > 40) u GROUP BY 1$q$),
	('avg', $q$SELECT status, avg(counter_a) AS a FROM (SELECT status, counter_a FROM events WHERE counter_a < 10 UNION ALL SELECT status, counter_a FROM events WHERE counter_a > 40) u GROUP BY 1$q$);
SELECT slug, (check_rows(q)).* FROM cases ORDER BY n;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT slug, (check_rows(q)).* FROM cases WHERE slug IN ('count_by_key', 'null_keys_aggs', 'filter', 'scalar') ORDER BY n;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SET max_parallel_workers_per_gather = 0;
-- the plan: each arm a SiftAgg, the query the sum of their counts
SET sift.agg_force = on;
EXPLAIN (COSTS OFF) SELECT status, count(*) AS n FROM (SELECT status FROM events WHERE counter_a < 10 UNION ALL SELECT status FROM events WHERE counter_a > 40) u GROUP BY 1;
RESET sift.agg_force;
DROP FUNCTION check_rows(text);
DROP TABLE cases, events, facts;
