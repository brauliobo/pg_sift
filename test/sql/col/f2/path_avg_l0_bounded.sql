-- Regression test: bounded L0 rows and unrelated col_delta must keep scoped
-- float8 path avg() on Sift Aggregate (col_idx), while out-of-bounds / NaN /
-- Infinity L0 rows must fall back cleanly to PostgreSQL with exact parity.

SET client_min_messages = warning;
LOAD 'pg_sift';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA path_avg_l0_bounded;
SET search_path TO path_avg_l0_bounded, public;

CREATE TABLE mem1 (
    ent_id int NOT NULL,
    grp_id int NOT NULL
);
INSERT INTO mem1 SELECT g, 1 FROM generate_series(1, 10) AS g;
CREATE INDEX mem1_grp_ent_idx ON mem1 (grp_id, ent_id);

CREATE TABLE mem2 (
    ent_id int NOT NULL,
    sub_id int NOT NULL
);
INSERT INTO mem2 SELECT g, 1 FROM generate_series(1, 12) AS g;
CREATE INDEX mem2_sub_ent_idx ON mem2 (sub_id, ent_id);

CREATE TABLE facts (
    id         bigint PRIMARY KEY,
    ent_id     int NOT NULL,
    dt         date NOT NULL,
    flag       int NOT NULL DEFAULT 0,
    deleted_at timestamptz,
    doc        jsonb NOT NULL
);

INSERT INTO facts (id, ent_id, dt, flag, deleted_at, doc)
SELECT g,
       1 + ((g - 1) / 1000),
       DATE '2025-01-01' + ((g % 365)::int),
       0,
       NULL,
       jsonb_build_object('overall', round((5.0 + (g % 6))::numeric, 1))
FROM generate_series(1, 16000) AS g;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, flag, deleted_at, doc)
WITH (key_order = 'ent_id, dt', paths = 'doc.overall float8', preagg = basic);

ANALYZE mem1, mem2, facts;

CREATE FUNCTION pg_temp.check_case(label text, expect_sift boolean)
RETURNS TABLE(case_name text, uses_sift boolean, pg_fallback boolean, parity_ok boolean)
LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
        SELECT avg((f.doc ->> 'overall')::float8) AS avg_v,
               count((f.doc ->> 'overall')::float8) AS cnt_v,
               count(DISTINCT f.ent_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL) AS ent_cnt
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.dt >= DATE '2025-02-01' AND f.dt <= DATE '2025-11-30'
          AND f.ent_id IN (SELECT ent_id FROM mem1 WHERE grp_id = 1)
          AND f.ent_id IN (SELECT ent_id FROM mem2 WHERE sub_id = 1)
    $q$;
    line text;
    plan_txt text := '';
    diffs bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF) ' || q LOOP
        plan_txt := plan_txt || line || E'\n';
    END LOOP;

    case_name := label;
    uses_sift := position('Custom Scan (Sift Aggregate)' IN plan_txt) > 0
                 AND position('Index: col_idx' IN plan_txt) > 0;
    pg_fallback := position('Aggregate Source: PostgreSQL' IN plan_txt) > 0;

    IF expect_sift AND (NOT uses_sift OR pg_fallback) THEN
        RAISE EXCEPTION '%: expected Sift Aggregate (col_idx), got:%', label, E'\n' || plan_txt;
    END IF;
    IF NOT expect_sift AND NOT pg_fallback THEN
        RAISE EXCEPTION '%: expected Aggregate Source: PostgreSQL fallback, got:%', label, E'\n' || plan_txt;
    END IF;

    DROP TABLE IF EXISTS _res_on, _res_off;
    EXECUTE 'CREATE TEMP TABLE _res_on AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _res_off AS ' || q;
    SET LOCAL sift.enable_agg = on;

    SELECT
        (SELECT count(*) FROM (SELECT * FROM _res_on EXCEPT ALL SELECT * FROM _res_off) a) +
        (SELECT count(*) FROM (SELECT * FROM _res_off EXCEPT ALL SELECT * FROM _res_on) b)
    INTO diffs;
    DROP TABLE _res_on, _res_off;

    parity_ok := (diffs = 0);
    RETURN NEXT;
END;
$$;

-- 1. Sealed baseline
SELECT * FROM pg_temp.check_case('sealed_baseline', true);

-- 2. Bounded L0 rows (out-of-scope + in-scope) + unrelated col_delta stay on Sift Aggregate
INSERT INTO facts (id, ent_id, dt, flag, deleted_at, doc)
VALUES (999901, 99, DATE '2025-06-15', 0, NULL, '{"overall": 7.5}'::jsonb),
       (999902, 1,  DATE '2025-06-15', 0, NULL, '{"overall": 8.5}'::jsonb);
UPDATE facts SET flag = 1 WHERE id = 1;
SELECT * FROM pg_temp.check_case('bounded_l0_and_unrelated_col_delta', true);

-- 3. Out-of-bounds float8 (> 2^400) in L0 invalidates cache and falls back cleanly
INSERT INTO facts (id, ent_id, dt, flag, deleted_at, doc)
VALUES (999903, 1, DATE '2025-06-16', 0, NULL, '{"overall": 1e130}'::jsonb);
SELECT * FROM pg_temp.check_case('oob_float8_l0_fallback', false);

-- 4. NaN in L0 falls back cleanly with exact parity
DELETE FROM facts WHERE id = 999903;
REINDEX INDEX col_idx;
SELECT * FROM pg_temp.check_case('reindexed_before_nan', true);
INSERT INTO facts (id, ent_id, dt, flag, deleted_at, doc)
VALUES (999904, 1, DATE '2025-06-16', 0, NULL, '{"overall": "NaN"}'::jsonb);
SELECT * FROM pg_temp.check_case('nan_l0_fallback', false);

-- 5. Infinity in L0 falls back cleanly with exact parity
DELETE FROM facts WHERE id = 999904;
REINDEX INDEX col_idx;
SELECT * FROM pg_temp.check_case('reindexed_before_inf', true);
INSERT INTO facts (id, ent_id, dt, flag, deleted_at, doc)
VALUES (999905, 1, DATE '2025-06-16', 0, NULL, '{"overall": "Infinity"}'::jsonb);
SELECT * FROM pg_temp.check_case('inf_l0_fallback', false);

DROP FUNCTION pg_temp.check_case(text, boolean);
DROP SCHEMA path_avg_l0_bounded CASCADE;
