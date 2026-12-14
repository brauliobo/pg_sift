-- Capability #7: Parallel Sift Two-Level Aggregate partitioned by entity key.
-- Verifies parallel two-level unnest streaming achieves 100% parity against
-- serial Sift and native PostgreSQL.
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE facts (
    id          int4 PRIMARY KEY,
    tenant_id   int4 NOT NULL,
    event_date  date NOT NULL,
    items       jsonb NOT NULL,
    deleted_at  timestamptz
);

INSERT INTO facts
SELECT g,
       (g % 32) + 1,
       DATE '2025-01-01' + (g % 90),
       jsonb_build_array(
           jsonb_build_object('code', 'c' || (g % 6), 'val', ((g * 7) % 10) + 1),
           jsonb_build_object('code', 'c' || ((g + 2) % 6), 'val', ((g * 3) % 10) + 1)
       ),
       NULL
FROM generate_series(1, 4096) g;

CREATE INDEX facts_col ON facts USING sift_col (id, tenant_id, event_date, items)
    WITH (paths = 'items[].code text, items[].val int4')
    WHERE deleted_at IS NULL;
ANALYZE facts;

CREATE OR REPLACE FUNCTION pg_temp.check_par_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d1 int;
    d2 int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'SET LOCAL sift.parallel_scan = on';
    EXECUTE 'CREATE TEMP TABLE _par ON COMMIT DROP AS ' || q;

    EXECUTE 'SET LOCAL sift.parallel_scan = off';
    EXECUTE 'CREATE TEMP TABLE _ser ON COMMIT DROP AS ' || q;

    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _pg ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO d1 FROM (
        (SELECT * FROM _par EXCEPT ALL SELECT * FROM _pg)
        UNION ALL
        (SELECT * FROM _pg EXCEPT ALL SELECT * FROM _par)
    ) x;
    SELECT count(*) INTO d2 FROM (
        (SELECT * FROM _par EXCEPT ALL SELECT * FROM _ser)
        UNION ALL
        (SELECT * FROM _ser EXCEPT ALL SELECT * FROM _par)
    ) x;
    RETURN CASE WHEN d1 = 0 AND d2 = 0 THEN 'OK' ELSE 'DIFF(' || d1 || ',' || d2 || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'SET LOCAL sift.parallel_scan = on';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 7a. Two-level per-fact -> per-group aggregate over JSONB array
SELECT pg_temp.check_par_parity($$
    WITH per_fact AS (
        SELECT f.id,
               date_trunc('month', f.event_date)::date AS m,
               it.code,
               avg(it.val::float8) AS fact_avg,
               count(*) AS fact_cnt
        FROM facts f,
             LATERAL jsonb_to_recordset(f.items) AS it(code text, val int4)
        WHERE f.deleted_at IS NULL AND it.val IS NOT NULL
        GROUP BY f.id, date_trunc('month', f.event_date)::date, it.code
    )
    SELECT m, code, count(*) AS facts_n, round(avg(fact_avg)::numeric, 6) AS avg_score, sum(fact_cnt) AS elem_cnt
    FROM per_fact
    GROUP BY m, code
    ORDER BY m, code
$$) AS par_two_level_parity;

-- 7b. Plan check: uses Sift Two-Level Aggregate
SELECT (p ~ 'Sift Two-Level Aggregate') AS uses_two_level
FROM (
    SELECT pg_temp.plan_json($$
        WITH per_fact AS (
            SELECT f.id,
                   date_trunc('month', f.event_date)::date AS m,
                   it.code,
                   avg(it.val::float8) AS fact_avg
            FROM facts f,
                 LATERAL jsonb_to_recordset(f.items) AS it(code text, val int4)
            WHERE f.deleted_at IS NULL AND it.val IS NOT NULL
            GROUP BY f.id, date_trunc('month', f.event_date)::date, it.code
        )
        SELECT m, code, count(*), avg(fact_avg)
        FROM per_fact
        GROUP BY m, code
    $$) AS p
) q;
