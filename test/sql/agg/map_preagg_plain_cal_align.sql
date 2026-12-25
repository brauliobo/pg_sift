-- Plain WHERE date bounds on a month-only map preagg must be checked for
-- calendar month alignment before the planner claims full month coverage.
-- Guarded EXPLAIN (SIFT) assertions require PG 18+.

SET sift.test_create_format1 = off;
LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET enable_nestloop = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);

INSERT INTO facts (id, entity_id, src_id, ts, deleted_at, doc)
SELECT
    g,
    ((g - 1) % 40) + 1,
    ((g - 1) % 4) + 1,
    date '2025-01-01' + ((g * 7) % 450),
    NULL,
    jsonb_build_object(
        'm', jsonb_build_object('a', ((g % 10) + 1)::float8, 'b', (((g * 3) % 10) + 1)::float8)
    )
FROM generate_series(1, 4000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.m.* float8',
    preagg = 'off'
);

CREATE INDEX preagg_m_month ON facts USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone), src_id)
WITH (base = facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact', granularity = granule)
WHERE deleted_at IS NULL;

CREATE INDEX preagg_m_day ON facts USING sift_preagg (entity_id, ts, src_id)
WITH (base = facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact', granularity = granule)
WHERE deleted_at IS NULL;

ANALYZE facts;

-- Parity check for mid-month plain WHERE window
CREATE TEMP TABLE _on_mid AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-15' AND f.ts < '2026-02-15'
GROUP BY m.key;

-- Drop preagg_m_day before testing month-only calendar alignment; with both
-- month and day cubes present, 17a3e1728d intentionally pairs them for
-- edge-day stitching.
DROP INDEX preagg_m_day;

-- EXPLAIN (SIFT) check guarded by server_version_num >= 180000
DO $$
DECLARE
    line text;
    mid_month_planned_month boolean := false;
    cal_month_planned_month boolean := false;
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN
            EXPLAIN (SIFT)
            SELECT m.key, avg((m.value #>> '{}')::float8)
            FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
            WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-15' AND f.ts < '2026-02-15'
            GROUP BY m.key
        LOOP
            IF line LIKE '%Derived Index: preagg_m_month%' OR line LIKE '%planned source: preagg_m_month%' THEN
                mid_month_planned_month := true;
            END IF;
        END LOOP;

        FOR line IN
            EXPLAIN (SIFT)
            SELECT m.key, avg((m.value #>> '{}')::float8)
            FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
            WHERE f.deleted_at IS NULL AND f.ts >= '2025-03-01' AND f.ts < '2026-02-01'
            GROUP BY m.key
        LOOP
            IF line LIKE '%Derived Index: preagg_m_month%' OR line LIKE '%planned source: preagg_m_month%' THEN
                cal_month_planned_month := true;
            END IF;
        END LOOP;

        IF mid_month_planned_month THEN
            RAISE EXCEPTION 'mid-month plain WHERE falsely planned preagg_m_month as covering';
        END IF;
        IF NOT cal_month_planned_month THEN
            RAISE EXCEPTION 'calendar-aligned plain WHERE failed to plan preagg_m_month';
        END IF;
    END IF;
END;
$$;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;

CREATE TEMP TABLE _off_mid AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-15' AND f.ts < '2026-02-15'
GROUP BY m.key;

RESET sift.enable_agg;
RESET sift.enable_scan;
RESET sift.enable_col_scan;

SELECT count(*) AS diff_rows
FROM (
    (SELECT * FROM _on_mid EXCEPT ALL SELECT * FROM _off_mid)
    UNION ALL
    (SELECT * FROM _off_mid EXCEPT ALL SELECT * FROM _on_mid)
) d;
