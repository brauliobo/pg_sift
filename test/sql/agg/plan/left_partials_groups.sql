-- A grouped LEFT JOIN to a quiet subquery can aggregate its rows by join key before joining the spine.
-- Subqueries with raising JSON expansion keep PostgreSQL's evaluation order, including errors in matched buckets.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;

CREATE TABLE members (entity_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (entity_id, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO members SELECT e, 1 + e % 3 FROM generate_series(1, 30) e;
CREATE TABLE periods (bucket text PRIMARY KEY, rng daterange NOT NULL);
INSERT INTO periods VALUES ('p1', daterange('2025-01-01', '2025-03-01')), ('p2', daterange('2025-03-01', '2025-06-01')), ('p3', daterange('2030-01-01', '2030-02-01')),
                           ('p4', daterange('2026-01-01', '2026-02-01')), ('p5', daterange('2026-02-01', '2026-03-01')), ('p6', daterange('2026-03-01', '2026-04-01'));
CREATE TABLE spine (bucket text UNIQUE);
INSERT INTO spine VALUES ('p1'), ('p2'), ('p3'), ('p9'), (NULL);
CREATE TABLE map_rules (raw_key text PRIMARY KEY, mapped_cat text);
INSERT INTO map_rules VALUES ('a', 'alpha'), ('b', NULL), ('overall', 'x');
CREATE TABLE item_rules (entity_id int, raw_key text, mapped_cat text);
INSERT INTO item_rules SELECT e, k, k || '_m' || e FROM generate_series(1, 30, 2) e, unnest(ARRAY['a', 'c0']) k;
CREATE TABLE facts (id bigint PRIMARY KEY, entity_id int NOT NULL, dt date NOT NULL, deleted_at timestamptz, kind text, metrics jsonb, notes jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, 1 + i % 30, DATE '2025-01-01' + (i / 30) % 200, CASE WHEN i % 31 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00+00' END, 'k' || (i % 3),
       CASE WHEN i % 17 = 0 THEN NULL WHEN i % 19 = 0 THEN '{}'::jsonb WHEN i % 23 = 0 THEN jsonb_build_object('a', NULL)
            ELSE jsonb_build_object('a', i % 7, 'b', (i % 5) * 0.5, 'c' || (i % 3), 1.5) END,
       CASE WHEN i % 17 = 0 THEN NULL WHEN i % 19 = 0 THEN '[]'::jsonb WHEN i % 23 = 0 THEN '{}'::jsonb
            WHEN i % 5 = 0 THEN jsonb_build_array(jsonb_build_object('kind', 'reply'))
            WHEN i % 7 = 0 THEN jsonb_build_array(jsonb_build_object('kind', 'reply'), jsonb_build_object('kind', 'note', 'n', i % 4))
            ELSE jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 3), 'n', i % 4)) END
FROM generate_series(1, 20000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dt, deleted_at, kind, metrics, notes)
WITH (key_order = 'entity_id, dt', paths = 'metrics.* float8, notes[]{kind text, n int}', scope = 'grp_id: entity_id -> members(entity_id, grp_id)', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) facts, members, periods, spine, map_rules, item_rules;

-- the rows of the statement run as it is (the rewrites take the statement, not a sub-select of it), or its error
CREATE FUNCTION rows_of(q text, agg bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r record; rows text[] := '{}';
BEGIN
	PERFORM set_config('sift.enable_agg', agg::text, true);
	FOR r IN EXECUTE q LOOP
		rows := rows || r::text;
	END LOOP;
	RETURN (SELECT string_agg(t, ' | ' ORDER BY t) FROM unnest(rows) t);
EXCEPTION WHEN others THEN
	RETURN SQLSTATE || ': ' || SQLERRM;
END $$;
-- scan: the plan runs the aggregate scan; route: it prunes by a scope route; expanded: it unnests the document in the scan; rereads: the rows it reads again from the heap
CREATE FUNCTION check_plan(q text) RETURNS TABLE (scan bool, route bool, expanded bool, rereads bigint, same bool) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	scan := false; route := false; expanded := false;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		scan := scan OR l ~ 'Custom Scan \(Sift Aggregate\)';
		route := route OR l ~ 'Scope Route:';
		expanded := expanded OR l ~ 'Expansion: Lateral jsonb_each';
		rereads := coalesce(rereads, substring(l FROM 'Rows Reread From Heap: (\d+)')::bigint);
	END LOOP;
	same := rows_of(q, false) = rows_of(q, true);
	RETURN NEXT;
END $$;

-- the expansion of the facts of a group of members in the periods, mapped by a LEFT JOIN
CREATE FUNCTION spine_sql(grp int, tail text DEFAULT '', spine text DEFAULT 'spine s') RETURNS text LANGUAGE sql AS $$
SELECT format($q$WITH expanded AS (
  SELECT f.id, p.bucket, coalesce(m.mapped_cat, kv.key) AS cat, (kv.value #>> '{}')::float8 AS val
  FROM facts f
  JOIN periods p ON f.dt <@ p.rng
  JOIN members g ON g.entity_id = f.entity_id AND g.grp_id = %s
  CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
  LEFT JOIN map_rules m ON m.raw_key = kv.key
  WHERE f.deleted_at IS NULL%s
)
SELECT coalesce(e.cat, 'overall') AS cat, s.bucket, avg(e.val) AS mean, count(DISTINCT e.id) AS ids
FROM %s LEFT JOIN expanded e ON s.bucket = e.bucket
GROUP BY 1, 2$q$, grp, tail, spine) $$;
SELECT 'spine' AS case_name, * FROM check_plan(spine_sql(1));
SELECT 'empty right side' AS case_name, * FROM check_plan(spine_sql(99));
SELECT 'list of values' AS case_name, * FROM check_plan(spine_sql(1, '', '(VALUES (''p2''), (''p9''), (NULL)) AS s(bucket)'));

-- a mapping that reads the fact beside a lateral unnest, under an outer statement with a sub-select, grouping sets and a CTE
SELECT 'mapping under sub-select and grouping sets' AS case_name, * FROM check_plan($q$
WITH g AS (SELECT entity_id FROM members WHERE grp_id = 1)
SELECT x.cat, date_trunc('month', f.dt) AS month, count(*) AS n, sum((x.v #>> '{}')::float8) AS total
FROM facts f
INNER JOIN LATERAL (SELECT coalesce(m.mapped_cat, kv.key) AS cat, kv.value AS v
                    FROM jsonb_each(f.metrics) AS kv(key, value) LEFT JOIN item_rules m ON m.entity_id = f.entity_id AND m.raw_key = kv.key) x ON true
WHERE f.entity_id IN (SELECT entity_id FROM g)
GROUP BY GROUPING SETS ((1), (1, 2), ())
$q$);

-- jsonb_path_exists filters beside a range join of a list of overlapping periods under grouping sets
SELECT 'path filters beside periods' AS case_name, * FROM check_plan($q$
SELECT p.period, f.kind,
       count(f.id) FILTER (WHERE jsonb_path_exists(f.notes, '$[*] ? (@.kind != "reply")')) AS other,
       count(f.id) FILTER (WHERE jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')) AS replies
FROM facts f
JOIN members g ON g.entity_id = f.entity_id AND g.grp_id = 1
JOIN (VALUES (1, DATE '2025-01-01', DATE '2025-04-01'), (2, DATE '2025-03-01', DATE '2025-06-01')) AS p(period, s, e) ON f.dt >= p.s AND f.dt < p.e
GROUP BY GROUPING SETS ((1), (1, 2), ())
$q$);

-- buckets the spine lacks: of p4 a member no float cast reads, of p5 two floats whose sum overflows
INSERT INTO facts VALUES (20001, 3, '2026-01-05', NULL, 'k0', '{"a": "bad"}', NULL), (20002, 3, '2026-02-06', NULL, 'k0', '{"a": 1e308}', NULL),
                         (20003, 3, '2026-02-07', NULL, 'k0', '{"a": 1e308}', NULL);
VACUUM (FREEZE, ANALYZE) facts;
SELECT 'rows of buckets the spine lacks' AS case_name, * FROM check_plan(spine_sql(1, ' OR f.id > 20000'));
SELECT rows_of(spine_sql(1), true) = rows_of(spine_sql(1, ' OR f.id > 20000'), true) AS unread;
-- a bucket of the spine whose rows raise: both plans raise the error
INSERT INTO spine VALUES ('p4');
SELECT rows_of(spine_sql(1, ' OR f.id > 20000'), false) = rows_of(spine_sql(1, ' OR f.id > 20000'), true) AS same, rows_of(spine_sql(1, ' OR f.id > 20000'), true) AS outcome;
DELETE FROM spine WHERE bucket = 'p4';
INSERT INTO spine VALUES ('p5');
SELECT rows_of(spine_sql(1, ' OR f.id > 20000'), false) = rows_of(spine_sql(1, ' OR f.id > 20000'), true) AS same, rows_of(spine_sql(1, ' OR f.id > 20000'), true) AS outcome;
DELETE FROM spine WHERE bucket = 'p5';

-- Finding #1: outer WHERE on the spine relation (table and VALUES) filters out p4 ('bad'), and raising ON guarded by outer WHERE keeps PG parity
INSERT INTO facts VALUES (20004, 3, '2026-03-05', NULL, 'k0', '{"a": 1e308}', NULL);
VACUUM (FREEZE, ANALYZE) facts;
CREATE TABLE spine_act (bucket text PRIMARY KEY, active bool NOT NULL, note text);
INSERT INTO spine_act VALUES ('p1', true, '1'), ('p2', true, '2'), ('p4', false, 'bad');
CREATE TABLE spine_dup (bucket text);
INSERT INTO spine_dup VALUES ('p6'), ('p6');
CREATE TABLE spine_clean (bucket text PRIMARY KEY);
INSERT INTO spine_clean VALUES ('p1'), ('p2'), ('p3'), ('p9');
ANALYZE spine_act, spine_dup, spine_clean;

CREATE FUNCTION flavor_sql(tbl text, agg_expr text, spine text, tail text DEFAULT '') RETURNS text LANGUAGE sql AS $$
SELECT format($q$WITH expanded AS (
  SELECT f.id, p.bucket, coalesce(m.mapped_cat, kv.key) AS cat, (kv.value #>> '{}')::float8 AS val
  FROM %I f
  JOIN periods p ON f.dt <@ p.rng
  JOIN members g ON g.entity_id = f.entity_id AND g.grp_id = 1
  CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
  LEFT JOIN map_rules m ON m.raw_key = kv.key
  WHERE f.deleted_at IS NULL OR f.id > 20000
)
SELECT coalesce(e.cat, 'overall') AS cat, s.bucket, %s AS mean, count(DISTINCT e.id) AS ids
FROM %s LEFT JOIN expanded e ON s.bucket = e.bucket%s
GROUP BY 1, 2$q$, tbl, agg_expr, spine, tail) $$;

SELECT 'where table spine' AS case_name,
       rows_of(flavor_sql('facts', 'avg(e.val)', 'spine_act s'), false) = rows_of(flavor_sql('facts', 'avg(e.val)', 'spine_act s'), true) AS same,
       rows_of(flavor_sql('facts', 'avg(e.val)', 'spine_act s'), true) AS outcome;
SELECT 'where active table spine' AS case_name, * FROM check_plan(replace(flavor_sql('facts', 'avg(e.val)', 'spine_act s'), 'GROUP BY 1, 2', 'WHERE s.active GROUP BY 1, 2'));
SELECT 'where active values spine' AS case_name, * FROM check_plan(replace(flavor_sql('facts', 'avg(e.val)', '(VALUES (''p1'', true), (''p2'', true), (''p4'', false)) AS s(bucket, active)'), 'GROUP BY 1, 2', 'WHERE s.active GROUP BY 1, 2'));
SELECT 'raising ON guarded by outer WHERE' AS case_name,
       rows_of(replace(flavor_sql('facts', 'avg(e.val)', 'spine_act s', ' AND s.note::int > 0'), 'GROUP BY 1, 2', 'WHERE s.active GROUP BY 1, 2'), false) =
       rows_of(replace(flavor_sql('facts', 'avg(e.val)', 'spine_act s', ' AND s.note::int > 0'), 'GROUP BY 1, 2', 'WHERE s.active GROUP BY 1, 2'), true) AS same;

-- Finding #2: duplicate spine keys overflow avg(float8) with 22003 identically to PG, while PK and distinct VALUES spines still push avg(float8)
SELECT 'dup table spine 22003' AS case_name,
       rows_of(flavor_sql('facts', 'avg(e.val)', 'spine_dup s'), false) = rows_of(flavor_sql('facts', 'avg(e.val)', 'spine_dup s'), true) AS same,
       rows_of(flavor_sql('facts', 'avg(e.val)', 'spine_dup s'), true) AS outcome;
SELECT 'dup values spine 22003' AS case_name,
       rows_of(flavor_sql('facts', 'avg(e.val)', '(VALUES (''p6''), (''p6'')) AS s(bucket)'), false) =
       rows_of(flavor_sql('facts', 'avg(e.val)', '(VALUES (''p6''), (''p6'')) AS s(bucket)'), true) AS same,
       rows_of(flavor_sql('facts', 'avg(e.val)', '(VALUES (''p6''), (''p6'')) AS s(bucket)'), true) AS outcome;
SELECT 'pk spine with JSON expansion' AS case_name, * FROM check_plan(flavor_sql('facts', 'avg(e.val)', 'spine_clean s'));

-- Raising derivations keep PostgreSQL parity when p5/p6 contain 1e308 and the spine excludes them.
SELECT 'excluded 1e308 float4 cast' AS case_name, * FROM check_plan(flavor_sql('facts', 'avg(e.val::float4)', 'spine_clean s'));
SELECT 'excluded 1e308 mul 2.0' AS case_name, * FROM check_plan(flavor_sql('facts', 'avg(e.val * 2.0)', 'spine_clean s'));

-- F2 sift_table and (when testing build) F1 sift_col + F1 sift_table parity across all 3 findings
CREATE TABLE facts_f2t (LIKE facts) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('facts_f2t', 'metrics', 'metrics.* float8') IS NOT NULL AS f2t_paths;
INSERT INTO facts_f2t SELECT * FROM facts;
VACUUM (FREEZE, ANALYZE) facts_f2t;

SELECT 'f2_table dup 22003' AS case_name,
       rows_of(flavor_sql('facts_f2t', 'avg(e.val)', 'spine_dup s'), false) = rows_of(flavor_sql('facts_f2t', 'avg(e.val)', 'spine_dup s'), true) AS same,
       rows_of(flavor_sql('facts_f2t', 'avg(e.val)', 'spine_dup s'), true) AS outcome;

CREATE FUNCTION quiet_sql(tbl text, spine text, predicate text) RETURNS text LANGUAGE sql AS $$
SELECT format($q$SELECT s.bucket, e.kind, avg(e.val), count(DISTINCT e.id), count(*)
FROM %s LEFT JOIN (
  SELECT f.id, f.kind, f.entity_id::float8 AS val, p.bucket
  FROM %I f JOIN periods p ON f.dt <@ p.rng WHERE f.deleted_at IS NULL
) e ON s.bucket = e.bucket
WHERE %s
GROUP BY s.bucket, e.kind$q$, spine, tbl, predicate) $$;

SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SELECT 'f2_table where active' AS case_name, * FROM check_plan(replace(flavor_sql('facts_f2t', 'avg(e.val)', 'spine_act s'), 'GROUP BY 1, 2', 'WHERE s.active GROUP BY 1, 2'));
SELECT 'f2_table where active values' AS case_name, * FROM check_plan(replace(flavor_sql('facts_f2t', 'avg(e.val)', '(VALUES (''p1'', true), (''p2'', true), (''p4'', false)) AS s(bucket, active)'), 'GROUP BY 1, 2', 'WHERE s.active GROUP BY 1, 2'));
SELECT 'f2_table excluded 1e308 float4' AS case_name, * FROM check_plan(flavor_sql('facts_f2t', 'avg(e.val::float4)', 'spine_clean s'));
SELECT 'f2_table excluded 1e308 mul 2.0' AS case_name, * FROM check_plan(flavor_sql('facts_f2t', 'avg(e.val * 2.0)', 'spine_clean s'));
SELECT tbl, spine, scan AND same AS pushed_with_parity
FROM (VALUES ('facts'), ('facts_f2t')) AS f(tbl)
CROSS JOIN (VALUES ('spine_act s', 's.active'),
                   ('(VALUES (''p1'', true), (''p4'', false), (NULL, true)) AS s(bucket, active)', 's.active')) AS l(spine, predicate)
CROSS JOIN LATERAL check_plan(quiet_sql(tbl, spine, predicate))
ORDER BY tbl, spine;
SELECT NOT scan AND same AS raising_on_falls_back
FROM check_plan(replace(replace(quiet_sql('facts', 'spine_act s', 's.active'), 'avg(e.val)', 'count(e.val)'),
                        'ON s.bucket = e.bucket', 'ON s.bucket = e.bucket AND s.note::int > 0'));

CREATE FUNCTION having_sql(tbl text, spine text) RETURNS text LANGUAGE sql AS $$
SELECT format($q$SELECT s.bucket, count(1.0 / e.x)
FROM %s LEFT JOIN (
  SELECT CASE WHEN f.id = 20001 THEN 0 ELSE 1 END AS x, p.bucket
  FROM %I f JOIN periods p ON f.dt <@ p.rng WHERE f.deleted_at IS NULL
) e ON s.bucket = e.bucket
GROUP BY s.bucket, s.active HAVING s.active ORDER BY s.bucket$q$, spine, tbl) $$;

SELECT bool_and(rows_of(q, true) = rows_of(q, false) AND rows_of(q, true) LIKE '(p1,%') AS having_keeps_parity
FROM (VALUES ('spine_act s'), ('(VALUES (''p1'', true), (''p4'', false)) AS s(bucket, active)')) AS l(source)
CROSS JOIN LATERAL having_sql('facts', source) AS q \gset
\echo HAVING parity :having_keeps_parity
RESET seq_page_cost;
RESET random_page_cost;

CREATE FUNCTION check_f1_flavors() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE tbl text; q text; r record;
BEGIN
	IF current_setting('sift.test_create_format1', true) IS NULL THEN
		RETURN true;
	END IF;
	PERFORM set_config('sift.test_create_format1', 'on', true);
	CREATE TABLE facts_f1c (LIKE facts) WITH (autovacuum_enabled = false);
	INSERT INTO facts_f1c SELECT * FROM facts;
	CREATE INDEX facts_f1c_col ON facts_f1c USING sift_col (id, entity_id, dt, deleted_at, kind, metrics, notes)
	WITH (key_order = 'entity_id, dt', paths = 'metrics.* float8, notes[]{kind text, n int}', scope = 'grp_id: entity_id -> members(entity_id, grp_id)', track_changes = 'ctid');
	CREATE TABLE facts_f1t (LIKE facts) USING sift_table WITH (autovacuum_enabled = false);
	PERFORM sift.table_set_paths('facts_f1t', 'metrics', 'metrics.* float8');
	INSERT INTO facts_f1t SELECT * FROM facts;
	PERFORM set_config('sift.test_create_format1', 'off', true);
	EXECUTE 'ANALYZE facts_f1c, facts_f1t';
	FOREACH tbl IN ARRAY ARRAY['facts_f1c', 'facts_f1t'] LOOP
		IF tbl = 'facts_f1t' THEN
			PERFORM set_config('seq_page_cost', '1000', true);
			PERFORM set_config('random_page_cost', '1000', true);
		END IF;
		FOR q IN VALUES
			(replace(flavor_sql(tbl, 'avg(e.val)', 'spine_act s'), 'GROUP BY 1, 2', 'WHERE s.active GROUP BY 1, 2')),
			(replace(flavor_sql(tbl, 'avg(e.val)', '(VALUES (''p1'', true), (''p2'', true), (''p4'', false)) AS s(bucket, active)'), 'GROUP BY 1, 2', 'WHERE s.active GROUP BY 1, 2')),
			(flavor_sql(tbl, 'avg(e.val)', 'spine_clean s')),
			(flavor_sql(tbl, 'avg(e.val::float4)', 'spine_clean s')),
			(flavor_sql(tbl, 'avg(e.val * 2.0)', 'spine_clean s'))
		LOOP
			SELECT * INTO r FROM check_plan(q);
			IF NOT r.scan OR NOT r.same THEN
				RAISE EXCEPTION 'F1 pushdown/parity mismatch on %: scan=% same=% q=%', tbl, r.scan, r.same, q;
			END IF;
		END LOOP;
		SELECT * INTO r FROM check_plan(quiet_sql(tbl, 'spine_act s', 's.active'));
		IF NOT r.scan OR NOT r.same THEN
			RAISE EXCEPTION 'F1 quiet subquery mismatch on %: scan=% same=%', tbl, r.scan, r.same;
		END IF;
		FOR q IN VALUES (having_sql(tbl, 'spine_act s')),
			(having_sql(tbl, '(VALUES (''p1'', true), (''p4'', false)) AS s(bucket, active)'))
		LOOP
			IF rows_of(q, true) IS DISTINCT FROM rows_of(q, false) OR rows_of(q, true) NOT LIKE '(p1,%' THEN
				RAISE EXCEPTION 'F1 HAVING parity mismatch on %', tbl;
			END IF;
		END LOOP;
		PERFORM set_config('seq_page_cost', '1', true);
		PERFORM set_config('random_page_cost', '4', true);
		FOR q IN VALUES
			(replace(flavor_sql(tbl, 'avg(e.val)', 'spine_act s', ' AND s.note::int > 0'), 'GROUP BY 1, 2', 'WHERE s.active GROUP BY 1, 2')),
			(flavor_sql(tbl, 'avg(e.val)', 'spine_dup s')),
			(flavor_sql(tbl, 'avg(e.val)', '(VALUES (''p6''), (''p6'')) AS s(bucket)'))
		LOOP
			IF rows_of(q, false) IS DISTINCT FROM rows_of(q, true) THEN
				RAISE EXCEPTION 'F1 parity mismatch on %: % vs %', tbl, rows_of(q, false), rows_of(q, true);
			END IF;
		END LOOP;
	END LOOP;
	DROP TABLE facts_f1c, facts_f1t;
	RETURN true;
END $$;
SELECT check_f1_flavors() AS f1_parity;

DROP FUNCTION check_f1_flavors(), having_sql(text, text), quiet_sql(text, text, text), flavor_sql(text, text, text, text), check_plan(text), rows_of(text, bool), spine_sql(int, text, text);
DROP TABLE facts, facts_f2t, members, periods, spine, spine_act, spine_dup, spine_clean, map_rules, item_rules;
