-- Low-memory fallback rebuild after full compaction must never report
-- state = 'ready' with covered_rows = 0.
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 2;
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
            'b', (((g + 3) % 10) + 1)::float8,
            'c', (((g + 5) % 10) + 1)::float8
        )
    )
FROM generate_series(1, 40000) g;

VACUUM (FREEZE, ANALYZE) mem1, facts;

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, d1, d2, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    time_slice = '1 day',
    dead_rewrite_pct = 5,
    paths = 'doc.m.* float8',
    preagg = basic
);
RESET client_min_messages;

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'mem1(entity_id, scope_id) using mem1_active_idx',
    dims = 'd1, d2',
    measures = 'd1, doc.m.*: [6.0, 8.0]',
    refresh = manual
) WHERE deleted_at IS NULL;

DELETE FROM facts WHERE id % 7 = 0;
VACUUM (FREEZE) facts;
SELECT sift.maintain('facts_col') \g /dev/null

SET maintenance_work_mem = '128kB';
SELECT status FROM sift.maintain('scope_a') \g /dev/null

SELECT 'low_mem_status_honest',
       state <> 'ready' OR live_rows = (SELECT sum(rows) FROM sift.parts('facts_col') WHERE level > 0)
FROM sift.status('scope_a');

-- Drain maintenance and verify coverage + parity vs sift-off.
SET maintenance_work_mem = '64MB';
DO $$
DECLARE
    st text;
BEGIN
    LOOP
        SELECT status INTO st FROM sift.maintain('scope_a');
        EXIT WHEN st = 'done';
    END LOOP;
END $$;

SELECT 'drained_coverage',
       state = 'ready' AND live_rows = (SELECT sum(rows) FROM sift.parts('facts_col') WHERE level > 0)
FROM sift.status('scope_a');

-- Partial coverage case: delete/compact a subset of days so the kept summary
-- still covers some base rows, then run a low-mem rebuild step.
DELETE FROM facts WHERE ts <= DATE '2025-01-10' AND id % 5 = 0;
VACUUM (FREEZE) facts;
SELECT sift.maintain('facts_col') \g /dev/null

SET maintenance_work_mem = '128kB';
SELECT status FROM sift.maintain('scope_a') \g /dev/null

SELECT 'partial_low_mem_status_honest',
       state <> 'ready' OR live_rows = (SELECT sum(rows) FROM sift.parts('facts_col') WHERE level > 0)
FROM sift.status('scope_a');

SET maintenance_work_mem = '64MB';
DO $$
DECLARE
    st text;
BEGIN
    LOOP
        SELECT status INTO st FROM sift.maintain('scope_a');
        EXIT WHEN st = 'done';
    END LOOP;
END $$;

SELECT 'partial_drained_coverage',
       state = 'ready' AND live_rows = (SELECT sum(rows) FROM sift.parts('facts_col') WHERE level > 0)
FROM sift.status('scope_a');

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT
    f.d1,
    count(*) AS cnt,
    round(avg((f.doc->'m'->>'a')::float8)::numeric, 6) AS avg_a
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM mem1 WHERE scope_id = 1 AND deleted_at IS NULL)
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
  AND f.entity_id IN (SELECT entity_id FROM mem1 WHERE scope_id = 1 AND deleted_at IS NULL)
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
