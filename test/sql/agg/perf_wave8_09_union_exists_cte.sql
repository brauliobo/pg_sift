-- Wave 2A: UNION ALL multi-referenced CTE with nested LATERAL EXISTS over shredded JSONB array.
-- Reproduces the exact FALLBACK_PG pattern where a multi-referenced UNION ALL CTE
-- has an EXISTS (SELECT * FROM LATERAL (... jsonb_to_recordset(...) LEFT JOIN LATERAL (... LIMIT 1)))
-- in each arm's WHERE clause.
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE dim_b (
    id      int4 PRIMARY KEY,
    code    text NOT NULL,
    bucket  text NOT NULL
);

INSERT INTO dim_b VALUES
    (1, 'c0', 'grp_a'),
    (2, 'c1', 'grp_a'),
    (3, 'c2', 'grp_b'),
    (4, 'c3', 'grp_c');

CREATE TEMP TABLE facts (
    id          int4 PRIMARY KEY,
    tenant_id   int4 NOT NULL,
    event_date  date NOT NULL,
    metrics     jsonb NOT NULL,
    items       jsonb NOT NULL,
    value_num   int4 NOT NULL,
    deleted_at  timestamptz
);

INSERT INTO facts
SELECT g,
       (g % 6) + 1,
       DATE '2025-01-01' + (g % 120),
       jsonb_build_object('m1', (g % 10) + 1, 'm2', ((g * 3) % 10) + 1),
       jsonb_build_array(
           jsonb_build_object('code', 'c' || (g % 4), 'lvl3', CASE g % 3 WHEN 0 THEN 'lo' WHEN 1 THEN 'ok' ELSE 'hi' END, 'val', (g % 5) + 1),
           jsonb_build_object('code', 'c' || ((g + 1) % 4), 'lvl3', CASE (g + 1) % 3 WHEN 0 THEN 'lo' WHEN 1 THEN 'ok' ELSE 'hi' END, 'val', ((g + 2) % 5) + 1)
       ),
       (g % 20) + 1,
       CASE WHEN g % 40 = 0 THEN TIMESTAMPTZ '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 2048) g;

CREATE INDEX facts_col ON facts USING sift_col (id, tenant_id, event_date, metrics, items, value_num, deleted_at)
    WITH (paths = 'metrics.* int4, items[].code text, items[].lvl3 text, items[].val int4')
    WHERE deleted_at IS NULL;
ANALYZE dim_b;
ANALYZE facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 9a. UNION ALL multi-referenced CTE with nested LATERAL EXISTS
SELECT pg_temp.check_parity($$
    WITH base AS (
        SELECT 'cur'::text AS period, f.tenant_id, f.value_num, f.metrics, f.items
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.event_date >= DATE '2025-03-01' AND f.event_date <= DATE '2025-04-30'
          AND EXISTS (
              SELECT 1
              FROM LATERAL (
                  SELECT COALESCE(lk.bucket, it.code) AS bucket, it.lvl3
                  FROM LATERAL (
                      SELECT code, lvl3, val
                      FROM jsonb_to_recordset(f.items) AS x(code text, lvl3 text, val int4)
                  ) AS it
                  LEFT JOIN LATERAL (
                      SELECT b.bucket FROM dim_b b WHERE b.code = it.code LIMIT 1
                  ) AS lk ON true
              ) AS mapped
              WHERE mapped.bucket = 'grp_b' AND mapped.lvl3 = 'lo'
          )
        UNION ALL
        SELECT 'prev'::text AS period, f.tenant_id, f.value_num, f.metrics, f.items
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-02-28'
          AND EXISTS (
              SELECT 1
              FROM LATERAL (
                  SELECT COALESCE(lk.bucket, it.code) AS bucket, it.lvl3
                  FROM LATERAL (
                      SELECT code, lvl3, val
                      FROM jsonb_to_recordset(f.items) AS x(code text, lvl3 text, val int4)
                  ) AS it
                  LEFT JOIN LATERAL (
                      SELECT b.bucket FROM dim_b b WHERE b.code = it.code LIMIT 1
                  ) AS lk ON true
              ) AS mapped
              WHERE mapped.bucket = 'grp_b' AND mapped.lvl3 = 'lo'
          )
    ),
    arm_a AS (
        SELECT period, tenant_id, count(*) AS cnt FROM base GROUP BY 1, 2
    ),
    arm_b AS (
        SELECT period, tenant_id, sum(value_num) AS total FROM base GROUP BY 1, 2
    )
    SELECT a.period, a.tenant_id, a.cnt, b.total
    FROM arm_a a
    JOIN arm_b b ON b.period = a.period AND b.tenant_id = a.tenant_id
    ORDER BY 1, 2
$$) AS union_exists_cte_parity;

-- 9b. Plan check: must inline CTE and use Sift Aggregate (zero Seq Scan on facts)
SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       NOT (p ~ '"Node Type": "Seq Scan"[^}]*"Relation Name": "facts"') AS no_seq_scan
FROM (
    SELECT pg_temp.plan_json($$
        WITH base AS (
            SELECT 'cur'::text AS period, f.tenant_id, f.value_num, f.metrics, f.items
            FROM facts f
            WHERE f.deleted_at IS NULL
              AND f.event_date >= DATE '2025-03-01' AND f.event_date <= DATE '2025-04-30'
              AND EXISTS (
                  SELECT 1
                  FROM LATERAL (
                      SELECT COALESCE(lk.bucket, it.code) AS bucket, it.lvl3
                      FROM LATERAL (
                          SELECT code, lvl3, val
                          FROM jsonb_to_recordset(f.items) AS x(code text, lvl3 text, val int4)
                      ) AS it
                      LEFT JOIN LATERAL (
                          SELECT b.bucket FROM dim_b b WHERE b.code = it.code LIMIT 1
                      ) AS lk ON true
                  ) AS mapped
                  WHERE mapped.bucket = 'grp_b' AND mapped.lvl3 = 'lo'
              )
            UNION ALL
            SELECT 'prev'::text AS period, f.tenant_id, f.value_num, f.metrics, f.items
            FROM facts f
            WHERE f.deleted_at IS NULL
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-02-28'
              AND EXISTS (
                  SELECT 1
                  FROM LATERAL (
                      SELECT COALESCE(lk.bucket, it.code) AS bucket, it.lvl3
                      FROM LATERAL (
                          SELECT code, lvl3, val
                          FROM jsonb_to_recordset(f.items) AS x(code text, lvl3 text, val int4)
                      ) AS it
                      LEFT JOIN LATERAL (
                          SELECT b.bucket FROM dim_b b WHERE b.code = it.code LIMIT 1
                      ) AS lk ON true
                  ) AS mapped
                  WHERE mapped.bucket = 'grp_b' AND mapped.lvl3 = 'lo'
              )
        ),
        arm_a AS (
            SELECT period, tenant_id, count(*) AS cnt FROM base GROUP BY 1, 2
        ),
        arm_b AS (
            SELECT period, tenant_id, sum(value_num) AS total FROM base GROUP BY 1, 2
        )
        SELECT a.period, a.tenant_id, a.cnt, b.total
        FROM arm_a a
        JOIN arm_b b ON b.period = a.period AND b.tenant_id = a.tenant_id
    $$) AS p
) q;
