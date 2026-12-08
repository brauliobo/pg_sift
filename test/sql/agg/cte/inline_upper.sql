-- Two aggregates read a shared CTE below a FULL JOIN and a window. Their input order can change when the CTE is inlined.
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
CREATE TABLE events (id int PRIMARY KEY, parent_id int NOT NULL, ts date NOT NULL, metrics jsonb NOT NULL, payload jsonb);
INSERT INTO events
SELECT g, 1 + g % 50, date '2025-01-01' + (g * 7919 % 360),
       ('{"m_total": ' || ((g % 9) + 1)::text || ', "catg_a": ' || ((g % 10) + 1)::text || ', "catg_b_x": ' || ((g * 3 % 10) + 1)::text || '}')::jsonb,
       CASE WHEN g % 13 = 0 THEN NULL
            ELSE ('{"parts": [' || (SELECT string_agg('{"cat": "cat_' || chr(97 + (g + j) % 4) || '", "score": ' || ((g * j) % 10)::text || '}', ', ') FROM generate_series(1, 1 + g % 3) j) || ']}')::jsonb END
FROM generate_series(1, 4000) g;
CREATE INDEX events_col ON events USING sift_col (id, parent_id, ts, metrics, payload) WITH (paths = 'metrics.* float8, payload.parts[]{cat text, score float8}');
CREATE TABLE dims (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO dims SELECT g, 'cat_' || chr(97 + g % 4) FROM generate_series(1, 50) g;
VACUUM (FREEZE, ANALYZE) events;
ANALYZE dims;

CREATE FUNCTION series_query(cte text, bucket text DEFAULT '(date_trunc(''week'', e.ts)::date + periods.shift)::date') RETURNS text LANGUAGE sql AS $$
	SELECT format($q$WITH periods AS (SELECT * FROM (VALUES ('cur', daterange(DATE '2025-06-01', DATE '2025-12-31', '[]'), interval '0 day'),
	                                                        ('prev', daterange(DATE '2024-06-01', DATE '2024-12-31', '[]'), interval '1 year')) p(period, range, shift)),
	  all_dates AS (SELECT period, generate_series(date_trunc('week', lower(range)::date)::date + shift, date_trunc('week', (upper(range) - 1)::date)::date + shift, interval '1 week')::date AS day FROM periods),
	  base AS %s (SELECT e.*, periods.period AS bucket_period, %s AS bucket_date
	              FROM events e JOIN periods ON e.ts <@ periods.range JOIN dims ON dims.id = e.parent_id AND dims.kind <> 'cat_d'),
	  parts AS (SELECT b.id, b.parent_id, b.bucket_period, b.bucket_date, o.cat, avg(o.score) AS score
	            FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.payload['parts']) o(cat text, score float8) WHERE o.score IS NOT NULL
	            GROUP BY b.id, b.parent_id, b.bucket_period, b.bucket_date, o.cat),
	  metrics AS (SELECT b.id, b.parent_id, b.bucket_period, b.bucket_date, split_part(r.key, '_', 1) AS cat, r.value::float8 AS score
	              FROM base b CROSS JOIN LATERAL jsonb_each(b.metrics) r),
	  a AS (SELECT coalesce(cat, 'm_total') AS cat, day, period, avg(score) AS value, count(DISTINCT id) AS n
	        FROM (SELECT x.*, d.day, d.period AS period FROM all_dates d LEFT JOIN parts x ON jsonb_build_array(x.bucket_period, x.bucket_date) = jsonb_build_array(d.period, d.day)) t
	        GROUP BY GROUPING SETS ((cat, day, period))),
	  b AS (SELECT coalesce(cat, 'm_total') AS cat, day, period, avg(score) AS value, count(DISTINCT id) AS n
	        FROM (SELECT x.*, d.day, d.period AS period FROM all_dates d LEFT JOIN metrics x ON jsonb_build_array(x.bucket_period, x.bucket_date) = jsonb_build_array(d.period, d.day)) t
	        GROUP BY GROUPING SETS ((cat, day, period))),
	  g AS (SELECT coalesce(a.cat, b.cat) AS cat, coalesce(a.day, b.day) AS day, coalesce(a.period, b.period) AS period, coalesce(a.value, b.value) AS value,
	               coalesce(b.n, a.n) AS n, a.value AS a_value, b.value AS b_value
	        FROM a FULL JOIN b ON jsonb_build_array(a.cat, a.day, a.period) = jsonb_build_array(b.cat, b.day, b.period)),
	  t AS (SELECT g.*, lag(g.value) OVER w AS prev, lag(g.n) OVER w AS prev_n FROM g WINDOW w AS (PARTITION BY day, cat ORDER BY period DESC))
	SELECT cat, day, period, round(value::numeric, 6) AS value, n, round(a_value::numeric, 6) AS a_value, round(b_value::numeric, 6) AS b_value, round(prev::numeric, 6) AS prev, prev_n
	FROM t WHERE period = 'cur'$q$, cte, bucket)
$$;

-- the nodes of the scan in the plan, and the rows against the normal plan
CREATE FUNCTION scan_nodes(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text; n int := 0;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN n := n + 1; END IF; END LOOP;
	RETURN n;
END $$;
CREATE FUNCTION differences(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
	SET sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE r_off AS %s', q);
	RESET sift.enable_agg;
	EXECUTE format('CREATE TEMP TABLE r_on AS %s', q);
	IF (SELECT count(*) FROM r_off) < 100 THEN RAISE EXCEPTION 'the series has few rows'; END IF;
	SELECT count(*) INTO d FROM ((TABLE r_on EXCEPT TABLE r_off) UNION ALL (TABLE r_off EXCEPT TABLE r_on)) x;
	DROP TABLE r_on, r_off;
	RETURN d;
END $$;

-- Both automatic plans retain the shared CTE. Explicit inlining still uses a Sift scan.
SELECT scan_nodes(series_query('')) AS shared_cte_nodes, scan_nodes(series_query('NOT MATERIALIZED')) AS inline_nodes,
       scan_nodes(series_query('', 'e.ts')) AS plain_date_nodes;
SELECT differences(series_query('')) AS shared_cte_differences, differences(series_query('NOT MATERIALIZED')) AS inline_differences;
CREATE FUNCTION pg_temp.series_state(q text, enabled boolean) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE q;
  RETURN '00000';
EXCEPTION WHEN invalid_parameter_value OR invalid_text_representation THEN
  RETURN SQLSTATE;
END $$;
UPDATE events SET payload = '{"parts":[{"cat":"metric_a","score":"invalid"}]}', metrics = '[]' WHERE id = 1;
\pset format unaligned
SELECT pg_temp.series_state(series_query('', 'e.ts'), false) AS postgres,
       pg_temp.series_state(series_query('', 'e.ts'), true) AS sift,
       pg_temp.series_state(series_query('NOT MATERIALIZED', 'e.ts'), true) AS inlined;

DROP FUNCTION differences, scan_nodes, series_query;
DROP TABLE events, dims;
