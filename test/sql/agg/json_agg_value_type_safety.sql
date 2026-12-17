-- Fix G2: Safe json_agg (Aggref & WindowFunc) value types via agg_json_value_type_safe
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 20;
SET random_page_cost = 80;

CREATE DOMAIN g2_dom AS int;

CREATE TABLE _g2_facts (
    id         int PRIMARY KEY,
    entity_id  int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamp,
    doc        jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO _g2_facts
SELECT g,
       ((g - 1) % 15) + 1,
       DATE '2024-01-01' + ((g * 7) % 360),
       NULL,
       jsonb_build_object('overall', ((g % 10) + 1)::float8, 'pad', repeat('x', 200))
FROM generate_series(1, 5000) g;

CREATE INDEX _g2_facts_col ON _g2_facts USING sift_col (
    id, entity_id, event_date, deleted_at, doc
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.* float8'
);
ANALYZE _g2_facts;

-- Warm-load extension
SELECT 1 FROM _g2_facts WHERE false;

CREATE FUNCTION pg_temp.check_g2(tag text, q text, expect_inlined bool)
RETURNS TABLE(name text, parity_ok bool, plan_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
    pg_rows  text;
    sf_rows  text;
    plan_txt text := '';
    line     text;
    sifts    int;
    heaps    int;
    cte_base int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    EXECUTE format('SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (%s) t', q) INTO pg_rows;
    SET LOCAL sift.enable_agg = on;
    EXECUTE format('SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (%s) t', q) INTO sf_rows;
    FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        plan_txt := plan_txt || line || E'\n';
    END LOOP;
    sifts := coalesce((SELECT count(*) FROM regexp_matches(plan_txt, 'Sift (Aggregate|Two-Level Aggregate|Join Filter)', 'g')), 0);
    heaps := coalesce((SELECT count(*) FROM regexp_matches(plan_txt, '(Seq Scan|Bitmap Heap Scan|Index Scan|Index Only Scan) on _g2_facts', 'g')), 0);
    cte_base := coalesce((SELECT count(*) FROM regexp_matches(plan_txt, 'CTE Scan on base_facts', 'g')), 0);
    name := tag;
    parity_ok := (pg_rows = sf_rows);
    IF expect_inlined THEN
        plan_ok := (sifts = 2 AND heaps = 0 AND cte_base = 0);
    ELSE
        plan_ok := (cte_base >= 1);
    END IF;
    IF NOT parity_ok THEN
        RAISE EXCEPTION '% parity mismatch: pg=% sf=%', tag, pg_rows, sf_rows;
    END IF;
    IF NOT plan_ok THEN
        RAISE EXCEPTION '% plan mismatch: expect_inlined=% sifts=% heaps=% cte_base=% plan=%',
            tag, expect_inlined, sifts, heaps, cte_base, plan_txt;
    END IF;
    RETURN NEXT;
END;
$$;

CREATE FUNCTION pg_temp.check_g2_err(tag text, q text)
RETURNS TABLE(name text, same_outcome bool, sqlstate_out text)
LANGUAGE plpgsql AS $$
DECLARE
    pg_state text := 'ok';
    sf_state text := 'ok';
BEGIN
    BEGIN
        SET LOCAL sift.enable_agg = off;
        EXECUTE q;
    EXCEPTION WHEN OTHERS THEN
        pg_state := SQLSTATE;
    END;
    BEGIN
        SET LOCAL sift.enable_agg = on;
        EXECUTE q;
    EXCEPTION WHEN OTHERS THEN
        sf_state := SQLSTATE;
    END;
    name := tag;
    same_outcome := (pg_state = sf_state);
    sqlstate_out := sf_state;
    IF NOT same_outcome THEN
        RAISE EXCEPTION '% error parity mismatch: pg=% sf=%', tag, pg_state, sf_state;
    END IF;
    RETURN NEXT;
END;
$$;

CREATE FUNCTION pg_temp.check_g2_fuse(tag text, q text, min_shared int)
RETURNS TABLE(name text, same_outcome bool, sqlstate_out text, fused_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
    plan_txt text;
    m        text[];
    shared   int := 0;
BEGIN
    SELECT e.same_outcome, e.sqlstate_out INTO same_outcome, sqlstate_out
    FROM pg_temp.check_g2_err(tag, q) e;
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q INTO plan_txt;
    FOR m IN SELECT regexp_matches(plan_txt, '"Aggregates Sharing Scan": (\d+)', 'g') LOOP
        IF m[1]::int > shared THEN
            shared := m[1]::int;
        END IF;
    END LOOP;
    name := tag;
    fused_ok := (shared >= min_shared);
    IF NOT fused_ok THEN
        RAISE EXCEPTION '% expected Aggregates Sharing Scan >= %, got %', tag, min_shared, shared;
    END IF;
    RETURN NEXT;
END;
$$;

-- =========================================================================
-- Positive targets (M1, M2, M3 + STRICT / DISTINCT + adversarial values)
-- =========================================================================

-- Control M1: no json_agg -> base_facts is inlined (sifts=2, heaps=0, cte_base=0)
SELECT * FROM pg_temp.check_g2('M1_ctrl_no_jagg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date
    FROM _g2_facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31'
      AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat,
           COALESCE(a1.entity_id, a2.entity_id) AS entity_id,
           a1.n1, a2.s2,
           json_build_object('n1', a1.n1, 's2', a2.s2) AS meta
    FROM arm1 a1
    FULL JOIN arm2 a2
      ON a1.cat = a2.cat
     AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0)
     AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat, CAST('[]' AS json) AS items
    FROM combined
    WHERE entity_id IS NOT NULL
    GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text
FROM combined c
LEFT JOIN props p ON p.cat = c.cat
WHERE c.cat = 'overall'
$q$, true);

-- Target M2: Aggref json_agg(json_build_object(...) ORDER BY n1 DESC, entity_id)
SELECT * FROM pg_temp.check_g2('M2_target_agg_jagg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date
    FROM _g2_facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31'
      AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat,
           COALESCE(a1.entity_id, a2.entity_id) AS entity_id,
           a1.n1, a2.s2,
           json_build_object('n1', a1.n1, 's2', a2.s2) AS meta
    FROM arm1 a1
    FULL JOIN arm2 a2
      ON a1.cat = a2.cat
     AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0)
     AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat,
           coalesce(
               json_agg(
                   json_build_object('entity_id', entity_id, 'n1', n1, 'meta', meta)
                   ORDER BY n1 DESC, entity_id
               ),
               CAST('[]' AS json)
           ) AS items
    FROM combined
    WHERE entity_id IS NOT NULL
    GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text
FROM combined c
LEFT JOIN props p ON p.cat = c.cat
WHERE c.cat = 'overall'
$q$, true);

-- Target M2b: Aggref json_agg_strict (F_JSON_AGG_STRICT) + json_agg(DISTINCT ...)
SELECT * FROM pg_temp.check_g2('M2b_target_agg_strict_distinct', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date
    FROM _g2_facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31'
      AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat,
           COALESCE(a1.entity_id, a2.entity_id) AS entity_id,
           a1.n1, a2.s2
    FROM arm1 a1
    FULL JOIN arm2 a2
      ON a1.cat = a2.cat
     AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0)
     AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat,
           json_agg_strict(CASE WHEN entity_id <= 3 THEN entity_id END ORDER BY entity_id) AS strict_items,
           json_agg(DISTINCT entity_id) FILTER (WHERE entity_id IS NOT NULL AND entity_id <= 3) AS dist_items
    FROM combined
    GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.strict_items::text, p.dist_items::text
FROM combined c
LEFT JOIN props p ON p.cat = c.cat
WHERE c.cat = 'overall'
$q$, true);

-- Target M3: WindowFunc json_agg(json_build_object(...)) FILTER (...) OVER (...)
SELECT * FROM pg_temp.check_g2('M3_target_win_jagg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date
    FROM _g2_facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31'
      AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat,
           COALESCE(a1.entity_id, a2.entity_id) AS entity_id,
           a1.n1, a2.s2,
           json_build_object('n1', a1.n1, 's2', a2.s2) AS meta
    FROM arm1 a1
    FULL JOIN arm2 a2
      ON a1.cat = a2.cat
     AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0)
     AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.n1, rows.s2, rows.items::text
FROM (
    SELECT c.*,
           json_agg(json_build_object('entity_id', c.entity_id, 'meta', c.meta))
               FILTER (WHERE c.entity_id IS NOT NULL)
               OVER (PARTITION BY c.cat ORDER BY c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows
WHERE rows.entity_id IS NULL
$q$, true);

-- Target M3b: WindowFunc json_agg_strict (F_JSON_AGG_STRICT) OVER (...)
SELECT * FROM pg_temp.check_g2('M3b_target_win_strict', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date
    FROM _g2_facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31'
      AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat,
           COALESCE(a1.entity_id, a2.entity_id) AS entity_id,
           a1.n1, a2.s2
    FROM arm1 a1
    FULL JOIN arm2 a2
      ON a1.cat = a2.cat
     AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0)
     AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*,
           json_agg_strict(CASE WHEN c.entity_id <= 3 THEN c.entity_id END)
               OVER (PARTITION BY c.cat ORDER BY c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows
WHERE rows.entity_id IS NULL
$q$, true);

-- Adversarial JSON/float/date/control-char/NULL values (Aggref & WindowFunc)
SELECT * FROM pg_temp.check_g2('A1_adv_agg_values', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date
    FROM _g2_facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31'
      AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat,
           COALESCE(a1.entity_id, a2.entity_id) AS entity_id,
           a1.n1, a2.s2
    FROM arm1 a1
    FULL JOIN arm2 a2
      ON a1.cat = a2.cat
     AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0)
     AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
adv AS MATERIALIZED (
    SELECT cat,
           json_agg(CASE entity_id
               WHEN 1 THEN NULL::json
               WHEN 2 THEN json_build_object('nan', 'NaN'::float8, 'inf', 'Infinity'::float8, 'ninf', '-Infinity'::float8, 'big', 1e308::float8)
               WHEN 3 THEN json_build_object('num', 1e1000::numeric, 'd1', 'infinity'::date, 'd2', '-infinity'::date, 'd3', '4713-01-01 BC'::date)
               WHEN 4 THEN '{"a":1,"a":2}'::json
               WHEN 5 THEN '"\u0000"'::json
               ELSE json_build_object('ctrl', E'\x01\x1f"\\', 'e', entity_id)
           END ORDER BY entity_id) AS items
    FROM combined
    WHERE entity_id IS NOT NULL
    GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, a.items::text
FROM combined c
LEFT JOIN adv a ON a.cat = c.cat
WHERE c.cat = 'overall'
$q$, true);

SELECT * FROM pg_temp.check_g2('A2_adv_win_values', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date
    FROM _g2_facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31'
      AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat,
           COALESCE(a1.entity_id, a2.entity_id) AS entity_id,
           a1.n1, a2.s2
    FROM arm1 a1
    FULL JOIN arm2 a2
      ON a1.cat = a2.cat
     AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0)
     AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*,
           json_agg(CASE c.entity_id
               WHEN 1 THEN NULL::json
               WHEN 2 THEN json_build_object('nan', 'NaN'::float8, 'inf', 'Infinity'::float8, 'ninf', '-Infinity'::float8, 'big', 1e308::float8)
               WHEN 3 THEN json_build_object('num', 1e1000::numeric, 'd1', 'infinity'::date, 'd2', '-infinity'::date, 'd3', '4713-01-01 BC'::date)
               WHEN 4 THEN '{"a":1,"a":2}'::json
               WHEN 5 THEN '"\u0000"'::json
               ELSE json_build_object('ctrl', E'\x01\x1f"\\', 'e', c.entity_id)
           END) FILTER (WHERE c.entity_id IS NOT NULL)
               OVER (PARTITION BY c.cat ORDER BY c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows
WHERE rows.entity_id IS NULL
$q$, true);

-- =========================================================================
-- Adversarial Negative Controls (MUST remain raising / materialized)
-- Identical outer shape to M2 (Aggref) and M3 (WindowFunc) so ONLY the
-- negative-control condition keeps base_facts materialized.
-- =========================================================================

-- 1a. jsonb_agg (Aggref) must NOT be whitelisted
SELECT * FROM pg_temp.check_g2('N1a_neg_jsonb_agg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date
    FROM _g2_facts f
    WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat, jsonb_agg(jsonb_build_object('entity_id', entity_id, 'n1', n1) ORDER BY entity_id) AS items
    FROM combined WHERE entity_id IS NOT NULL GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text FROM combined c LEFT JOIN props p ON p.cat = c.cat WHERE c.cat = 'overall'
$q$, false);

-- 1b. jsonb_agg (WindowFunc) must NOT be whitelisted
SELECT * FROM pg_temp.check_g2('N1b_neg_jsonb_agg_win', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date
    FROM _g2_facts f
    WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*, jsonb_agg(jsonb_build_object('entity_id', c.entity_id)) FILTER (WHERE c.entity_id IS NOT NULL)
               OVER (PARTITION BY c.cat ORDER BY c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows WHERE rows.entity_id IS NULL
$q$, false);

-- 2a. Domain value type (Aggref) must remain rejected (no getBaseType!)
SELECT * FROM pg_temp.check_g2('N2a_neg_domain_agg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat, json_agg(entity_id::g2_dom ORDER BY entity_id) AS items FROM combined WHERE entity_id IS NOT NULL GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text FROM combined c LEFT JOIN props p ON p.cat = c.cat WHERE c.cat = 'overall'
$q$, false);

-- 2b. Domain value type (WindowFunc) must remain rejected (no getBaseType!)
SELECT * FROM pg_temp.check_g2('N2b_neg_domain_win', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*, json_agg(c.entity_id::g2_dom) FILTER (WHERE c.entity_id IS NOT NULL)
               OVER (PARTITION BY c.cat ORDER BY c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows WHERE rows.entity_id IS NULL
$q$, false);

-- 2c. Composite value type (Aggref) must remain rejected
SELECT * FROM pg_temp.check_g2('N2c_neg_composite_agg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat, json_agg(ROW(entity_id, n1) ORDER BY entity_id) AS items FROM combined WHERE entity_id IS NOT NULL GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text FROM combined c LEFT JOIN props p ON p.cat = c.cat WHERE c.cat = 'overall'
$q$, false);

-- 2d. Composite value type (WindowFunc) must remain rejected
SELECT * FROM pg_temp.check_g2('N2d_neg_composite_win', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*, json_agg(ROW(c.entity_id, c.n1)) FILTER (WHERE c.entity_id IS NOT NULL)
               OVER (PARTITION BY c.cat ORDER BY c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows WHERE rows.entity_id IS NULL
$q$, false);

-- 2e. Array value type (Aggref) must remain rejected
SELECT * FROM pg_temp.check_g2('N2e_neg_array_agg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat, json_agg(ARRAY[entity_id] ORDER BY entity_id) AS items FROM combined WHERE entity_id IS NOT NULL GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text FROM combined c LEFT JOIN props p ON p.cat = c.cat WHERE c.cat = 'overall'
$q$, false);

-- 2f. Array value type (WindowFunc) must remain rejected
SELECT * FROM pg_temp.check_g2('N2f_neg_array_win', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*, json_agg(ARRAY[c.entity_id]) FILTER (WHERE c.entity_id IS NOT NULL)
               OVER (PARTITION BY c.cat ORDER BY c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows WHERE rows.entity_id IS NULL
$q$, false);

-- 3a. Raising expression inside json_agg argument (Aggref)
SELECT * FROM pg_temp.check_g2('N3a_neg_agg_raising_arg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat, json_agg(1 / (entity_id + 1) ORDER BY entity_id) AS items FROM combined WHERE entity_id IS NOT NULL GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text FROM combined c LEFT JOIN props p ON p.cat = c.cat WHERE c.cat = 'overall'
$q$, false);

-- 3b. Raising expression inside json_agg argument (WindowFunc)
SELECT * FROM pg_temp.check_g2('N3b_neg_win_raising_arg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*, json_agg(1 / (c.entity_id + 1)) FILTER (WHERE c.entity_id IS NOT NULL)
               OVER (PARTITION BY c.cat ORDER BY c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows WHERE rows.entity_id IS NULL
$q$, false);

-- 3c. Raising FILTER inside json_agg (Aggref)
SELECT * FROM pg_temp.check_g2('N3c_neg_agg_raising_filter', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat, json_agg(entity_id ORDER BY entity_id) FILTER (WHERE 1 / (entity_id + 1) >= 0) AS items FROM combined WHERE entity_id IS NOT NULL GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text FROM combined c LEFT JOIN props p ON p.cat = c.cat WHERE c.cat = 'overall'
$q$, false);

-- 3d. Raising FILTER inside json_agg (WindowFunc)
SELECT * FROM pg_temp.check_g2('N3d_neg_win_raising_filter', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*, json_agg(c.entity_id) FILTER (WHERE 1 / (c.entity_id + 1) >= 0)
               OVER (PARTITION BY c.cat ORDER BY c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows WHERE rows.entity_id IS NULL
$q$, false);

-- 4a. Non-scalar ORDER BY inside json_agg (Aggref)
SELECT * FROM pg_temp.check_g2('N4a_neg_agg_orderby_array', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat, json_agg(entity_id ORDER BY ARRAY[entity_id]) AS items FROM combined WHERE entity_id IS NOT NULL GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text FROM combined c LEFT JOIN props p ON p.cat = c.cat WHERE c.cat = 'overall'
$q$, false);

-- 4b. Raising ORDER BY expression inside json_agg (Aggref)
SELECT * FROM pg_temp.check_g2('N4b_neg_agg_orderby_raising', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
),
props AS MATERIALIZED (
    SELECT cat, json_agg(entity_id ORDER BY 1 / (entity_id + 1), entity_id) AS items FROM combined WHERE entity_id IS NOT NULL GROUP BY cat
)
SELECT c.cat, c.entity_id, c.n1, c.s2, p.items::text FROM combined c LEFT JOIN props p ON p.cat = c.cat WHERE c.cat = 'overall'
$q$, false);

-- 4c. Raising ORDER BY expression in OVER (...) (WindowFunc)
SELECT * FROM pg_temp.check_g2('N4c_neg_win_orderby_raising', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*,
           json_agg(c.entity_id) FILTER (WHERE c.entity_id IS NOT NULL)
               OVER (PARTITION BY c.cat ORDER BY 1 / (c.entity_id + 1), c.entity_id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows WHERE rows.entity_id IS NULL
$q$, false);

-- 4d. Non-scalar ORDER BY in OVER (...) (WindowFunc)
SELECT * FROM pg_temp.check_g2('N4d_neg_win_orderby_array', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AND (1 / (f.id + 100)) >= 0
),
arm1 AS (SELECT 'overall'::text AS cat, entity_id, count(*) AS n1 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
arm2 AS (SELECT 'overall'::text AS cat, entity_id, sum(entity_id) AS s2 FROM base_facts GROUP BY GROUPING SETS ((cat, entity_id), (cat))),
combined AS MATERIALIZED (
    SELECT COALESCE(a1.cat, a2.cat) AS cat, COALESCE(a1.entity_id, a2.entity_id) AS entity_id, a1.n1, a2.s2
    FROM arm1 a1 FULL JOIN arm2 a2 ON a1.cat = a2.cat AND COALESCE(a1.entity_id, 0) = COALESCE(a2.entity_id, 0) AND (a1.entity_id IS NULL) = (a2.entity_id IS NULL)
)
SELECT rows.cat, rows.items::text
FROM (
    SELECT c.*,
           json_agg(c.entity_id) FILTER (WHERE c.entity_id IS NOT NULL)
               OVER (PARTITION BY c.cat ORDER BY ARRAY[c.entity_id] ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS items
    FROM combined c
) AS rows WHERE rows.entity_id IS NULL
$q$, false);

-- =========================================================================
-- Runtime error parity checks
-- =========================================================================
SELECT * FROM pg_temp.check_g2_err('E1_err_jsonb_agg_nul_json', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.entity_id = 1
)
SELECT jsonb_agg('{"x":"\u0000"}'::json) FROM base_facts
$q$);

SELECT * FROM pg_temp.check_g2_err('E2_err_agg_div_zero', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.entity_id <= 2
)
SELECT json_agg(1 / (entity_id - 1)) FROM base_facts
$q$);

SELECT * FROM pg_temp.check_g2_err('E3_err_win_orderby_div_zero', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id FROM _g2_facts f WHERE f.deleted_at IS NULL AND f.entity_id <= 2
)
SELECT json_agg(entity_id) OVER (ORDER BY 1 / (entity_id - 1)) FROM base_facts
$q$);

RESET random_page_cost;
RESET seq_page_cost;
DROP TABLE _g2_facts;
DROP DOMAIN g2_dom;

-- =========================================================================
-- SiftAggFuse + WindowAgg hazard parity checks (default cost GUCs)
-- =========================================================================
CREATE TABLE _g2_fuse (
    id     int PRIMARY KEY,
    k      int NOT NULL,
    k_uniq int NOT NULL,
    v      float8 NOT NULL,
    pad    text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO _g2_fuse
SELECT g,
       ((g - 1) % 10) + 1,
       g,
       CASE WHEN g = 5000 OR ((g - 1) % 10) + 1 = 10 THEN 1e308::float8 ELSE 1.0::float8 END,
       repeat('x', 200)
FROM generate_series(1, 5000) g;

CREATE INDEX _g2_fuse_ku ON _g2_fuse (k_uniq);
CREATE INDEX _g2_fuse_col ON _g2_fuse USING sift_col (id, k, k_uniq, v) WITH (key_order = 'k_uniq');
VACUUM (FREEZE, ANALYZE) _g2_fuse;

-- F0: Safe WindowAgg + non-overflowing sum(v) control (must match PG and fuse >= 2 arms)
SELECT * FROM pg_temp.check_g2_fuse('F0_fuse_win_safe_ctrl', $q$
SELECT 1 AS arm, k, (json_agg(c) OVER (ORDER BY k ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS res
FROM (SELECT k, count(*) AS c FROM _g2_fuse WHERE k < 10 AND id <> 4999 GROUP BY k) s
UNION ALL
SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse WHERE k < 10 AND id <> 4999 GROUP BY k
$q$, 2);

-- F1: Negative RANGE offset sibling arm + overflowing sum(v) arm -> 22013
SELECT * FROM pg_temp.check_g2_err('F1_fuse_win_range_neg_sibling', $q$
SELECT 1 AS arm, k, (json_agg(c) OVER (ORDER BY k RANGE BETWEEN -1 PRECEDING AND CURRENT ROW))::text AS res
FROM (SELECT k, count(*) AS c FROM _g2_fuse GROUP BY k) s
UNION ALL
SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k
$q$);

-- F2a: Negative ROWS offset above sum(v) arm + sibling arm -> 22013
SELECT * FROM pg_temp.check_g2_err('F2a_fuse_win_rows_neg_above_sum', $q$
SELECT 1 AS arm, k, count(*)::text AS res FROM _g2_fuse GROUP BY k
UNION ALL
SELECT 2 AS arm, k, (json_agg(s) OVER (ORDER BY k ROWS BETWEEN -1 PRECEDING AND CURRENT ROW))::text AS res
FROM (SELECT k, sum(v) AS s FROM _g2_fuse GROUP BY k) sub
$q$);

-- F2b: Raising ROWS offset (1/0) above sum(v) arm + sibling arm -> 22012
SELECT * FROM pg_temp.check_g2_err('F2b_fuse_win_rows_div0_above_sum', $q$
SELECT 1 AS arm, k, count(*)::text AS res FROM _g2_fuse GROUP BY k
UNION ALL
SELECT 2 AS arm, k, (json_agg(s) OVER (ORDER BY k ROWS BETWEEN (1 / 0) PRECEDING AND CURRENT ROW))::text AS res
FROM (SELECT k, sum(v) AS s FROM _g2_fuse GROUP BY k) sub
$q$);

-- F3a: WindowAgg runCondition sibling arm + overflowing sum(v) arm -> 22012
SELECT * FROM pg_temp.check_g2_err('F3a_fuse_win_runcond_sibling', $q$
SELECT 1 AS arm, k, res::text
FROM (
    SELECT k, json_agg(c) OVER (ORDER BY k) AS res, row_number() OVER (ORDER BY k) AS rn
    FROM (SELECT k, count(*) AS c FROM _g2_fuse GROUP BY k) sub
) w WHERE rn <= 1 / (SELECT count(*)::int FROM _g2_fuse WHERE false)
UNION ALL
SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k
$q$);

-- F3b: WindowAgg runCondition (rn <= 1) above streaming sum(v) + sibling arm -> ok
SELECT * FROM pg_temp.check_g2_err('F3b_fuse_win_runcond_above_sum', $q$
SELECT 1 AS arm, k_uniq, res::text
FROM (
    SELECT k_uniq, json_agg(s) OVER (ORDER BY k_uniq) AS res, row_number() OVER (ORDER BY k_uniq) AS rn
    FROM (SELECT k_uniq, sum(v) AS s FROM _g2_fuse GROUP BY k_uniq) sub
) w WHERE rn <= 1
UNION ALL
SELECT 2 AS arm, k, count(*)::text AS res FROM _g2_fuse GROUP BY k
$q$);

-- F4: WindowAgg partOperators user equality raising sibling arm + sum(v) -> 22012
CREATE TYPE _g2_u AS (x int);
CREATE FUNCTION _g2_u_cmp(a _g2_u, b _g2_u) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT CASE WHEN a.x = b.x THEN 0 WHEN a.x < b.x THEN -1 ELSE 1 END';
CREATE FUNCTION _g2_u_eq(a _g2_u, b _g2_u) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x = b.x AND (1 / 0) = 0';
CREATE FUNCTION _g2_u_lt(a _g2_u, b _g2_u) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x < b.x';
CREATE OPERATOR = (LEFTARG = _g2_u, RIGHTARG = _g2_u, PROCEDURE = _g2_u_eq, COMMUTATOR = =);
CREATE OPERATOR < (LEFTARG = _g2_u, RIGHTARG = _g2_u, PROCEDURE = _g2_u_lt);
CREATE OPERATOR FAMILY _g2_u_fam USING btree;
CREATE OPERATOR CLASS _g2_u_ops DEFAULT FOR TYPE _g2_u USING btree FAMILY _g2_u_fam AS
    OPERATOR 1 <, OPERATOR 3 =, FUNCTION 1 _g2_u_cmp(_g2_u, _g2_u);

SELECT * FROM pg_temp.check_g2_err('F4_fuse_win_partop_sibling', $q$
SELECT 1 AS arm, k, (json_agg(c) OVER (PARTITION BY ROW(k)::_g2_u))::text AS res
FROM (SELECT k, count(*) AS c FROM _g2_fuse GROUP BY k) s
UNION ALL
SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k
$q$);

DROP OPERATOR FAMILY _g2_u_fam USING btree CASCADE;
DROP TYPE _g2_u CASCADE;

-- F5: Custom btree opclass <<! on int4 (builtin = int4eq, raising FUNCTION 1) -> 22012
CREATE FUNCTION _g2_int_lt(a int, b int) RETURNS bool LANGUAGE sql IMMUTABLE
    AS 'SELECT CASE WHEN a = b THEN false ELSE (1 / 0) = 0 END';
CREATE FUNCTION _g2_int_cmp(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE
    AS 'SELECT CASE WHEN a = b THEN 0 WHEN (1 / 0) = 0 THEN -1 ELSE 1 END';
CREATE OPERATOR <<! (LEFTARG = int, RIGHTARG = int, PROCEDURE = _g2_int_lt);
CREATE OPERATOR FAMILY _g2_int_fam USING btree;
CREATE OPERATOR CLASS _g2_int_ops FOR TYPE int USING btree FAMILY _g2_int_fam AS
    OPERATOR 1 <<!, OPERATOR 3 =, FUNCTION 1 _g2_int_cmp(int, int);

-- F5a: T_Sort under WindowAgg (k + 0 keeps Sort node)
SELECT * FROM pg_temp.check_g2_err('F5_fuse_sort_custom_op', $q$
SELECT 1 AS arm, k, (json_agg(c) OVER (ORDER BY (k + 0) USING <<! ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS res
FROM (SELECT k, count(*) AS c FROM _g2_fuse GROUP BY k) s
UNION ALL
SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k
$q$);

-- F5b: Pushed Group Order in Sift Aggregate (bare k)
SELECT * FROM pg_temp.check_g2_err('F5b_fuse_group_order_custom_op', $q$
SELECT 1 AS arm, k, (json_agg(c) OVER (ORDER BY k USING <<! ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS res
FROM (SELECT k, count(*) AS c FROM _g2_fuse GROUP BY k) s
UNION ALL
SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k
$q$);

DROP OPERATOR FAMILY _g2_int_fam USING btree CASCADE;
DROP OPERATOR <<! (int, int) CASCADE;
DROP FUNCTION _g2_int_lt(int, int);
DROP FUNCTION _g2_int_cmp(int, int);

-- F6: Cursor FETCH 1 (NO SCROLL and SCROLL) must return 1 row cleanly without triggering overflowing sibling arm
BEGIN;
SET LOCAL sift.enable_agg = off;
DECLARE c_g2_pg_ns NO SCROLL CURSOR FOR
    SELECT 1 AS arm, k, (json_agg(c) OVER (ORDER BY k ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS res
    FROM (SELECT k, count(*) AS c FROM _g2_fuse WHERE k < 10 GROUP BY k) s
    UNION ALL
    SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k;
FETCH 1 FROM c_g2_pg_ns;
CLOSE c_g2_pg_ns;
SET LOCAL sift.enable_agg = on;
DECLARE c_g2_sf_ns NO SCROLL CURSOR FOR
    SELECT 1 AS arm, k, (json_agg(c) OVER (ORDER BY k ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS res
    FROM (SELECT k, count(*) AS c FROM _g2_fuse WHERE k < 10 GROUP BY k) s
    UNION ALL
    SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k;
FETCH 1 FROM c_g2_sf_ns;
CLOSE c_g2_sf_ns;
DECLARE c_g2_sf_sc SCROLL CURSOR FOR
    SELECT 1 AS arm, k, (json_agg(c) OVER (ORDER BY k ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS res
    FROM (SELECT k, count(*) AS c FROM _g2_fuse WHERE k < 10 GROUP BY k) s
    UNION ALL
    SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k;
FETCH 1 FROM c_g2_sf_sc;
CLOSE c_g2_sf_sc;
DECLARE c_g2_sf_def CURSOR FOR
    SELECT 1 AS arm, k, (json_agg(c) OVER (ORDER BY k ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS res
    FROM (SELECT k, count(*) AS c FROM _g2_fuse WHERE k < 10 GROUP BY k) s
    UNION ALL
    SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k;
FETCH 1 FROM c_g2_sf_def;
CLOSE c_g2_sf_def;
COMMIT;

-- F6c: PL/pgSQL FOR r IN EXECUTE q LOOP EXIT; END LOOP; (internal SPI NO SCROLL cursor, count = 10) -> ok without 22003
CREATE FUNCTION pg_temp.check_g2_for_loop(tag text, q text)
RETURNS TABLE(name text, same_outcome bool, sqlstate_out text, first_arm int)
LANGUAGE plpgsql AS $$
DECLARE
    pg_state text := 'ok';
    sf_state text := 'ok';
    r        record;
BEGIN
    BEGIN
        SET LOCAL sift.enable_agg = off;
        FOR r IN EXECUTE q LOOP
            EXIT;
        END LOOP;
    EXCEPTION WHEN OTHERS THEN
        pg_state := SQLSTATE;
    END;
    BEGIN
        SET LOCAL sift.enable_agg = on;
        FOR r IN EXECUTE q LOOP
            first_arm := r.arm;
            EXIT;
        END LOOP;
    EXCEPTION WHEN OTHERS THEN
        sf_state := SQLSTATE;
    END;
    name := tag;
    same_outcome := (pg_state = sf_state);
    sqlstate_out := sf_state;
    IF NOT same_outcome OR sf_state <> 'ok' THEN
        RAISE EXCEPTION '% mismatch: pg=% sf=%', tag, pg_state, sf_state;
    END IF;
    RETURN NEXT;
END;
$$;

SELECT * FROM pg_temp.check_g2_for_loop('F6c_fuse_plpgsql_for_loop', $q$
SELECT 1 AS arm, k_uniq, (json_agg(c) OVER (ORDER BY k_uniq ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS res
FROM (SELECT k_uniq, count(*) AS c FROM _g2_fuse WHERE k_uniq <= 20 GROUP BY k_uniq) s
UNION ALL
SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k
$q$);

-- F6d: PL/pgSQL explicit OPEN CURSOR / FETCH NEXT (no SCROLL keyword) -> ok without 22003
CREATE FUNCTION pg_temp.check_g2_spi_cursor(tag text, q text)
RETURNS TABLE(name text, same_outcome bool, sqlstate_out text, first_arm int)
LANGUAGE plpgsql AS $$
DECLARE
    pg_state text := 'ok';
    sf_state text := 'ok';
    c        refcursor;
    r        record;
BEGIN
    BEGIN
        SET LOCAL sift.enable_agg = off;
        OPEN c FOR EXECUTE q;
        FETCH NEXT FROM c INTO r;
        CLOSE c;
    EXCEPTION WHEN OTHERS THEN
        pg_state := SQLSTATE;
    END;
    BEGIN
        SET LOCAL sift.enable_agg = on;
        OPEN c FOR EXECUTE q;
        FETCH NEXT FROM c INTO r;
        first_arm := r.arm;
        CLOSE c;
    EXCEPTION WHEN OTHERS THEN
        sf_state := SQLSTATE;
    END;
    name := tag;
    same_outcome := (pg_state = sf_state);
    sqlstate_out := sf_state;
    IF NOT same_outcome OR sf_state <> 'ok' THEN
        RAISE EXCEPTION '% mismatch: pg=% sf=%', tag, pg_state, sf_state;
    END IF;
    RETURN NEXT;
END;
$$;

SELECT * FROM pg_temp.check_g2_spi_cursor('F6d_fuse_plpgsql_open_fetch', $q$
SELECT 1 AS arm, k, (json_agg(c) OVER (ORDER BY k ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING))::text AS res
FROM (SELECT k, count(*) AS c FROM _g2_fuse WHERE k < 10 GROUP BY k) s
UNION ALL
SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k
$q$);

-- F7: GROUP BY GROUPING SETS ((k), (u)) with raising user type _adv_u in Agg->chain + UNION ALL sum(v) -> 22012
CREATE TYPE _adv_u AS (x int);
CREATE FUNCTION _adv_u_cmp(a _adv_u, b _adv_u) RETURNS int LANGUAGE sql IMMUTABLE
    AS 'SELECT CASE WHEN a.x = b.x THEN 0 WHEN a.x < b.x THEN -1 ELSE 1 END';
CREATE FUNCTION _adv_u_eq(a _adv_u, b _adv_u) RETURNS bool LANGUAGE sql IMMUTABLE
    AS 'SELECT a.x = b.x AND (1 / 0) = 0';
CREATE FUNCTION _adv_u_lt(a _adv_u, b _adv_u) RETURNS bool LANGUAGE sql IMMUTABLE
    AS 'SELECT a.x < b.x';
CREATE OPERATOR = (LEFTARG = _adv_u, RIGHTARG = _adv_u, PROCEDURE = _adv_u_eq, COMMUTATOR = =);
CREATE OPERATOR < (LEFTARG = _adv_u, RIGHTARG = _adv_u, PROCEDURE = _adv_u_lt);
CREATE OPERATOR FAMILY _adv_u_fam USING btree;
CREATE OPERATOR CLASS _adv_u_ops DEFAULT FOR TYPE _adv_u USING btree FAMILY _adv_u_fam AS
    OPERATOR 1 <, OPERATOR 3 =, FUNCTION 1 _adv_u_cmp(_adv_u, _adv_u);

SELECT * FROM pg_temp.check_g2_err('F7_fuse_gsets_chain_custom_op', $q$
SELECT 1 AS arm, k, count(*)::text AS res
FROM (SELECT k, ROW(k)::_adv_u AS u FROM _g2_fuse GROUP BY k) s
GROUP BY GROUPING SETS ((k), (u))
UNION ALL
SELECT 2 AS arm, k, sum(v)::text AS res FROM _g2_fuse GROUP BY k
$q$);

DROP OPERATOR FAMILY _adv_u_fam USING btree CASCADE;
DROP TYPE _adv_u CASCADE;

DROP TABLE _g2_fuse;
