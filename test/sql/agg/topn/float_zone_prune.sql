\set ON_ERROR_STOP on

DROP SCHEMA IF EXISTS topn_float_zone_prune CASCADE;
CREATE SCHEMA topn_float_zone_prune;
SET search_path TO topn_float_zone_prune, public;

CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    ent_id int NOT NULL,
    ival bigint NOT NULL,
    f8 float8 NOT NULL,
    f4 float4 NOT NULL
);

INSERT INTO facts (ent_id, ival, f8, f4)
SELECT (g / 8192) + 1,
       (g - 32768) * 10,
       CASE
           WHEN g = 32768 THEN '-0.0'::float8
           WHEN g = 32769 THEN '0.0'::float8
           ELSE ((g - 32768) * 10)::float8 + 0.5
       END,
       CASE
           WHEN g = 32768 THEN '-0.0'::float4
           WHEN g = 32769 THEN '0.0'::float4
           ELSE ((g - 32768) * 10)::float4 + 0.5
       END
-- span multiple 8192-row granules so zone pruning skips non-matching ones
FROM generate_series(1, 65536) g;

CREATE INDEX idx_facts_col ON facts USING sift_col (ent_id, ival, f8, f4);
ANALYZE facts;

DO $$
DECLARE
    q text;
    queries text[] := ARRAY[
        'SELECT id, f8 FROM facts ORDER BY f8 DESC LIMIT 10',
        'SELECT id, f8 FROM facts ORDER BY f8 ASC LIMIT 10',
        'SELECT id, f4 FROM facts ORDER BY f4 DESC LIMIT 10',
        'SELECT id, f4 FROM facts ORDER BY f4 ASC LIMIT 10'
    ];
    plan_txt text;
    rec record;
    scanned int;
    pruned int;
    diff_cnt int;
BEGIN
    FOREACH q IN ARRAY queries LOOP
        plan_txt := '';
        FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q LOOP
            plan_txt := plan_txt || rec."QUERY PLAN" || E'\n';
        END LOOP;

        IF plan_txt ~ 'Custom Scan \(Sift Top-N\)' THEN
            scanned := COALESCE((regexp_match(plan_txt, 'Granules Scanned: ([0-9]+)'))[1]::int, -1);
            pruned  := COALESCE((regexp_match(plan_txt, 'Granules Pruned: ([0-9]+)'))[1]::int, -1);

            IF scanned > 1 OR pruned < 7 THEN
                RAISE EXCEPTION 'Expected scanned<=1 pruned>=7 for %, got scanned=% pruned=%', q, scanned, pruned;
            END IF;
        END IF;

        EXECUTE 'CREATE TEMP TABLE res_sift ON COMMIT DROP AS ' || q;
        PERFORM set_config('sift.enable_agg', 'off', true);
        EXECUTE 'CREATE TEMP TABLE res_ref ON COMMIT DROP AS ' || q;
        PERFORM set_config('sift.enable_agg', 'on', true);

        SELECT count(*) INTO diff_cnt FROM (
            (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_ref)
            UNION ALL
            (SELECT * FROM res_ref EXCEPT ALL SELECT * FROM res_sift)
        ) d;

        DROP TABLE res_sift;
        DROP TABLE res_ref;

        IF diff_cnt <> 0 THEN
            RAISE EXCEPTION 'Parity failure for %: % diff rows', q, diff_cnt;
        END IF;
    END LOOP;
END $$;

-- NaN handling: NaN sorts above +Infinity in PostgreSQL.
INSERT INTO facts (ent_id, ival, f8, f4)
VALUES (100, 999999, 'NaN'::float8, 'NaN'::float4);
ANALYZE facts;

DO $$
DECLARE
    q text;
    queries text[] := ARRAY[
        'SELECT id, f8 FROM facts ORDER BY f8 DESC LIMIT 10',
        'SELECT id, f8 FROM facts ORDER BY f8 ASC LIMIT 10',
        'SELECT id, f4 FROM facts ORDER BY f4 DESC LIMIT 10',
        'SELECT id, f4 FROM facts ORDER BY f4 ASC LIMIT 10'
    ];
    diff_cnt int;
BEGIN
    FOREACH q IN ARRAY queries LOOP
        EXECUTE 'CREATE TEMP TABLE res_sift ON COMMIT DROP AS ' || q;
        PERFORM set_config('sift.enable_agg', 'off', true);
        EXECUTE 'CREATE TEMP TABLE res_ref ON COMMIT DROP AS ' || q;
        PERFORM set_config('sift.enable_agg', 'on', true);

        SELECT count(*) INTO diff_cnt FROM (
            (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_ref)
            UNION ALL
            (SELECT * FROM res_ref EXCEPT ALL SELECT * FROM res_sift)
        ) d;

        DROP TABLE res_sift;
        DROP TABLE res_ref;

        IF diff_cnt <> 0 THEN
            RAISE EXCEPTION 'NaN parity failure for %: % diff rows', q, diff_cnt;
        END IF;
    END LOOP;
END $$;

SELECT 'ok' AS status;

DROP SCHEMA topn_float_zone_prune CASCADE;
