-- Single synchronous sift.maintain() with async_maintenance = off must
-- complete a scope fallback rebuild instead of returning status = 'more'
-- and leaving state = 'building'.
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.progress_notices = off;

CREATE TABLE mem1 (
    id bigserial PRIMARY KEY,
    entity_id bigint NOT NULL,
    scope_id bigint NOT NULL,
    deleted_at timestamptz
);
CREATE INDEX mem1_active_idx ON mem1 (entity_id, scope_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    entity_id bigint NOT NULL,
    ts date NOT NULL,
    d1 int NOT NULL,
    d2 text NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);

INSERT INTO mem1 (entity_id, scope_id)
SELECT e, s
FROM generate_series(1, 400) e
CROSS JOIN LATERAL generate_series(((e - 1) % 50) + 1, LEAST(((e - 1) % 50) + 5, 50)) s;

INSERT INTO facts (entity_id, ts, d1, d2, doc)
SELECT
    ((g - 1) % 400) + 1,
    DATE '2025-01-01' + ((g - 1) % 20),
    (g % 5) + 1,
    'k' || (g % 4) || repeat('x', 40),
    jsonb_build_object(
        'm', jsonb_build_object(
            'a', ((g % 10) + 1)::float8,
            'b', (((g + 3) % 10) + 1)::float8
        )
    )
FROM generate_series(1, 40000) g;

VACUUM (FREEZE, ANALYZE) mem1, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, d1, d2, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    time_slice = '1 day',
    dead_rewrite_pct = 5,
    paths = 'doc.m.* float8',
    preagg = basic
);

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'mem1(entity_id, scope_id) using mem1_active_idx',
    dims = 'd1, d2',
    measures = 'd1, doc.m.*: [6.0, 8.0]',
    refresh = manual
) WHERE deleted_at IS NULL;

-- Replace membership broadly so the incremental pair diff falls back to a rebuild.
DELETE FROM mem1 WHERE scope_id <= 25;
INSERT INTO mem1 (entity_id, scope_id)
SELECT e, 50 + ((e - 1) % 25) + 1
FROM generate_series(1, 400) e;
VACUUM (ANALYZE) mem1;

-- Trigger a fallback rebuild under tight maintenance_work_mem with async_maintenance off.
SET maintenance_work_mem = '128kB';
DO $$
DECLARE
    plan jsonb;
    tr bigint;
    tw bigint;
BEGIN
    EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT status FROM sift.maintain('scope_a')$q$ INTO plan;
    tr := (plan->0->'Plan'->>'Temp Read Blocks')::bigint;
    tw := (plan->0->'Plan'->>'Temp Written Blocks')::bigint;
    -- 2 merge levels + 1 pass over temp files: temp read <= 3 * temp written.
    IF tr > 3 * tw THEN
        RAISE EXCEPTION 'temp read % exceeds (2 + 1) * temp written %', tr, tw;
    END IF;
    RAISE NOTICE 'maintain_status: done (temp bound ok)';
END $$;

SELECT 'scope_rebuilt',
       state = 'ready' AND live_rows = (SELECT sum(rows) FROM sift.parts('facts_col') WHERE level > 0)
FROM sift.status('scope_a');

SET maintenance_work_mem = '64MB';

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT
    f.d1,
    count(*) AS cnt,
    round(avg((f.doc->'m'->>'a')::float8)::numeric, 6) AS avg_a
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM mem1 WHERE scope_id = 51 AND deleted_at IS NULL)
GROUP BY 1
ORDER BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT
    f.d1,
    count(*) AS cnt,
    round(avg((f.doc->'m'->>'a')::float8)::numeric, 6) AS avg_a
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM mem1 WHERE scope_id = 51 AND deleted_at IS NULL)
GROUP BY 1
ORDER BY 1;

SELECT 'parity_diffs', count(*) FROM (
    (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
    UNION ALL
    (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;
COMMIT;

DROP TABLE facts, mem1;
DROP EXTENSION pg_sift;
