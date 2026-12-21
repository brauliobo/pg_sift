-- Building a sift_scope index under tight maintenance_work_mem (1MB) keeps
-- temp-file write amplification bounded (<= 8x output size) and preserves
-- exact query parity with sift disabled.
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE facts (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    d1 int NOT NULL,
    d2 int NOT NULL,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE mem1 (
    entity_id int NOT NULL,
    scope_a int NOT NULL
);
CREATE INDEX mem1_pairs ON mem1 (entity_id, scope_a);

INSERT INTO mem1
SELECT e, ((e + k * 7) % 40) + 1
FROM generate_series(1, 200) e
CROSS JOIN generate_series(1, 4) k;

INSERT INTO facts
SELECT g,
       (g % 200) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 12,
       g % 8,
       jsonb_build_object(
           'm', jsonb_build_object(
               'k1', (g % 10)::float8,
               'k2', ((g + 3) % 10)::float8,
               'k3', ((g + 5) % 10)::float8,
               'k4', ((g + 7) % 10)::float8
           )
       )
FROM generate_series(1, 50000) g;

VACUUM facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, d1, d2, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8');

-- Pre-create the membership journal via a baseline build so temp_bytes measures scope build only.
SET maintenance_work_mem = '64MB';
CREATE INDEX scope_a_base ON facts USING sift_scope (entity_id, ts)
    WITH (base = facts_col, pairs = 'mem1(entity_id, scope_a) using mem1_pairs', dims = 'd1, d2', measures = 'doc.m.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT temp_bytes AS tb0
FROM pg_stat_database WHERE datname = current_database() \gset

SET maintenance_work_mem = '1MB';
CREATE INDEX scope_a_1m ON facts USING sift_scope (entity_id, ts)
    WITH (base = facts_col, pairs = 'mem1(entity_id, scope_a) using mem1_pairs', dims = 'd1, d2', measures = 'doc.m.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;
RESET maintenance_work_mem;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT (d.temp_bytes - :tb0) <= s.size_bytes * 8 AS temp_bounded
FROM pg_stat_database d
CROSS JOIN sift.status('scope_a_1m') s
WHERE d.datname = current_database();

-- Verify bidirectional EXCEPT ALL parity between sift ON (using scope_a_1m) and sift OFF.
DROP INDEX scope_a_base;
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT f.d1, count(*)::bigint AS cnt, round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM mem1 m WHERE m.scope_a = 1)
GROUP BY f.d1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT f.d1, count(*)::bigint AS cnt, round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM mem1 m WHERE m.scope_a = 1)
GROUP BY f.d1;

SELECT count(*) = 0 AS parity_ok FROM (
    (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
    UNION ALL
    (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;
COMMIT;

DROP TABLE facts, mem1;
