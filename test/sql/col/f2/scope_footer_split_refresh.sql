-- 1-scope incremental refresh on a sift_scope index must rewrite O(1)
-- scope_chunk bytes rather than O(N_scopes) monolithic section footers.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE sfsr_facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    k1 int NOT NULL,
    k2 int,
    ts date NOT NULL,
    deleted_at timestamptz,
    m jsonb
) WITH (autovacuum_enabled = false);

CREATE INDEX sfsr_col ON sfsr_facts USING sift_col (id, entity_id, k1, k2, ts, deleted_at, m)
    WITH (key_order = 'entity_id, ts', paths = 'm.* float8', preagg = 'basic');

INSERT INTO sfsr_facts (id, entity_id, k1, k2, ts, m)
SELECT g,
       ((g - 1) % 2000) + 1,
       ((g - 1) % 5) + 1,
       ((g - 1) % 8) + 1,
       DATE '2024-01-01' + ((g - 1) % 365),
       jsonb_build_object('a', (g % 10) + 1.0)
FROM generate_series(1, 40000) g;

CREATE TABLE sfsr_mem_200 (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX sfsr_mem_200_idx ON sfsr_mem_200 (grp_id, entity_id) WHERE deleted_at IS NULL;
INSERT INTO sfsr_mem_200 (entity_id, grp_id)
SELECT e, ((e - 1) / 10) + 1 FROM generate_series(1, 2000) e;

CREATE TABLE sfsr_mem_2000 (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX sfsr_mem_2000_idx ON sfsr_mem_2000 (grp_id, entity_id) WHERE deleted_at IS NULL;
INSERT INTO sfsr_mem_2000 (entity_id, grp_id)
SELECT e, e FROM generate_series(1, 2000) e;

VACUUM ANALYZE sfsr_facts, sfsr_mem_200, sfsr_mem_2000;

CREATE INDEX sfsr_scope_200 ON sfsr_facts USING sift_scope (entity_id, ts)
    WITH (
        base = 'sfsr_col',
        pairs = 'sfsr_mem_200(entity_id, grp_id) using sfsr_mem_200_idx',
        dims = 'k1',
        measures = 'k1, k2, m.*: [6.0, 8.0]',
        refresh = 'manual'
    ) WHERE deleted_at IS NULL;

CREATE INDEX sfsr_scope_2000 ON sfsr_facts USING sift_scope (entity_id, ts)
    WITH (
        base = 'sfsr_col',
        pairs = 'sfsr_mem_2000(entity_id, grp_id) using sfsr_mem_2000_idx',
        dims = 'k1',
        measures = 'k1, k2, m.*: [6.0, 8.0]',
        refresh = 'manual'
    ) WHERE deleted_at IS NULL;

SELECT bytes AS s200_init FROM sift.parts('sfsr_scope_200') WHERE kind = 'scope_chunk' \gset
SELECT bytes AS s2000_init FROM sift.parts('sfsr_scope_2000') WHERE kind = 'scope_chunk' \gset

-- Touch only the last scope in both indexes (scope 200 of 200 and scope 2000 of 2000).
INSERT INTO sfsr_facts (id, entity_id, k1, k2, ts, m)
VALUES (999001, 2000, 1, 5, DATE '2025-02-01', '{"a": 7.0}');
SELECT sift.col_promote('sfsr_col') \g /dev/null
SELECT * FROM sift.maintain('sfsr_scope_200') \g /dev/null
SELECT * FROM sift.maintain('sfsr_scope_2000') \g /dev/null

SELECT bytes AS s200_delta FROM sift.parts('sfsr_scope_200') WHERE kind = 'scope_chunk' ORDER BY part_gen DESC LIMIT 1 \gset
SELECT bytes AS s2000_delta FROM sift.parts('sfsr_scope_2000') WHERE kind = 'scope_chunk' ORDER BY part_gen DESC LIMIT 1 \gset

SELECT
    (:s2000_delta::bigint * 20 <= :s2000_init::bigint) AS delta_le_5pct,
    (:s2000_delta::bigint * 10 <= :s200_delta::bigint * 25) AS growth_le_2_5x;

SELECT * FROM sift.check('sfsr_scope_200');
SELECT * FROM sift.check('sfsr_scope_2000');

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE sfsr_on ON COMMIT DROP AS
SELECT f.k1, count(*) AS cnt, round(sum((f.m->>'a')::float8)::numeric, 6) AS sum_a
FROM sfsr_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m1.entity_id FROM sfsr_mem_2000 m1 WHERE m1.grp_id = 2000 AND m1.deleted_at IS NULL)
GROUP BY f.k1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE sfsr_off ON COMMIT DROP AS
SELECT f.k1, count(*) AS cnt, round(sum((f.m->>'a')::float8)::numeric, 6) AS sum_a
FROM sfsr_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m1.entity_id FROM sfsr_mem_2000 m1 WHERE m1.grp_id = 2000 AND m1.deleted_at IS NULL)
GROUP BY f.k1;

SELECT count(*) = 0 AS parity_exact FROM (
    (SELECT * FROM sfsr_on EXCEPT ALL SELECT * FROM sfsr_off)
    UNION ALL
    (SELECT * FROM sfsr_off EXCEPT ALL SELECT * FROM sfsr_on)
) d;
COMMIT;

DROP TABLE sfsr_facts, sfsr_mem_200, sfsr_mem_2000 CASCADE;
DROP EXTENSION pg_sift;
