-- Capability #3: Single-pass multi-expansion scan (cross-arm fusion).
-- Sibling branches scanning the same sift_col index + predicate (map jsonb_each
-- and array jsonb_to_recordset) fuse into one shared scan with 100% parity.
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE facts (
    id          int4 NOT NULL,
    tenant_id   int4 NOT NULL,
    event_date  date NOT NULL,
    metrics     jsonb NOT NULL,
    items       jsonb NOT NULL,
    deleted_at  timestamptz
);

INSERT INTO facts
SELECT g,
       (g % 6) + 1,
       DATE '2025-01-01' + (g % 60),
       jsonb_build_object('m1', (g % 10) + 1, 'm2', ((g * 3) % 10) + 1),
       jsonb_build_array(
           jsonb_build_object('code', 'c' || (g % 4), 'val', (g % 5) + 1),
           jsonb_build_object('code', 'c' || ((g + 1) % 4), 'val', ((g + 2) % 5) + 1)
       ),
       CASE WHEN g % 30 = 0 THEN TIMESTAMPTZ '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 2048) g;

CREATE INDEX facts_col ON facts USING sift_col (tenant_id, event_date, metrics, items)
    WITH (paths = 'metrics.* int4, items[].code text, items[].val int4')
    WHERE deleted_at IS NULL;
ANALYZE facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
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
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 3a. Sibling map-expansion and array-recordset arms over the same base predicate
SELECT pg_temp.check_parity($$
    WITH base AS (
        SELECT tenant_id, metrics, items
        FROM facts
        WHERE deleted_at IS NULL AND event_date >= DATE '2025-01-10' AND event_date <= DATE '2025-02-20'
    ),
    map_arm AS (
        SELECT tenant_id, kv.key AS label, count(*) AS cnt, sum(kv.value::int4) AS total
        FROM base, LATERAL jsonb_each_text(base.metrics) AS kv(key, value)
        GROUP BY 1, 2
    ),
    arr_arm AS (
        SELECT tenant_id, it.code AS label, count(*) AS cnt, sum(it.val) AS total
        FROM base, LATERAL jsonb_to_recordset(base.items) AS it(code text, val int4)
        GROUP BY 1, 2
    )
    SELECT 'map' AS arm, tenant_id, label, cnt, total FROM map_arm
    UNION ALL
    SELECT 'arr' AS arm, tenant_id, label, cnt, total FROM arr_arm
    ORDER BY 1, 2, 3
$$) AS multi_expansion_parity;

-- 3b. Plan check: both arms use Sift Aggregate and fuse into one shared scan
SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       (p ~ 'Fused|Shared Scan') AS fused_scan,
       NOT (p ~ '"Node Type": "Seq Scan"[^}]*"Relation Name": "facts"') AS no_seq_scan
FROM (
    SELECT pg_temp.plan_json($$
        WITH base AS (
            SELECT tenant_id, metrics, items
            FROM facts
            WHERE deleted_at IS NULL AND event_date >= DATE '2025-01-10' AND event_date <= DATE '2025-02-20'
        ),
        map_arm AS (
            SELECT tenant_id, kv.key AS label, count(*) AS cnt, sum(kv.value::int4) AS total
            FROM base, LATERAL jsonb_each_text(base.metrics) AS kv(key, value)
            GROUP BY 1, 2
        ),
        arr_arm AS (
            SELECT tenant_id, it.code AS label, count(*) AS cnt, sum(it.val) AS total
            FROM base, LATERAL jsonb_to_recordset(base.items) AS it(code text, val int4)
            GROUP BY 1, 2
        )
        SELECT 'map' AS arm, tenant_id, label, cnt, total FROM map_arm
        UNION ALL
        SELECT 'arr' AS arm, tenant_id, label, cnt, total FROM arr_arm
    $$) AS p
) q;
