\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET timezone = 'UTC';

CREATE TABLE union_dims (id int PRIMARY KEY);
INSERT INTO union_dims VALUES (1), (2);
CREATE TABLE union_events (id int PRIMARY KEY, dim int, day date, removed bool, doc jsonb);
INSERT INTO union_events VALUES
    (1, 1, '2024-02-29', false, '{"a":"x","b":"y"}'),
    (2, 2, '2025-02-01', false, '{"a":"x"}'),
    (3, 1, '2025-02-28', false, '{"a":"y"}'),
    (4, 1, '2025-02-28', true,  '{"a":"z"}'),
    (5, 3, '2025-02-28', false, '{"a":"z"}'),
    (6, 1, '300000-01-01', false, '{"a":"z"}'),
    (7, 1, NULL, false, '{"a":"z"}');
CREATE INDEX union_events_col ON union_events USING sift_col (id, dim, day, removed, doc)
    WITH (paths = 'doc.* astext');
VACUUM (FREEZE, ANALYZE) union_events;
SET enable_nestloop = off;

CREATE FUNCTION union_check(q text, expect_scan bool DEFAULT true, expect_count int DEFAULT NULL,
                            inlined_cte text DEFAULT NULL)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    l text;
    plan text := '';
    sift_rows jsonb;
    pg_rows jsonb;
BEGIN
    FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        plan := plan || l || E'\n';
    END LOOP;
    IF expect_scan AND (plan !~ 'Custom Scan \(Sift (Two-Level )?Aggregate\)' OR plan ~ 'Append') THEN
        RAISE EXCEPTION 'expected an aggregate scan without Append:%', plan;
    ELSIF NOT expect_scan AND plan ~ 'Custom Scan \(Sift (Two-Level )?Aggregate\)' THEN
        RAISE EXCEPTION 'expected PostgreSQL to plan this query:%', plan;
    END IF;
    IF inlined_cte IS NOT NULL AND plan LIKE '%CTE Scan on ' || inlined_cte || '%' THEN
        RAISE EXCEPTION 'expected an inlined dimension:%', plan;
    END IF;
    EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (%s) r', q) INTO sift_rows;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (%s) r', q) INTO pg_rows;
    RESET sift.enable_agg;
    IF sift_rows IS DISTINCT FROM pg_rows THEN
        RAISE EXCEPTION 'different results: % vs %', sift_rows, pg_rows;
    END IF;
    IF expect_count IS NOT NULL AND (SELECT sum((v->>'n')::int) FROM jsonb_array_elements(pg_rows) v) IS DISTINCT FROM expect_count THEN
        RAISE EXCEPTION 'unexpected multiplicity: %', pg_rows;
    END IF;
    RETURN 'ok';
END $$;

SELECT union_check($q$
    WITH dims AS (SELECT id FROM union_dims), events AS (
        SELECT f.doc, 'a'::text AS period, NULL::date AS bucket
        FROM union_events f JOIN dims d ON f.dim = d.id
        WHERE NOT f.removed AND f.day >= DATE '2025-02-01' AND f.day <= DATE '2025-02-28'
        UNION ALL
        SELECT f.doc, 'b'::text, NULL::date
        FROM union_events f JOIN dims d ON f.dim = d.id
        WHERE NOT f.removed AND f.day >= DATE '2024-02-01' AND f.day <= DATE '2024-02-29'
    )
    SELECT period, bucket, e.key, count(*) AS n
    FROM events CROSS JOIN LATERAL jsonb_each_text(doc) e GROUP BY 1, 2, 3
$q$, true, 4) AS joined;

WITH statement(q) AS (VALUES ($q$
    WITH events AS (
        SELECT doc, 'a'::text AS period, date_trunc('month', day)::date AS bucket
        FROM union_events
        WHERE NOT removed AND day >= DATE '2025-02-01' AND day < DATE '2025-03-01'
          AND dim IN (SELECT id FROM union_dims)
        UNION ALL
        SELECT doc, 'b'::text, (date_trunc('month', day)::date + INTERVAL '1 year')::date
        FROM union_events
        WHERE NOT removed AND day >= DATE '2024-02-01' AND day < DATE '2024-03-01'
          AND dim IN (SELECT id FROM union_dims)
    )
    SELECT period, bucket, e.key, count(*) AS n
    FROM events CROSS JOIN LATERAL jsonb_each_text(doc) e GROUP BY 1, 2, 3
$q$))
SELECT unit, union_check(replace(q, 'month', unit), true, 4) AS parity
FROM statement CROSS JOIN unnest(ARRAY['day', 'week', 'month', 'quarter', 'year']) unit;

SELECT union_check($q$
    WITH events AS (
        SELECT doc FROM union_events WHERE NOT removed AND day < DATE '2025-02-02'
        UNION ALL
        SELECT doc FROM union_events WHERE NOT removed AND DATE '2024-02-29' = day
        UNION ALL
        SELECT doc FROM union_events WHERE NOT removed AND day >= DATE '2026-02-02' AND day < DATE '2026-02-01'
        UNION ALL
        SELECT doc FROM union_events WHERE NOT removed AND day <@ '[2025-02-28,2025-03-01)'::daterange
    )
    SELECT e.key, count(*) AS n
    FROM events CROSS JOIN LATERAL jsonb_each_text(doc) e GROUP BY 1
$q$, true, 7) AS overlap_and_empty;

SELECT union_check($q$
    WITH events AS (
        SELECT doc, CASE WHEN EXTRACT(MONTH FROM day) = 2 THEN 'early'::text ELSE 'other' END AS season
        FROM union_events WHERE day >= DATE '2024-02-01' AND day < DATE '2024-03-01'
        UNION ALL
        SELECT doc, CASE WHEN EXTRACT(MONTH FROM day) = 2 THEN 'late'::text ELSE 'other' END
        FROM union_events WHERE day >= DATE '2025-02-01' AND day < DATE '2025-03-01'
    )
    SELECT season, e.key, count(*) AS n
    FROM events CROSS JOIN LATERAL jsonb_each_text(doc) e GROUP BY 1, 2
$q$, true, 6) AS seasons;

SELECT arms, union_check(format(
    'WITH u AS (%s) SELECT k, e.key, count(*) AS n FROM u, LATERAL jsonb_each_text(doc) e GROUP BY 1, 2',
    string_agg(format('SELECT doc, %s AS k FROM union_events WHERE day >= %L::date AND day < %L::date',
                      i, d, d + 1), ' UNION ALL ' ORDER BY i)
), true, 3) AS parity
FROM unnest(ARRAY[20, 32, 70]) arms CROSS JOIN LATERAL generate_series(0, arms - 1) i
CROSS JOIN LATERAL (SELECT CASE WHEN i = 0 THEN DATE '2024-02-29' ELSE DATE '2025-02-01' + 2 * (arms - 1 - i) END AS d) r
GROUP BY arms ORDER BY arms;

SELECT name, union_check(
    'WITH events AS (' || arms || ') SELECT e.key, count(*) AS n FROM events, LATERAL jsonb_each_text(doc) e GROUP BY 1',
    false
) AS parity
FROM (VALUES
    ('different source',
     $$SELECT doc FROM union_events WHERE day = DATE '2024-02-29'
     UNION ALL SELECT jsonb_build_object('a', id) AS doc FROM union_dims$$),
    ('distinct',
     $$SELECT doc FROM union_events WHERE day = DATE '2024-02-29'
     UNION SELECT doc FROM union_events WHERE day = DATE '2025-02-01'$$),
    ('limit',
     $$(SELECT doc FROM union_events WHERE day = DATE '2024-02-29' LIMIT 1)
     UNION ALL SELECT doc FROM union_events WHERE day = DATE '2025-02-01'$$),
    ('volatile',
     $$SELECT doc FROM union_events WHERE day = DATE '2024-02-29' AND random() >= 0
     UNION ALL SELECT doc FROM union_events WHERE day = DATE '2025-02-01'$$)
) cases(name, arms)
ORDER BY name;

CREATE FUNCTION union_error(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
    PERFORM set_config('sift.enable_agg', enabled::text, true);
    EXECUTE q;
    RETURN 'no error';
EXCEPTION WHEN OTHERS THEN
    RETURN SQLSTATE;
END $$;

WITH statement(q) AS (VALUES ($q$
    WITH events AS (
        SELECT doc, date_trunc('month', day)::date AS bucket
        FROM union_events WHERE day = DATE '2025-02-01'
        UNION ALL
        SELECT doc, (date_trunc('month', day)::date + INTERVAL '5000000 years')::date
        FROM union_events WHERE day = DATE '2024-02-29'
    )
    SELECT bucket, e.key, count(*) FROM events, LATERAL jsonb_each_text(doc) e GROUP BY 1, 2
$q$))
SELECT union_error(q, true) AS sift_sqlstate, union_error(q, false) AS pg_sqlstate FROM statement;

SELECT union_check($q$
    SELECT d.id, counts.*
    FROM union_dims d CROSS JOIN LATERAL (
        WITH events AS (
            SELECT doc, d.id AS outer_id FROM union_events WHERE day = DATE '2024-02-29'
            UNION ALL
            SELECT doc, d.id FROM union_events WHERE day = DATE '2025-02-01'
        )
        SELECT e.key, count(*) AS n FROM events, LATERAL jsonb_each_text(doc) e GROUP BY 1
    ) counts
$q$, false, 6) AS correlated;

INSERT INTO union_events VALUES
    (8, 1, '5874897-12-31', true, '{"a":"end"}'),
    (9, 1, '-infinity', true, '{"a":"past"}'),
    (10, 1, 'infinity', true, '{"a":"future"}'),
    (11, 1, '0001-12-31 BC', true, '{"a":"bc"}'),
    (12, 1, '0001-01-01', true, '{"a":"ad"}');
VACUUM (FREEZE, ANALYZE) union_events;

SELECT union_check($q$
    WITH events AS (
        SELECT doc, day::timestamp AS bucket FROM union_events WHERE day = DATE '2024-02-29'
        UNION ALL
        SELECT doc, day::timestamp FROM union_events WHERE day = DATE '2025-02-01'
        UNION ALL
        SELECT doc, day::timestamp FROM union_events WHERE day = DATE '2025-02-28'
        UNION ALL
        SELECT doc, day::timestamp FROM union_events WHERE day = DATE '2025-03-01'
    )
    SELECT e.key, count(*) AS n
    FROM events, LATERAL jsonb_each_text(doc) e WHERE bucket >= TIMESTAMP '2025-01-01' GROUP BY 1
$q$, NULL, 4) AS pulled_up;

SELECT union_check($q$
    WITH events AS (
        SELECT doc, 'past' AS period FROM union_events WHERE day = DATE '-infinity'
        UNION ALL
        SELECT doc, 'end' FROM union_events WHERE day = DATE '5874897-12-31'
        UNION ALL
        SELECT doc, 'future' FROM union_events WHERE day > DATE '5874897-12-31' AND day <= DATE 'infinity'
        UNION ALL
        SELECT doc, 'bc' FROM union_events WHERE day >= DATE '0002-01-01 BC' AND day < DATE '0001-01-01'
    )
    SELECT period, e.key, count(*) AS n FROM events, LATERAL jsonb_each_text(doc) e GROUP BY 1, 2
$q$, true, 4) AS date_edges;

SELECT union_check($q$
    WITH selected AS MATERIALIZED (
        SELECT dim FROM (SELECT dim, (doc->>'a')::float8 AS unused FROM union_events) candidates
        GROUP BY dim ORDER BY count(*) DESC, dim LIMIT 1
    ), events AS (
        SELECT doc, 'a' AS period FROM union_events
        WHERE NOT removed AND day = DATE '2024-02-29' AND dim IN (SELECT dim FROM selected)
        UNION ALL
        SELECT doc, 'b' FROM union_events
        WHERE NOT removed AND day = DATE '2025-02-28' AND dim IN (SELECT dim FROM selected)
    )
    SELECT period, e.key, count(*) AS n FROM events, LATERAL jsonb_each_text(doc) e GROUP BY 1, 2
$q$, true, 3) AS ranked_filter;

INSERT INTO union_dims SELECT g FROM generate_series(4, 256) g;
INSERT INTO union_events
    SELECT 20 + g, 1 + g % 4,
        CASE WHEN g % 2 = 0 THEN DATE '2024-02-29' ELSE DATE '2025-02-28' END, false, '{"a":"x"}'
    FROM generate_series(1, 8192) g;
VACUUM (FREEZE, ANALYZE) union_events, union_dims;

SELECT union_check($q$
    WITH dims AS MATERIALIZED (SELECT id FROM union_dims), events AS (
        SELECT 'a' AS period
        FROM union_events f JOIN dims d ON f.dim = d.id
        WHERE NOT f.removed AND f.day = DATE '2025-02-28'
        UNION ALL
        SELECT 'b' FROM union_events f JOIN dims d ON f.dim = d.id
        WHERE NOT f.removed AND f.day = DATE '2024-02-29'
    )
    SELECT period, count(*) AS n FROM events GROUP BY 1
$q$, true, 6146, 'dims') AS materialized_dimension;

DROP FUNCTION union_check(text, bool, int, text), union_error(text, bool);
DROP TABLE union_events, union_dims;
RESET enable_nestloop;
RESET timezone;

CREATE TEMP TABLE events (id int PRIMARY KEY, entity_id int NOT NULL, day date NOT NULL, items jsonb NOT NULL);
INSERT INTO events
SELECT g, 1 + g % 50, date '2025-01-01' + (g * 7919 % 360),
       jsonb_build_array(jsonb_build_object('category', chr(97 + g % 3), 'label', chr(97 + g % 7)),
                         jsonb_build_object('category', chr(97 + g % 5), 'label', chr(97 + g % 11)))
FROM generate_series(1, 20000) g;
CREATE INDEX events_col ON events USING sift_col (id, entity_id, day, items)
WITH (paths = 'items[]{category astext, label astext}');
VACUUM (FREEZE, ANALYZE) events;
CREATE TEMP TABLE entities (id int PRIMARY KEY, active bool NOT NULL);
INSERT INTO entities SELECT g, g % 8 <> 0 FROM generate_series(1, 50) g;
CREATE INDEX entities_col ON entities USING sift_col (id, active);
VACUUM (FREEZE, ANALYZE) entities;
CREATE FUNCTION pg_temp.check_ranked_rollup(q text)
RETURNS TABLE (three_arms bool, ranked_once bool, rank_aggregates bool, parity bool)
LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  ranked jsonb;
  sift_rows jsonb;
  pg_rows jsonb;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  plan := plan->0->'Plan';
  SELECT node INTO STRICT ranked FROM jsonb_array_elements(plan->'Plans') node
  WHERE node->>'Subplan Name' = 'CTE top_entities';
  three_arms := plan @> '{"Custom Plan Provider":"Sift Two-Level Aggregate","Input Aggregate Count":3}';
  ranked_once := ranked @> '{"Node Type":"Limit","Actual Rows":5,"Actual Loops":1}';
  rank_aggregates := 2 = (SELECT count(*) FROM jsonb_path_query(ranked,
    'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)'));

  EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (%s) r', q) INTO sift_rows;
  SET LOCAL sift.enable_agg = off;
  EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (%s) r', q) INTO pg_rows;
  parity := sift_rows IS NOT DISTINCT FROM pg_rows;
  RETURN NEXT;
END $$;

-- Both ranking branches run once; the three rollup arms share the collapsed fact scan.
SELECT * FROM pg_temp.check_ranked_rollup($q$
WITH rank_input AS NOT MATERIALIZED (SELECT entity_id, day FROM events),
current_counts AS (
  SELECT entity_id, count(*) AS n FROM rank_input
  WHERE day >= DATE '2025-07-01' GROUP BY entity_id
),
previous_counts AS (
  SELECT entity_id, count(*) AS n FROM rank_input
  WHERE day < DATE '2025-07-01' GROUP BY entity_id
),
top_entities AS MATERIALIZED (
  SELECT cur.entity_id
  FROM current_counts cur JOIN previous_counts prev USING (entity_id)
  ORDER BY row_number() OVER (ORDER BY cur.n DESC, prev.n DESC, cur.entity_id)
  LIMIT 5
),
active_entities AS (SELECT id FROM entities WHERE active),
base_facts AS (
  SELECT e.id, e.items, 'current' AS period FROM events e JOIN active_entities a ON a.id = e.entity_id
  WHERE entity_id IN (SELECT entity_id FROM top_entities)
    AND day >= DATE '2025-07-01' AND day <= DATE '2025-12-31'
  UNION ALL
  SELECT e.id, e.items, 'previous' AS period FROM events e JOIN active_entities a ON a.id = e.entity_id
  WHERE entity_id IN (SELECT entity_id FROM top_entities)
    AND day >= DATE '2025-01-01' AND day <= DATE '2025-06-30'
),
mapped_rows AS MATERIALIZED (
  SELECT b.id, b.period, i.category, i.label
  FROM base_facts b
  INNER JOIN LATERAL jsonb_to_recordset(b.items) AS i(category text, label text) ON true
),
per_event AS (
  SELECT period, id, category, label, count(*) AS item_count FROM mapped_rows GROUP BY 1, 2, 3, 4
  UNION ALL
  SELECT period, id, category, NULL::text, count(*) FROM mapped_rows GROUP BY 1, 2, 3
  UNION ALL
  SELECT period, id, NULL::text, NULL::text, count(*) FROM mapped_rows GROUP BY 1, 2
)
SELECT period, category, label, count(*) AS event_count, sum(item_count) AS item_count
FROM per_event GROUP BY 1, 2, 3
$q$);
\pset format aligned
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
