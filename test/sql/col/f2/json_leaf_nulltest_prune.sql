-- Shredded JSONB path IS NOT NULL / IS NULL zone-map pruning in Sift Aggregate.
-- Covers missing keys, JSON null values, and EXCEPT ALL parity.

\set ON_ERROR_STOP on
CREATE SCHEMA json_leaf_nulltest_prune;
SET search_path TO json_leaf_nulltest_prune, public;

CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    ent_id int NOT NULL,
    doc jsonb NOT NULL
);

-- 8 granules (65,536 rows), clustered by ent_id:
--   granule 0 (ent_id = 1): key 'k1' has string values
--   granule 1 (ent_id = 2): key 'k1' has JSON null (doc->>'k1' is SQL NULL)
--   granules 2..7 (ent_id = 3..8): key 'k1' is absent (doc->>'k1' is SQL NULL)
INSERT INTO facts (ent_id, doc)
SELECT ((g - 1) / 8192) + 1,
       CASE
           WHEN g <= 8192 THEN jsonb_build_object('k1', 'v' || (g % 5), 'k2', g)
           WHEN g <= 16384 THEN jsonb_build_object('k1', NULL::text, 'k2', g)
           ELSE jsonb_build_object('k2', g)
       END
-- span multiple 8192-row granules so null-test pruning skips non-matching ones
FROM generate_series(1, 65536) g;

CREATE INDEX idx_facts_col ON facts USING sift_col (ent_id, doc)
    WITH (paths = 'doc.k1 text, doc.k2 int8');
ANALYZE facts;

-- 1. Correctness parity: IS NOT NULL and IS NULL vs sift.enable_agg = off.
DO $$
DECLARE
    diff_cnt int;
BEGIN
    CREATE TEMP TABLE res_nn_sift ON COMMIT DROP AS
    SELECT ent_id, count(*) AS cnt FROM facts WHERE doc->>'k1' IS NOT NULL GROUP BY ent_id;
    CREATE TEMP TABLE res_null_sift ON COMMIT DROP AS
    SELECT ent_id, count(*) AS cnt FROM facts WHERE doc->>'k1' IS NULL GROUP BY ent_id;

    PERFORM set_config('sift.enable_agg', 'off', true);

    CREATE TEMP TABLE res_nn_ref ON COMMIT DROP AS
    SELECT ent_id, count(*) AS cnt FROM facts WHERE doc->>'k1' IS NOT NULL GROUP BY ent_id;
    CREATE TEMP TABLE res_null_ref ON COMMIT DROP AS
    SELECT ent_id, count(*) AS cnt FROM facts WHERE doc->>'k1' IS NULL GROUP BY ent_id;

    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_nn_sift EXCEPT ALL SELECT * FROM res_nn_ref)
        UNION ALL
        (SELECT * FROM res_nn_ref EXCEPT ALL SELECT * FROM res_nn_sift)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'IS NOT NULL parity mismatch: % rows', diff_cnt;
    END IF;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_null_sift EXCEPT ALL SELECT * FROM res_null_ref)
        UNION ALL
        (SELECT * FROM res_null_ref EXCEPT ALL SELECT * FROM res_null_sift)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'IS NULL parity mismatch: % rows', diff_cnt;
    END IF;
END $$;

-- 2. Structural zone-map pruning assertions:
--    doc->>'k1' IS NOT NULL prunes granules 1..7 (JSON null + absent) -> >= 6 pruned
--    doc->>'k1' IS NULL prunes granule 0 (all non-null) -> >= 1 pruned
DO $$
DECLARE
    plan_nn   text := '';
    plan_null text := '';
    rec       record;
    nn_pruned   int;
    null_pruned int;
BEGIN
    FOR rec IN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT ent_id, count(*) FROM facts WHERE doc->>''k1'' IS NOT NULL GROUP BY ent_id'
    LOOP
        plan_nn := plan_nn || rec."QUERY PLAN" || E'\n';
    END LOOP;

    FOR rec IN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT ent_id, count(*) FROM facts WHERE doc->>''k1'' IS NULL GROUP BY ent_id'
    LOOP
        plan_null := plan_null || rec."QUERY PLAN" || E'\n';
    END LOOP;

    IF plan_nn !~ 'Custom Scan \(Sift Aggregate\)' THEN
        RAISE EXCEPTION 'Expected Sift Aggregate for IS NOT NULL, got:%', E'\n' || plan_nn;
    END IF;
    IF plan_null !~ 'Custom Scan \(Sift Aggregate\)' THEN
        RAISE EXCEPTION 'Expected Sift Aggregate for IS NULL, got:%', E'\n' || plan_null;
    END IF;

    nn_pruned   := COALESCE((regexp_match(plan_nn,   '([0-9]+) pruned by zone map'))[1]::int, -1);
    null_pruned := COALESCE((regexp_match(plan_null, '([0-9]+) pruned by zone map'))[1]::int, -1);

    IF nn_pruned < 6 THEN
        RAISE EXCEPTION 'doc->>''k1'' IS NOT NULL expected >= 6 pruned by zone map, got %', nn_pruned;
    END IF;
    IF null_pruned < 1 THEN
        RAISE EXCEPTION 'doc->>''k1'' IS NULL expected >= 1 pruned by zone map, got %', null_pruned;
    END IF;
END $$;

DROP SCHEMA json_leaf_nulltest_prune CASCADE;
