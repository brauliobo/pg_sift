-- Multi-month mid-month windows combine preagg_month (interior full months)
-- with preagg_day (boundary days) on the single-stage map engine.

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
    ((g - 1) % 60) + 1,
    ((g - 1) % 4) + 1,
    date '2025-01-01' + ((g * 7) % 450),
    NULL,
    jsonb_build_object(
        'm', jsonb_build_object('a', ((g % 10) + 1)::float8, 'b', (((g * 3) % 10) + 1)::float8)
    )
FROM generate_series(1, 8000) g;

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

CREATE TEMP TABLE _metrics (
    case_name text,
    month_scans bigint,
    day_scans bigint
);

-- 1. Single-stage map mid-month window (avg, count(DISTINCT id), count(DISTINCT entity_id), buckets)
CREATE TEMP TABLE _map_mid_on AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-15' AND f.ts <= '2026-02-14'
GROUP BY m.key;

SELECT pg_stat_force_next_flush();
INSERT INTO _metrics
SELECT 'map/mid-12m',
       pg_stat_get_numscans('preagg_m_month'::regclass),
       pg_stat_get_numscans('preagg_m_day'::regclass);

-- Edge cases: whole months, inside one month, first-day boundary, last-day boundary
CREATE TEMP TABLE _map_whole_on AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-03-01' AND f.ts <= '2026-02-28'
GROUP BY m.key;

CREATE TEMP TABLE _map_1m_on AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-10' AND f.ts <= '2025-02-20'
GROUP BY m.key;

CREATE TEMP TABLE _map_first_on AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-03-01' AND f.ts <= '2026-02-14'
GROUP BY m.key;

CREATE TEMP TABLE _map_last_on AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-15' AND f.ts <= '2026-01-31'
GROUP BY m.key;

-- Parity reference with sift off
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;

CREATE TEMP TABLE _map_mid_off AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-15' AND f.ts <= '2026-02-14'
GROUP BY m.key;

CREATE TEMP TABLE _map_whole_off AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-03-01' AND f.ts <= '2026-02-28'
GROUP BY m.key;

CREATE TEMP TABLE _map_1m_off AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-10' AND f.ts <= '2025-02-20'
GROUP BY m.key;

CREATE TEMP TABLE _map_first_off AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-03-01' AND f.ts <= '2026-02-14'
GROUP BY m.key;

CREATE TEMP TABLE _map_last_off AS
SELECT m.key,
       round(avg((m.value #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(distinct f.id) AS nf,
       count(distinct f.entity_id) AS ne,
       count(distinct f.id) FILTER (WHERE (m.value #>> '{}')::float8 >= 8.0) AS hi_nf
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS m(key, value)
WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-15' AND f.ts <= '2026-01-31'
GROUP BY m.key;

RESET sift.enable_agg;
RESET sift.enable_scan;
RESET sift.enable_col_scan;

SELECT
    (SELECT count(*) FROM ((SELECT * FROM _map_mid_on EXCEPT ALL SELECT * FROM _map_mid_off) UNION ALL (SELECT * FROM _map_mid_off EXCEPT ALL SELECT * FROM _map_mid_on)) d) AS d_map_mid,
    (SELECT count(*) FROM ((SELECT * FROM _map_whole_on EXCEPT ALL SELECT * FROM _map_whole_off) UNION ALL (SELECT * FROM _map_whole_off EXCEPT ALL SELECT * FROM _map_whole_on)) d) AS d_map_whole,
    (SELECT count(*) FROM ((SELECT * FROM _map_1m_on EXCEPT ALL SELECT * FROM _map_1m_off) UNION ALL (SELECT * FROM _map_1m_off EXCEPT ALL SELECT * FROM _map_1m_on)) d) AS d_map_1m,
    (SELECT count(*) FROM ((SELECT * FROM _map_first_on EXCEPT ALL SELECT * FROM _map_first_off) UNION ALL (SELECT * FROM _map_first_off EXCEPT ALL SELECT * FROM _map_first_on)) d) AS d_map_first,
    (SELECT count(*) FROM ((SELECT * FROM _map_last_on EXCEPT ALL SELECT * FROM _map_last_off) UNION ALL (SELECT * FROM _map_last_off EXCEPT ALL SELECT * FROM _map_last_on)) d) AS d_map_last;

SELECT case_name, (month_scans >= 1) AS used_month, (day_scans >= 1) AS used_day
FROM _metrics
ORDER BY case_name;
