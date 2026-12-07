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

CREATE FUNCTION union_check(q text, expect_scan bool DEFAULT true, expect_count int DEFAULT NULL)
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
    'WITH events AS (%s) SELECT period, e.key, count(*) AS n FROM events, LATERAL jsonb_each_text(doc) e GROUP BY 1, 2',
    string_agg(format('SELECT doc, %s AS period FROM union_events WHERE day = %L::date', i, DATE '2025-02-01' + i), ' UNION ALL ' ORDER BY i)
), arms = 16, 1) AS parity
FROM unnest(ARRAY[16, 17]) arms CROSS JOIN LATERAL generate_series(0, arms - 1) i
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

DROP FUNCTION union_check(text, bool, int), union_error(text, bool);
DROP TABLE union_events, union_dims;
RESET enable_nestloop;
RESET timezone;
RESET max_parallel_workers_per_gather;
