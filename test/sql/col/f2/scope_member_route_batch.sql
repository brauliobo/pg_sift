-- Multi-entity sift_scope ("Once per member") member routing:
-- Verifies monotonic PairCheckpointV2 cursor batching in sift_scope_route_members_keys()
-- and deduplicated per-key bitmask caching in sift_scope_member_mask_multi().
-- Without batching and per-key caching, 5,000 multi-key members across 200 buckets issue
-- 30,000 redundant sift_scope_rmask_members() calls and >60,000 shared buffer hits under
-- sift.backend_cache_kb = 64.
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET work_mem = '64MB';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE SCHEMA scope_mroute_batch;
SET search_path = scope_mroute_batch, public;

CREATE TABLE pairs (
    bucket_id  int NOT NULL,
    ent_id     int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

-- 5,000 target entities (1..5000): each belongs to 6 buckets in 1..200 (all multi-key)
INSERT INTO pairs (bucket_id, ent_id, deleted_at)
SELECT 1 + ((e * 13 + k * 31) % 200), e, NULL
FROM generate_series(1, 5000) e, generate_series(1, 6) k
ON CONFLICT DO NOTHING;

-- One entity with 24 keys (> stack tmp_stk[16]) to exercise cursor replay on resize
INSERT INTO pairs (bucket_id, ent_id, deleted_at)
SELECT b, 1, NULL
FROM generate_series(1, 24) b
ON CONFLICT DO NOTHING;

-- 35,000 background entities (5001..40000) in disjoint buckets 201..600
INSERT INTO pairs (bucket_id, ent_id, deleted_at)
SELECT 201 + ((e * 17 + k * 37) % 400), e, NULL
FROM generate_series(5001, 40000) e, generate_series(1, 4) k
ON CONFLICT DO NOTHING;

CREATE UNIQUE INDEX pairs_active ON pairs (bucket_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE ents (
    id       int NOT NULL,
    zone_tag text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents (id, zone_tag)
SELECT e, CASE WHEN e <= 5000 THEN 'Z1' ELSE 'Z2' END
FROM generate_series(1, 40000) e;

CREATE TABLE tags (
    k     int PRIMARY KEY,
    label text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO tags (k, label)
SELECT g, 'lbl' || g
FROM generate_series(1, 20) g;

CREATE TABLE facts (
    id         int NOT NULL,
    ent_id     int NOT NULL,
    d          date NOT NULL,
    deleted_at timestamptz,
    val        double precision NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, d, deleted_at, val)
SELECT g,
       1 + (g % 40000),
       DATE '2026-01-01' + (g % 60),
       NULL,
       (1 + (g % 10))::double precision
-- 160,000 facts (~4 rows per entity across 40,000 entities) to populate multi-part scope chunks under 64KB cache
FROM generate_series(1, 160000) g;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, deleted_at, val)
WITH (key_order = 'ent_id, d');

CREATE INDEX scope_idx ON facts USING sift_scope (ent_id, d)
WITH (
    base = col_idx,
    pairs = 'pairs(ent_id, bucket_id) using pairs_active',
    measures = 'val'
) WHERE deleted_at IS NULL;

VACUUM ANALYZE pairs, ents, tags, facts;

DO $$
DECLARE
    q text := $q$
        SELECT t.label, count(*) AS cnt, round(avg(f.val)::numeric, 6) AS avg_val
        FROM scope_mroute_batch.facts f
        LEFT JOIN scope_mroute_batch.tags t ON t.k = (f.id % 20) + 1
        WHERE f.deleted_at IS NULL
          AND f.d BETWEEN DATE '2026-01-05' AND DATE '2026-01-20'
          AND f.ent_id IN (SELECT e.id FROM scope_mroute_batch.ents e WHERE e.zone_tag = 'Z1')
        GROUP BY t.label
    $q$;
    j_sift       jsonb;
    plan_txt     text;
    sift_blks    bigint;
    has_route    boolean;
    diff_s_minus int;
    diff_p_minus int;
BEGIN
    EXECUTE 'CREATE TEMP TABLE res_sift AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE res_pg AS ' || q;
    RESET sift.enable_agg;

    SELECT count(*) INTO diff_s_minus FROM (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg) d;
    SELECT count(*) INTO diff_p_minus FROM (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift) d;

    IF diff_s_minus <> 0 OR diff_p_minus <> 0 THEN
        RAISE EXCEPTION 'PARITY MISMATCH: sift_minus_pg=%, pg_minus_sift=%', diff_s_minus, diff_p_minus;
    END IF;

    SET LOCAL sift.backend_cache_kb = 64;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j_sift;

    plan_txt := j_sift::text;
    has_route := position('Once per member' in plan_txt) > 0;
    sift_blks := COALESCE((j_sift->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
               + COALESCE((j_sift->0->'Plan'->>'Shared Read Blocks')::bigint, 0);

    IF NOT has_route THEN
        RAISE EXCEPTION 'ROUTE FAIL: expected Scope Row Matching: Once per member';
    END IF;
    IF sift_blks > 5000 THEN
        RAISE EXCEPTION 'BUFFER BLOWUP: sift_blks=% > 5000', sift_blks;
    END IF;

    DROP TABLE res_sift, res_pg;
END $$;

SELECT 'ok' AS status;

DROP SCHEMA scope_mroute_batch CASCADE;
RESET search_path;
