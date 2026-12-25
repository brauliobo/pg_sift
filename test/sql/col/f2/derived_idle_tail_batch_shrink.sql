-- Idle sift.maintain() on a sift_preagg index with substantial reusable_bytes
-- and shrink_blocked_by IS NULL relocates tail parts in batches until reusable
-- space converges below 15% of size_bytes, without stalling on tail headers or
-- free meta-slab blocks.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE tail_batch_facts(
    id int PRIMARY KEY,
    k1 int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL,
    deleted_at timestamp,
    k2 int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO tail_batch_facts
SELECT g,
       1 + (g - 1) / 4096,
       date '2024-01-01' + ((g - 1) % 365),
       jsonb_build_object('a', (g % 10)::float8, 'b', (g % 6)::float8),
       NULL,
       g % 17
-- Needs 32 granules of 4,096 rows to prove batch shrink reclaims ~32 small tail parts after two churn rounds.
FROM generate_series(1, 131072) g;

VACUUM (FREEZE, ANALYZE) tail_batch_facts;

CREATE INDEX tail_batch_col ON tail_batch_facts USING sift_col(id, k1, ts, doc, deleted_at, k2)
    WITH (key_order = 'k1, ts', paths = 'doc.* float8', preagg = 'basic');

CREATE INDEX tail_batch_preagg ON tail_batch_facts USING sift_preagg(k1, ts, k2)
    WITH (base = tail_batch_col, unnest = 'doc.*',
          measures = 'avg(value), count(distinct id), buckets(value, 6.0, 8.0), per_fact',
          granularity = 'granule')
    WHERE deleted_at IS NULL;

-- Two churn rounds free the initial large payload below the newly written
-- granule payloads at the tail of tail_batch_preagg.
DELETE FROM tail_batch_facts WHERE (id - 1) % 8192 = 0;
SELECT status FROM sift.maintain('tail_batch_col');
SELECT status FROM sift.maintain('tail_batch_preagg');

DELETE FROM tail_batch_facts WHERE (id - 1) % 8192 = 4096;
SELECT status FROM sift.maintain('tail_batch_col');
SELECT status FROM sift.maintain('tail_batch_preagg');

-- Capture reference aggregate answer before idle tail shrink.
CREATE TEMP TABLE ref_ans AS
SELECT k1, count(*) AS n, round(sum((doc->>'a')::float8)::numeric, 4) AS sa
FROM tail_batch_facts
WHERE deleted_at IS NULL
GROUP BY k1
ORDER BY k1;

DO $$
DECLARE
    sz0      bigint;
    reus0    bigint;
    sz1      bigint;
    reus1    bigint;
    blocked  text;
    i        int;
    nparts   int;
BEGIN
    SELECT size_bytes, reusable_bytes, shrink_blocked_by
      INTO sz0, reus0, blocked
      FROM sift.status('tail_batch_preagg');
    SELECT count(*)::int INTO nparts FROM sift.parts('tail_batch_preagg');

    IF blocked IS NOT NULL AND blocked <> 'tail_pinned' THEN
        RAISE EXCEPTION 'unexpected shrink_blocked_by=%', blocked;
    END IF;

    IF reus0 * 100 < sz0 * 25 AND reus0 * 100 > sz0 * 15 THEN
        RAISE EXCEPTION 'setup did not leave enough reusable space before idle maintains: size=%, reusable=%, parts=%', sz0, reus0, nparts;
    END IF;

    FOR i IN 1..3 LOOP
        PERFORM * FROM sift.maintain('tail_batch_preagg');
    END LOOP;

    SELECT size_bytes, reusable_bytes, shrink_blocked_by
      INTO sz1, reus1, blocked
      FROM sift.status('tail_batch_preagg');

    IF blocked IS NOT NULL THEN
        RAISE EXCEPTION 'unexpected shrink_blocked_by=%', blocked;
    END IF;

    IF reus0 * 100 >= sz0 * 25 AND sz1 >= sz0 THEN
        RAISE EXCEPTION 'idle maintains did not shrink index: before=%, after=%', sz0, sz1;
    END IF;

    IF reus1 * 100 > sz1 * 15 THEN
        RAISE EXCEPTION
            'idle tail shrink failed to reclaim free space in 3 idle maintains: before=(size=%, reusable=%), after=(size=%, reusable=%, pct=% percent), live_parts=%',
            sz0, reus0, sz1, reus1, round(100.0 * reus1 / greatest(sz1, 1), 1), nparts;
    END IF;
END $$;

-- Verify preagg answers match reference after shrink.
SELECT count(*) AS diff_rows
FROM (
    (SELECT k1, count(*) AS n, round(sum((doc->>'a')::float8)::numeric, 4) AS sa
     FROM tail_batch_facts
     WHERE deleted_at IS NULL
     GROUP BY k1
     EXCEPT ALL
     SELECT k1, n, sa FROM ref_ans)
    UNION ALL
    (SELECT k1, n, sa FROM ref_ans
     EXCEPT ALL
     SELECT k1, count(*) AS n, round(sum((doc->>'a')::float8)::numeric, 4) AS sa
     FROM tail_batch_facts
     WHERE deleted_at IS NULL
     GROUP BY k1)
) d;

DROP TABLE tail_batch_facts CASCADE;
DROP EXTENSION pg_sift CASCADE;
