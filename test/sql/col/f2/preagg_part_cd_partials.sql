CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_part_cd_partials (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    val int NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);

INSERT INTO facts_part_cd_partials
SELECT i, i % 5, (i % 100) + 1
FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) facts_part_cd_partials;

CREATE INDEX idx_part_cd_partials ON facts_part_cd_partials USING sift_preagg (k1)
    WITH (granularity = 'part', measures = 'sum(val)', refresh = 'manual');

-- Update rows in granule 0 -> writes col_delta on the base part, then refresh preagg.
UPDATE facts_part_cd_partials SET val = 60 WHERE id <= 500 AND val = 50;
SELECT busy, status FROM sift.maintain('idx_part_cd_partials');

-- After maintain, all 3 granules must be answered from stored aggregates with exact parity.
DO $$
DECLARE
    plan_txt text := '';
    diff_cnt bigint;
    r record;
BEGIN
    FOR r IN EXPLAIN (ANALYZE, VERBOSE)
        SELECT k1, count(*), sum(val) FROM facts_part_cd_partials GROUP BY 1 ORDER BY 1
    LOOP
        plan_txt := plan_txt || r."QUERY PLAN" || E'\n';
    END LOOP;

    IF plan_txt ~ 'fallback reason: record_uncovered' THEN
        RAISE EXCEPTION 'unexpected record_uncovered fallback:%s', E'\n' || plan_txt;
    END IF;
    IF plan_txt !~ '3 answered from stored aggregates' THEN
        RAISE EXCEPTION 'expected 3 answered from stored aggregates:%s', E'\n' || plan_txt;
    END IF;

    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT k1, count(*) AS cnt, sum(val) AS sv FROM facts_part_cd_partials GROUP BY 1;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT k1, count(*) AS cnt, sum(val) AS sv FROM facts_part_cd_partials GROUP BY 1;
    RESET sift.enable_agg;
    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)
    ) d;
    DROP TABLE _on, _off;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch after maintain: % rows', diff_cnt;
    END IF;
    RAISE NOTICE 'after_maintain: all_granules_stored_parity_ok';
END $$;

-- Update granule 0 again without maintain -> only the touched granule falls back as residual.
UPDATE facts_part_cd_partials SET val = 70 WHERE id <= 500 AND val = 51;

DO $$
DECLARE
    plan_txt text := '';
    diff_cnt bigint;
    r record;
BEGIN
    FOR r IN EXPLAIN (ANALYZE, VERBOSE)
        SELECT k1, count(*), sum(val) FROM facts_part_cd_partials GROUP BY 1 ORDER BY 1
    LOOP
        plan_txt := plan_txt || r."QUERY PLAN" || E'\n';
    END LOOP;

    IF plan_txt !~ '2 answered from stored aggregates' THEN
        RAISE EXCEPTION 'expected 2 answered from stored aggregates:%s', E'\n' || plan_txt;
    END IF;
    IF plan_txt !~ '1 residual granule' THEN
        RAISE EXCEPTION 'expected 1 residual granule:%s', E'\n' || plan_txt;
    END IF;

    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT k1, count(*) AS cnt, sum(val) AS sv FROM facts_part_cd_partials GROUP BY 1;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT k1, count(*) AS cnt, sum(val) AS sv FROM facts_part_cd_partials GROUP BY 1;
    RESET sift.enable_agg;
    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)
    ) d;
    DROP TABLE _on, _off;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch after second update: % rows', diff_cnt;
    END IF;
    RAISE NOTICE 'after_second_update: untouched_granules_stored_parity_ok';
END $$;

DROP TABLE facts_part_cd_partials CASCADE;
DROP EXTENSION pg_sift;
