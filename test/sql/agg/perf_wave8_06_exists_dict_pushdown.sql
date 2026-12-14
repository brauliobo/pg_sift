-- Capability #6: Dictionary-code semi-join & EXISTS pushdown (including inside
-- multi-referenced CTEs that previously refused inlining and fell back to Seq Scan).
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE dim_b (
    code    text PRIMARY KEY,
    bucket  text NOT NULL
);

INSERT INTO dim_b VALUES
    ('c0', 'grp_a'),
    ('c1', 'grp_a'),
    ('c2', 'grp_b'),
    ('c3', 'grp_c');

CREATE TEMP TABLE facts (
    id          int4 NOT NULL,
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
       DATE '2025-01-01' + (g % 60),
       jsonb_build_object('m1', (g % 10) + 1, 'm2', ((g * 3) % 10) + 1),
       jsonb_build_array(
           jsonb_build_object('code', 'c' || (g % 4), 'lvl3', CASE g % 3 WHEN 0 THEN 'lo' WHEN 1 THEN 'ok' ELSE 'hi' END, 'val', (g % 5) + 1),
           jsonb_build_object('code', 'c' || ((g + 1) % 4), 'lvl3', CASE (g + 1) % 3 WHEN 0 THEN 'lo' WHEN 1 THEN 'ok' ELSE 'hi' END, 'val', ((g + 2) % 5) + 1)
       ),
       (g % 20) + 1,
       CASE WHEN g % 40 = 0 THEN TIMESTAMPTZ '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 2048) g;

CREATE INDEX facts_col ON facts USING sift_col (tenant_id, event_date, metrics, items, value_num)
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
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 6a. Direct EXISTS over shredded JSONB array with dict-encoded code + lvl3
SELECT pg_temp.check_parity($$
    SELECT tenant_id, count(*), sum(value_num)
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND EXISTS (
          SELECT 1
          FROM jsonb_to_recordset(f.items) AS it(code text, lvl3 text, val int4)
          WHERE it.code = 'c2' AND it.lvl3 = 'lo'
      )
    GROUP BY 1
    ORDER BY 1
$$) AS direct_exists_parity;

-- 6b. EXISTS with lookup join inside a MULTI-REFERENCED CTE (the exact fallback pattern)
SELECT pg_temp.check_parity($$
    WITH filtered AS (
        SELECT f.tenant_id, f.value_num, f.metrics, f.items
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND EXISTS (
              SELECT 1
              FROM jsonb_to_recordset(f.items) AS it(code text, lvl3 text, val int4)
              LEFT JOIN dim_b d ON d.code = it.code
              WHERE COALESCE(d.bucket, it.code) = 'grp_b' AND it.lvl3 = 'lo'
          )
    ),
    arm_a AS (
        SELECT tenant_id, count(*) AS cnt, sum(value_num) AS total
        FROM filtered
        GROUP BY 1
    ),
    arm_b AS (
        SELECT tenant_id, kv.key AS mkey, sum(kv.value::int4) AS msum
        FROM filtered, LATERAL jsonb_each_text(filtered.metrics) AS kv(key, value)
        GROUP BY 1, 2
    )
    SELECT a.tenant_id, a.cnt, a.total, b.mkey, b.msum
    FROM arm_a a
    JOIN arm_b b ON b.tenant_id = a.tenant_id
    ORDER BY 1, 4
$$) AS multiref_cte_exists_parity;

-- 6c. Plan check: multi-referenced CTE with EXISTS must push into Sift Aggregate (no Seq Scan)
SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       NOT (p ~ '"Node Type": "Seq Scan"[^}]*"Relation Name": "facts"') AS no_seq_scan
FROM (
    SELECT pg_temp.plan_json($$
        WITH filtered AS (
            SELECT f.tenant_id, f.value_num, f.metrics, f.items
            FROM facts f
            WHERE f.deleted_at IS NULL
              AND EXISTS (
                  SELECT 1
                  FROM jsonb_to_recordset(f.items) AS it(code text, lvl3 text, val int4)
                  LEFT JOIN dim_b d ON d.code = it.code
                  WHERE COALESCE(d.bucket, it.code) = 'grp_b' AND it.lvl3 = 'lo'
              )
        ),
        arm_a AS (
            SELECT tenant_id, count(*) AS cnt FROM filtered GROUP BY 1
        ),
        arm_b AS (
            SELECT tenant_id, sum(value_num) AS total FROM filtered GROUP BY 1
        )
        SELECT a.tenant_id, a.cnt, b.total FROM arm_a a JOIN arm_b b ON b.tenant_id = a.tenant_id
    $$) AS p
) q;
