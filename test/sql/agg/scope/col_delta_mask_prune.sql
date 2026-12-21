-- Scope summary with col_delta prunes granules outside the scope read mask
-- and time span, keeps delta caches active on warm repeats, and still applies
-- col_delta patches inside the queried scope and span.

LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE facts (
    id         int PRIMARY KEY,
    entity_id  int NOT NULL,
    ts         date NOT NULL,
    deleted_at timestamp,
    dim1       text NOT NULL,
    val        float8 NOT NULL
);

CREATE TABLE mem2 (
    k1         int NOT NULL,
    entity_id  int NOT NULL,
    deleted_at timestamp
);

INSERT INTO facts (id, entity_id, ts, deleted_at, dim1, val)
SELECT
    g,
    1 + ((g - 1) / 800),
    date '2022-01-01' + ((g - 1) % 1460),
    NULL,
    'd' || (g % 5),
    (g % 10)::float8
FROM generate_series(1, 80000) g; -- 80k rows span multiple granules so scope read masks prune outside the queried span

INSERT INTO mem2 (k1, entity_id, deleted_at)
VALUES (1, 1, NULL), (1, 2, NULL);
INSERT INTO mem2 (k1, entity_id, deleted_at)
SELECT 2, e, NULL FROM generate_series(50, 100) e;

CREATE UNIQUE INDEX mem2_active_pairs ON mem2 (k1, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX facts_col ON facts
USING sift_col (id, entity_id, ts, deleted_at, dim1, val)
WITH (key_order = 'entity_id, ts');

CREATE INDEX facts_scope ON facts
USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'mem2(entity_id, k1) using mem2_active_pairs',
    dims = 'dim1',
    measures = 'val'
) WHERE deleted_at IS NULL;

VACUUM ANALYZE facts;
VACUUM ANALYZE mem2;

-- Outside-scope and outside-span soft-deletes (entities >= 50, year 2022).
UPDATE facts
SET deleted_at = TIMESTAMP '2025-06-01 00:00:00'
WHERE entity_id >= 50
  AND ts < date '2023-01-01'
  AND (id % 25) = 0;

-- Parity and pruning assertions for unrelated col_delta rows.
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE topn_on AS
SELECT f.id
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.ts >= date '2025-01-01'
  AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id)
ORDER BY f.ts DESC NULLS LAST, f.id
LIMIT 20;

CREATE TEMP TABLE cnt_on AS
SELECT count(*) AS c
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.ts >= date '2025-01-01'
  AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id);

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE topn_off AS
SELECT f.id
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.ts >= date '2025-01-01'
  AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id)
ORDER BY f.ts DESC NULLS LAST, f.id
LIMIT 20;

CREATE TEMP TABLE cnt_off AS
SELECT count(*) AS c
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.ts >= date '2025-01-01'
  AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id);

SELECT count(*) AS topn_diff FROM (
    (SELECT * FROM topn_on EXCEPT ALL SELECT * FROM topn_off)
    UNION ALL
    (SELECT * FROM topn_off EXCEPT ALL SELECT * FROM topn_on)
) x;
SELECT count(*) AS cnt_diff FROM (
    (SELECT * FROM cnt_on EXCEPT ALL SELECT * FROM cnt_off)
    UNION ALL
    (SELECT * FROM cnt_off EXCEPT ALL SELECT * FROM cnt_on)
) x;
COMMIT;

DO $$
DECLARE
    v_srv int := current_setting('server_version_num')::int;
    p_topn text := '';
    p_cnt  text := '';
    ln     text;
    m      text[];
    corr_topn int := 0;
    corr_cnt  int := 0;
    q_topn text := $q$
        SELECT f.id
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.ts >= date '2025-01-01'
          AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id)
        ORDER BY f.ts DESC NULLS LAST, f.id
        LIMIT 20
    $q$;
    q_cnt text := $q$
        SELECT count(*)
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.ts >= date '2025-01-01'
          AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id)
    $q$;
BEGIN
    IF v_srv < 180000 THEN
        RETURN;
    END IF;
    -- Warm once, then measure repeat.
    EXECUTE q_topn;
    EXECUTE q_cnt;
    FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q_topn LOOP
        p_topn := p_topn || ln || E'\n';
    END LOOP;
    FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q_cnt LOOP
        p_cnt := p_cnt || ln || E'\n';
    END LOOP;

    m := regexp_match(p_topn, 'Column Delta Rows Corrected:\s*([0-9]+)');
    IF m IS NOT NULL THEN corr_topn := m[1]::int; END IF;
    m := regexp_match(p_cnt, 'Column Delta Rows Corrected:\s*([0-9]+)');
    IF m IS NOT NULL THEN corr_cnt := m[1]::int; END IF;

    IF p_topn NOT LIKE '%Scope Source: Stored Top-N%' THEN
        RAISE EXCEPTION 'expected Stored Top-N:%', E'\n' || p_topn;
    END IF;
    IF corr_topn > 0 OR p_topn LIKE '%bypass: column_delta%' THEN
        RAISE EXCEPTION 'Stored Top-N decoded % unrelated col_delta rows (bypass=%):%',
            corr_topn, (p_topn LIKE '%bypass: column_delta%'), E'\n' || p_topn;
    END IF;
    IF corr_cnt > 0 OR p_cnt LIKE '%bypass: column_delta%' THEN
        RAISE EXCEPTION 'Stored COUNT decoded % unrelated col_delta rows (bypass=%):%',
            corr_cnt, (p_cnt LIKE '%bypass: column_delta%'), E'\n' || p_cnt;
    END IF;
    RAISE NOTICE 'outside col_delta pruned ok';
END $$;

-- Inside-scope and inside-span soft-delete must still be applied.
UPDATE facts
SET deleted_at = TIMESTAMP '2025-06-01 00:00:00'
WHERE entity_id = 1
  AND ts >= date '2025-01-01'
  AND (id % 5) = 0;

BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE in_topn_on AS
SELECT f.id
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.ts >= date '2025-01-01'
  AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id)
ORDER BY f.ts DESC NULLS LAST, f.id
LIMIT 20;

CREATE TEMP TABLE in_cnt_on AS
SELECT count(*) AS c
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.ts >= date '2025-01-01'
  AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id);

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE in_topn_off AS
SELECT f.id
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.ts >= date '2025-01-01'
  AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id)
ORDER BY f.ts DESC NULLS LAST, f.id
LIMIT 20;

CREATE TEMP TABLE in_cnt_off AS
SELECT count(*) AS c
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.ts >= date '2025-01-01'
  AND EXISTS (SELECT 1 FROM mem2 m WHERE m.k1 = 1 AND m.deleted_at IS NULL AND m.entity_id = f.entity_id);

SELECT count(*) AS in_topn_diff FROM (
    (SELECT * FROM in_topn_on EXCEPT ALL SELECT * FROM in_topn_off)
    UNION ALL
    (SELECT * FROM in_topn_off EXCEPT ALL SELECT * FROM in_topn_on)
) x;
SELECT count(*) AS in_cnt_diff FROM (
    (SELECT * FROM in_cnt_on EXCEPT ALL SELECT * FROM in_cnt_off)
    UNION ALL
    (SELECT * FROM in_cnt_off EXCEPT ALL SELECT * FROM in_cnt_on)
) x;
COMMIT;

DROP TABLE facts, mem2;
