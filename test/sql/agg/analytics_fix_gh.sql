-- Fix G (sift.json_build_object raise safety + build_object_raises float/numeric/json types)
-- + Fix H (cte_read.c float_agg_ok exemption under where_raises)
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 20;
SET random_page_cost = 80;

CREATE TABLE _gh_clusters (
    entity_id int NOT NULL,
    cluster_id int NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX _gh_clusters_pairs ON _gh_clusters (entity_id, cluster_id) WHERE deleted_at IS NULL;

CREATE TABLE _gh_lmap (
    cat text PRIMARY KEY,
    grp text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO _gh_lmap VALUES ('alpha', 'g1'), ('beta', 'g1'), ('gamma', 'g2');

CREATE TABLE _gh_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL,
    notes jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO _gh_clusters SELECT e, 1, NULL FROM generate_series(1, 10) e;
INSERT INTO _gh_facts
SELECT
    g,
    ((g - 1) / 240) + 1,
    DATE '2025-01-01' + (((g - 1) % 3) * 31) + ((g - 1) % 25),
    NULL,
    CASE WHEN g = 1
         THEN jsonb_build_object('overall', 5.0::float8)
         ELSE jsonb_build_object('overall', ((g % 10) + 1)::float8, 'metric1', ((g % 8) + 2)::float8)
    END,
    jsonb_build_object('items', jsonb_build_array(
        jsonb_build_object('cat', (ARRAY['alpha', 'beta', 'gamma'])[1 + (g % 3)],
                           'pol', (ARRAY['pos', 'neg'])[1 + (g % 2)],
                           'score', ((g % 10) + 1)::float8)
    ))
FROM generate_series(1, 7200) g;

CREATE INDEX _gh_facts_sift ON _gh_facts USING sift_col (
    id, entity_id, event_date, deleted_at, doc, notes
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.* float8, notes.items[]{cat astext, pol astext, score float8}',
    buckets = 'doc.*: [6.0, 8.0]; notes.items[].score: [6.0, 8.0]',
    scope = 'cluster_id: entity_id -> _gh_clusters(entity_id, cluster_id) using _gh_clusters_pairs max_multiplicity(3)'
);
ANALYZE _gh_facts, _gh_clusters, _gh_lmap;

-- Helper asserting PG-vs-Sift parity + Sift Aggregate / CTE Scan / Heap Scan counters
CREATE FUNCTION pg_temp.check_gh(tag text, q text, expect_inlined bool, f2_only bool DEFAULT false)
RETURNS TABLE(name text, parity_ok bool, plan_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
    pg_rows text;
    sf_rows text;
    plan_txt text := '';
    line text;
    sifts int;
    heaps int;
    ctes int;
    is_f1 bool := coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on';
BEGIN
    SET LOCAL sift.enable_agg = off;
    EXECUTE format('SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (%s) t', q) INTO pg_rows;
    SET LOCAL sift.enable_agg = on;
    EXECUTE format('SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (%s) t', q) INTO sf_rows;
    FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        plan_txt := plan_txt || line || E'\n';
    END LOOP;
    sifts := coalesce((SELECT count(*) FROM regexp_matches(plan_txt, 'Sift (Aggregate|Join Filter|Scope Summary)', 'g')), 0);
    heaps := coalesce((SELECT count(*) FROM regexp_matches(plan_txt, '(Seq Scan|Bitmap Heap Scan|Index Scan|Index Only Scan) on _gh_facts', 'g')), 0);
    ctes := coalesce((SELECT count(*) FROM regexp_matches(plan_txt, 'CTE Scan on (base_facts|unpacked)', 'g')), 0);
    name := tag;
    parity_ok := (pg_rows = sf_rows);
    IF is_f1 AND f2_only THEN
        plan_ok := true;
    ELSIF expect_inlined THEN
        plan_ok := (sifts >= 2 AND heaps = 0 AND ctes = 0);
    ELSE
        plan_ok := (ctes >= 1);
    END IF;
    IF NOT parity_ok THEN
        RAISE EXCEPTION '% parity mismatch: pg=% sf=%', tag, pg_rows, sf_rows;
    END IF;
    IF NOT plan_ok THEN
        RAISE EXCEPTION '% plan mismatch: expect_inlined=% sifts=% heaps=% ctes=% plan=%',
            tag, expect_inlined, sifts, heaps, ctes, plan_txt;
    END IF;
    RETURN NEXT;
END;
$$;

-- Helper asserting identical runtime error (or non-error) between PG and Sift
CREATE FUNCTION pg_temp.check_gh_err(tag text, q text)
RETURNS TABLE(name text, same_outcome bool, sqlstate_out text)
LANGUAGE plpgsql AS $$
DECLARE
    pg_state text := 'ok';
    sf_state text := 'ok';
    dummy text;
BEGIN
    BEGIN
        SET LOCAL sift.enable_agg = off;
        EXECUTE format('SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (%s) t', q) INTO dummy;
    EXCEPTION WHEN OTHERS THEN
        pg_state := SQLSTATE;
    END;
    BEGIN
        SET LOCAL sift.enable_agg = on;
        EXECUTE format('SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (%s) t', q) INTO dummy;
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

-- =========================================================================
-- Fix G positive targets: sift.json_build_object & build_object_raises types
-- =========================================================================
SELECT * FROM pg_temp.check_gh('G1_sift_json_build_object_text_int', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 10
      AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
),
unpacked AS (
    SELECT b.entity_id, COALESCE(lm.grp, op.cat) AS grp, op.score
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
    LEFT JOIN _gh_lmap lm ON lm.cat = op.cat
),
main_agg AS (
    SELECT grp, count(*) AS cnt FROM unpacked GROUP BY grp
),
peer_agg AS (
    SELECT grp,
           json_agg(json_build_object('entity_id', entity_id, 'cnt', cnt) ORDER BY entity_id) AS peers
    FROM (SELECT grp, entity_id, count(*) AS cnt FROM unpacked GROUP BY grp, entity_id) s
    GROUP BY grp
)
SELECT m.grp, m.cnt, p.peers::text FROM main_agg m FULL OUTER JOIN peer_agg p ON p.grp = m.grp
ORDER BY m.grp
$q$, true);

SELECT * FROM pg_temp.check_gh('G2_sift_json_build_object_float_numeric_json', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 10
      AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
),
unpacked AS (
    SELECT b.entity_id, COALESCE(lm.grp, op.cat) AS grp, op.score
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
    LEFT JOIN _gh_lmap lm ON lm.cat = op.cat
),
main_agg AS (
    SELECT grp, round(avg(score)::numeric, 4) AS val, count(*) AS cnt FROM unpacked GROUP BY grp
),
peer_agg AS (
    SELECT grp,
           json_agg(json_build_object('entity_id', entity_id, 'val', avg_score, 'wt', 1.25::numeric, 'meta', json_build_object('n', cnt)) ORDER BY entity_id) AS peers
    FROM (SELECT grp, entity_id, avg(score) AS avg_score, count(*) AS cnt FROM unpacked GROUP BY grp, entity_id) s
    GROUP BY grp
)
SELECT m.grp, m.val, m.cnt, p.peers::text FROM main_agg m FULL OUTER JOIN peer_agg p ON p.grp = m.grp
ORDER BY m.grp
$q$, true);

SELECT * FROM pg_temp.check_gh('G3_special_floats_float4_numeric_json_and_jsonb', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 10
      AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
),
unpacked AS (
    SELECT b.entity_id, op.cat, op.score
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
),
main_agg AS (
    SELECT cat, count(*) AS cnt FROM unpacked GROUP BY cat
),
peer_agg AS (
    SELECT cat,
           json_agg(json_build_object(
               'e', entity_id,
               'f4', (cnt::float4 + 'NaN'::float4),
               'f8_nan', 'NaN'::float8,
               'f8_inf', 'Infinity'::float8,
               'num_nan', 'NaN'::numeric,
               'j', '{"x":1}'::json,
               'jb', jsonb_build_object('s', avg_score, 'f4', cnt::float4, 'n', 2.5::numeric)
           ) ORDER BY entity_id) AS peers
    FROM (SELECT cat, entity_id, avg(score) AS avg_score, count(*) AS cnt FROM unpacked GROUP BY cat, entity_id) s
    GROUP BY cat
)
SELECT m.cat, m.cnt, p.peers::text FROM main_agg m FULL OUTER JOIN peer_agg p ON p.cat = m.cat
ORDER BY m.cat
$q$, true);

-- =========================================================================
-- Fix G adversarial negative controls (must stay raising / materialized)
-- =========================================================================
SELECT * FROM pg_temp.check_gh('G_neg1_variadic_array_pg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 5
),
unpacked AS (
    SELECT b.entity_id, op.cat
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text)
)
SELECT u.cat, count(*) AS cnt FROM unpacked u GROUP BY u.cat
UNION ALL
SELECT 'v', count(json_build_object(VARIADIC ARRAY['a', cat])) FROM unpacked
$q$, false);

SELECT * FROM pg_temp.check_gh('G_neg1b_variadic_array_sift', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 5
),
unpacked AS (
    SELECT b.entity_id, op.cat
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text)
)
SELECT u.cat, count(*) AS cnt FROM unpacked u GROUP BY u.cat
UNION ALL
SELECT 'v', count(sift.json_build_object(VARIADIC ARRAY['a', cat])) FROM unpacked
$q$, false);

SELECT * FROM pg_temp.check_gh('G_neg1c_variadic_array_jsonb', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 5
),
unpacked AS (
    SELECT b.entity_id, op.cat
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text)
)
SELECT u.cat, count(*) AS cnt FROM unpacked u GROUP BY u.cat
UNION ALL
SELECT 'v', count(jsonb_build_object(VARIADIC ARRAY['a', cat])) FROM unpacked
$q$, false);

SELECT * FROM pg_temp.check_gh('G_neg2_nonconst_key', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 5
),
unpacked AS (
    SELECT b.entity_id, op.cat
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text)
)
SELECT u.cat, count(*) AS cnt FROM unpacked u GROUP BY u.cat
UNION ALL
SELECT 'v', count(json_build_object(cat, 1)) FROM unpacked
$q$, false);

SELECT * FROM pg_temp.check_gh('G_neg3_odd_args', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 5
),
unpacked AS (
    SELECT b.entity_id, op.cat
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text)
)
SELECT u.cat, count(*) AS cnt FROM unpacked u GROUP BY u.cat
UNION ALL
SELECT 'v', count(json_build_object('a', 1, 'b')) FROM unpacked WHERE cat = '__never__'
$q$, false);

SELECT * FROM pg_temp.check_gh('G_neg4_jsonb_json_val', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 5
),
unpacked AS (
    SELECT b.entity_id, op.cat
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text)
)
SELECT u.cat, count(*) AS cnt FROM unpacked u GROUP BY u.cat
UNION ALL
SELECT 'v', count(jsonb_build_object('a', ('{"x":"' || cat || '"}')::json)) FROM unpacked
$q$, false);

-- Runtime error parity for Fix G negative controls
SELECT * FROM pg_temp.check_gh_err('G_neg_err_odd_args', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes FROM _gh_facts f WHERE f.deleted_at IS NULL AND f.entity_id = 1
),
unpacked AS (
    SELECT b.entity_id, op.cat
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text)
)
SELECT count(json_build_object('a', 1, 'b')) FROM unpacked
$q$);

SELECT * FROM pg_temp.check_gh_err('G_neg_err_null_key', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes FROM _gh_facts f WHERE f.deleted_at IS NULL AND f.entity_id = 1
),
unpacked AS (
    SELECT b.entity_id, NULLIF(op.cat, 'alpha') AS k
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text)
)
SELECT count(json_build_object(k, 1)) FROM unpacked
$q$);

SELECT * FROM pg_temp.check_gh_err('G_neg_err_jsonb_nul_json', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes FROM _gh_facts f WHERE f.deleted_at IS NULL AND f.entity_id = 1
),
unpacked AS (
    SELECT b.entity_id, op.cat
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text)
)
SELECT count(jsonb_build_object('a', '{"x":"\u0000"}'::json)) FROM unpacked
$q$);

-- =========================================================================
-- Fix H positive targets: where_raises CTE + downstream avg(float8) reader
-- =========================================================================
SELECT * FROM pg_temp.check_gh('H1_where_raises_float_avg_neg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 10
      AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
      AND EXISTS (
          SELECT 1 FROM jsonb_to_recordset(f.notes -> 'items') AS op(cat text, pol text, score float8)
          WHERE op.pol = 'neg'
      )
),
agg1 AS (
    SELECT op.cat, round(avg(op.score)::numeric, 4) AS avg_score, count(*) AS cnt
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
    GROUP BY op.cat
),
agg2 AS (
    SELECT '__all__'::text AS cat, round(avg(op.score)::numeric, 4) AS avg_score, count(*) AS cnt
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
)
SELECT cat, avg_score, cnt FROM agg1
UNION ALL
SELECT cat, avg_score, cnt FROM agg2
ORDER BY 1
$q$, true);

SELECT * FROM pg_temp.check_gh('H2_where_raises_float_avg_cat_lmap', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 10
      AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
      AND EXISTS (
          SELECT 1 FROM jsonb_to_recordset(f.notes -> 'items') AS op(cat text, pol text, score float8)
          LEFT JOIN LATERAL (SELECT lm.grp FROM _gh_lmap lm WHERE lm.cat = op.cat LIMIT 1) lm ON true
          WHERE COALESCE(lm.grp, op.cat) = 'g1' AND op.pol = 'pos'
      )
),
agg1 AS (
    SELECT COALESCE(lm.grp, op.cat) AS grp, round(avg(op.score)::numeric, 4) AS avg_score, count(*) AS cnt
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
    LEFT JOIN _gh_lmap lm ON lm.cat = op.cat
    GROUP BY COALESCE(lm.grp, op.cat)
),
agg2 AS (
    SELECT '__all__'::text AS grp, round(avg(op.score)::numeric, 4) AS avg_score, count(*) AS cnt
    FROM base_facts b
    CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
    LEFT JOIN _gh_lmap lm ON lm.cat = op.cat
)
SELECT grp, avg_score, cnt FROM agg1
UNION ALL
SELECT grp, avg_score, cnt FROM agg2
ORDER BY 1
$q$, true, true);

-- =========================================================================
-- Fix H adversarial negative controls
-- =========================================================================
-- 1a. Non-float raising Aggref (json_object_agg) in reader under where_raises must still refuse inlining
SELECT * FROM pg_temp.check_gh('H_neg1a_nonfloat_agg_json_object_agg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 10
      AND EXISTS (
          SELECT 1 FROM jsonb_to_recordset(f.notes -> 'items') AS op(cat text, pol text, score float8)
          WHERE op.pol = 'neg'
      )
)
SELECT op.cat, count(*) AS cnt, NULL::text AS obj
FROM base_facts b
CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
GROUP BY op.cat
UNION ALL
SELECT '__obj__', 0, json_object_agg(op.cat, b.entity_id)::text
FROM base_facts b
CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
WHERE b.id < 0
ORDER BY 1
$q$, false);

-- 1b. Non-safe float agg input (avg(1 / score)) under where_raises must still refuse inlining
SELECT * FROM pg_temp.check_gh('H_neg1b_float_div_in_avg', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 10
      AND EXISTS (
          SELECT 1 FROM jsonb_to_recordset(f.notes -> 'items') AS op(cat text, pol text, score float8)
          WHERE op.pol = 'neg'
      )
)
SELECT op.cat, count(*) AS cnt, avg(op.score) AS avg_v
FROM base_facts b
CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
GROUP BY op.cat
UNION ALL
SELECT '__inv__', 0, avg(1.0::float8 / op.score)
FROM base_facts b
CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
ORDER BY 1
$q$, false);

-- 2. Raising row in CTE WHERE + avg(float8) reader: both PG and Sift raise identically
INSERT INTO _gh_facts VALUES (
    99999, 1, DATE '2025-02-01', NULL,
    '{"overall": 5.0}'::jsonb,
    '{"items": "not_an_array"}'::jsonb
);
ANALYZE _gh_facts;

SELECT * FROM pg_temp.check_gh_err('H_neg2_where_actually_raises', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 10
      AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
      AND EXISTS (
          SELECT 1 FROM jsonb_to_recordset(f.notes -> 'items') AS op(cat text, pol text, score float8)
          WHERE op.pol = 'neg'
      )
)
SELECT op.cat, round(avg(op.score)::numeric, 4) AS avg_score, count(*) AS cnt
FROM base_facts b
CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
GROUP BY op.cat
UNION ALL
SELECT '__all__', round(avg(op.score)::numeric, 4), count(*)
FROM base_facts b
CROSS JOIN LATERAL jsonb_to_recordset(b.notes -> 'items') AS op(cat text, pol text, score float8)
$q$);

-- 3. Conditional readers only (InitPlan false WHERE) with raising row present: materialized & no spurious error
SELECT * FROM pg_temp.check_gh('H_neg3_conditional_reader_only', $q$
WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.notes
    FROM _gh_facts f
    WHERE f.deleted_at IS NULL AND f.entity_id <= 10
      AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
      AND EXISTS (
          SELECT 1 FROM jsonb_to_recordset(f.notes -> 'items') AS op(cat text, pol text, score float8)
          WHERE op.pol = 'neg'
      )
)
SELECT 1 AS arm, count(*) AS cnt FROM base_facts
WHERE (SELECT count(*) FROM _gh_lmap WHERE cat = '__never__') > 0
UNION ALL
SELECT 2 AS arm, count(*) AS cnt FROM base_facts
WHERE (SELECT count(*) FROM _gh_lmap WHERE cat = '__never2__') > 0
ORDER BY 1
$q$, false);

DELETE FROM _gh_facts WHERE id = 99999;

RESET random_page_cost;
RESET seq_page_cost;
DROP TABLE _gh_facts, _gh_clusters, _gh_lmap;
