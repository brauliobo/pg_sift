-- A list of buckets LEFT JOINed to a sub-select of the facts that unnests a JSONB document (agg/plan/left_partials.c) is aggregated by the scan below the join when the statement also
-- groups by a key of the sub-select, averages a float or counts distinct rows: the sub-select groups by that key too and reads the buckets of the list alone, so a cast that raises
-- or a float sum that overflows on a bucket the list lacks raises nowhere. A mapping LEFT JOIN beside a lateral unnest is inlined (agg/plan/lateral_inline.c) under a statement with
-- sub-selects, grouping sets and CTEs, and jsonb_path_exists filters run beside a range join of a list of periods under grouping sets. Every answer is the normal plan's: buckets no
-- row matches, an empty sub-select, NULL and empty documents, rows in no, one or both periods, and the error of a raising cast.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;

CREATE TABLE members (entity_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (entity_id, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO members SELECT e, 1 + e % 3 FROM generate_series(1, 30) e;
CREATE TABLE periods (bucket text PRIMARY KEY, rng daterange NOT NULL);
INSERT INTO periods VALUES ('p1', daterange('2025-01-01', '2025-03-01')), ('p2', daterange('2025-03-01', '2025-06-01')), ('p3', daterange('2030-01-01', '2030-02-01')),
                           ('p4', daterange('2026-01-01', '2026-02-01')), ('p5', daterange('2026-02-01', '2026-03-01'));
CREATE TABLE spine (bucket text);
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

DROP FUNCTION check_plan(text), rows_of(text, bool), spine_sql(int, text, text);
DROP TABLE facts, members, periods, spine, map_rules, item_rules;
