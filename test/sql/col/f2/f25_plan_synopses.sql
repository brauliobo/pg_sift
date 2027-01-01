-- Format 2.5 Plan Synopses (SIFT_F25_COL_SYNOPSIS + SIFT_F25_SCOPE_SYNOPSIS)
-- Verifies O(1) cold/post-flush planning I/O on multi-part sift_col and
-- multi-key sift_scope indexes, exact result parity vs native Postgres, and
-- seamless fallback when synopses are absent on older format versions.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;

-- 1. Multi-part sift_col post-flush cold planning (SIFT_F25_COL_SYNOPSIS)
CREATE TABLE f25_syn_facts (
    id int NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    c1 int NOT NULL,
    c2 int NOT NULL,
    val double precision NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO f25_syn_facts (id, ent_id, dt, c1, c2, val)
SELECT g, 1 + (g % 200), DATE '2026-01-01' + (g % 365), 1 + (g % 8), 1 + (g % 16), (g % 100)::float8
FROM generate_series(1, 2000) g;

CREATE INDEX f25_syn_col_idx ON f25_syn_facts USING sift_col (id, ent_id, dt, c1, c2, val)
WITH (key_order = 'ent_id, dt');

DO $$
DECLARE
    b int;
BEGIN
    FOR b IN 1..12 LOOP
        INSERT INTO f25_syn_facts (id, ent_id, dt, c1, c2, val)
        SELECT b * 10000 + g,
               1 + ((b * 13 + g) % 200),
               DATE '2026-01-01' + ((b * 7 + g) % 365),
               1 + (g % 8),
               1 + (g % 16),
               ((b + g) % 100)::float8
        FROM generate_series(1, 2000) g;
        PERFORM sift.promote('f25_syn_col_idx'::regclass);
    END LOOP;
END $$;

VACUUM ANALYZE f25_syn_facts;

CREATE TEMP TABLE f25_res_sift AS
SELECT c1, count(*) AS n, round(avg(val)::numeric, 6) AS avg_v
FROM f25_syn_facts
WHERE dt >= DATE '2026-03-01' AND dt <= DATE '2026-05-31' AND c2 IN (1, 2, 3)
GROUP BY c1
ORDER BY c1;

SET sift.enable_agg = off;
CREATE TEMP TABLE f25_res_pg AS
SELECT c1, count(*) AS n, round(avg(val)::numeric, 6) AS avg_v
FROM f25_syn_facts
WHERE dt >= DATE '2026-03-01' AND dt <= DATE '2026-05-31' AND c2 IN (1, 2, 3)
GROUP BY c1
ORDER BY c1;
RESET sift.enable_agg;

SELECT
    (SELECT count(*) FROM (SELECT * FROM f25_res_sift EXCEPT ALL SELECT * FROM f25_res_pg) t) = 0 AND
    (SELECT count(*) FROM (SELECT * FROM f25_res_pg EXCEPT ALL SELECT * FROM f25_res_sift) t) = 0
    AS col_parity_ok;

INSERT INTO f25_syn_facts VALUES (999999, 1, DATE '2026-06-01', 1, 1, 50.0);
SELECT sift.promote('f25_syn_col_idx'::regclass) >= 0 AS col_promoted;

-- 2. Multi-key sift_scope cold planning (SIFT_F25_SCOPE_SYNOPSIS)
CREATE TABLE f25_syn_mem (
    ent_id int NOT NULL,
    g_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO f25_syn_mem (ent_id, g_id, deleted_at)
SELECT DISTINCT 1 + ((g * 7 + k * 3) % 800), g, NULL::timestamptz
FROM generate_series(1, 400) g,
     generate_series(1, 12) k;

CREATE UNIQUE INDEX f25_syn_mem_active ON f25_syn_mem (g_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE f25_syn_sfacts (
    id int NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    deleted_at timestamptz,
    c1 int NOT NULL,
    c2 double precision NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO f25_syn_sfacts (id, ent_id, dt, deleted_at, c1, c2)
SELECT g, 1 + (g % 800), DATE '2026-01-01' + (g % 90), NULL, 1 + (g % 6), (10 + (g % 90))::float8
FROM generate_series(1, 24000) g;

VACUUM (FREEZE, ANALYZE) f25_syn_mem, f25_syn_sfacts;

CREATE INDEX f25_syn_scol ON f25_syn_sfacts USING sift_col (id, ent_id, dt, deleted_at, c1, c2)
WITH (key_order = 'ent_id, dt', preagg = 'off')
WHERE deleted_at IS NULL;

CREATE INDEX f25_syn_scope ON f25_syn_sfacts USING sift_scope (ent_id, dt)
WITH (
    base = f25_syn_scol,
    pairs = 'f25_syn_mem(ent_id, g_id) using f25_syn_mem_active',
    dims = 'c1',
    measures = 'c2'
)
WHERE deleted_at IS NULL;

CREATE TEMP TABLE f25_sres_sift AS
SELECT c1, count(*) AS n, round(avg(c2)::numeric, 6) AS avg_v
FROM f25_syn_sfacts
WHERE deleted_at IS NULL
  AND dt >= DATE '2026-01-01' AND dt < DATE '2026-03-01'
  AND ent_id IN (SELECT ent_id FROM f25_syn_mem WHERE deleted_at IS NULL AND g_id = 1)
GROUP BY c1
ORDER BY c1;

SET sift.enable_agg = off;
CREATE TEMP TABLE f25_sres_pg AS
SELECT c1, count(*) AS n, round(avg(c2)::numeric, 6) AS avg_v
FROM f25_syn_sfacts
WHERE deleted_at IS NULL
  AND dt >= DATE '2026-01-01' AND dt < DATE '2026-03-01'
  AND ent_id IN (SELECT ent_id FROM f25_syn_mem WHERE deleted_at IS NULL AND g_id = 1)
GROUP BY c1
ORDER BY c1;
RESET sift.enable_agg;

SELECT
    (SELECT count(*) FROM (SELECT * FROM f25_sres_sift EXCEPT ALL SELECT * FROM f25_sres_pg) t) = 0 AND
    (SELECT count(*) FROM (SELECT * FROM f25_sres_pg EXCEPT ALL SELECT * FROM f25_sres_sift) t) = 0
    AS scope_parity_ok;

-- Fresh session to measure cold/post-flush planning buffer counts
SELECT pg_stat_force_next_flush() AS flushed \gset
SELECT current_database() AS curdb \gset
\connect :curdb
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'f25_syn_col_idx'), 0) AS b_col
FROM pg_statio_user_indexes \gset

DO $$
DECLARE
    line text;
BEGIN
    FOR line IN EXPLAIN (BUFFERS)
        SELECT c1, count(*) AS n, avg(val) AS avg_v
        FROM f25_syn_facts
        WHERE dt >= DATE '2026-03-01' AND dt <= DATE '2026-05-31' AND c2 IN (1, 2, 3)
        GROUP BY c1
        ORDER BY c1
    LOOP
    END LOOP;
END $$;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT
    (COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'f25_syn_col_idx'), 0) - :b_col) <= 4 AS col_plan_io_ok,
    (SELECT count(*) FROM sift.parts('f25_syn_col_idx'::regclass)) >= 4 AS col_multi_part
FROM pg_statio_user_indexes;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'f25_syn_scope'), 0) AS b_scope
FROM pg_statio_user_indexes \gset

DO $$
DECLARE
    line text;
BEGIN
    FOR line IN EXPLAIN (BUFFERS)
        SELECT c1, count(*) AS n, avg(c2) AS avg_v
        FROM f25_syn_sfacts
        WHERE deleted_at IS NULL
          AND dt >= DATE '2026-01-01' AND dt < DATE '2026-03-01'
          AND ent_id IN (SELECT ent_id FROM f25_syn_mem WHERE deleted_at IS NULL AND g_id = 1)
        GROUP BY c1
        ORDER BY c1
    LOOP
    END LOOP;
END $$;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT
    (COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'f25_syn_scope'), 0) - :b_scope) <= 3 AS scope_plan_io_ok,
    (SELECT count(DISTINCT g_id) FROM f25_syn_mem WHERE deleted_at IS NULL) = 400 AS scope_400_keys
FROM pg_statio_user_indexes;

-- 3. Backward-compatibility fallback when synopsis is absent (Format 2.3)
SET sift.format_version = '2.3';
CREATE TABLE f25_syn_legacy (
    id int NOT NULL,
    c1 int NOT NULL,
    val double precision NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO f25_syn_legacy SELECT g, 1 + (g % 5), (g % 50)::float8 FROM generate_series(1, 1000) g;
CREATE INDEX f25_syn_legacy_idx ON f25_syn_legacy USING sift_col (id, c1, val);
VACUUM ANALYZE f25_syn_legacy;
SELECT count(*), sum(c1) FROM f25_syn_legacy WHERE c1 IN (1, 2);
RESET sift.format_version;

DROP TABLE f25_syn_legacy, f25_syn_sfacts, f25_syn_mem, f25_syn_facts CASCADE;
