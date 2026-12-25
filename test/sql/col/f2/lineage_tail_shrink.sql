CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

-- A compaction lineage log (SIFT_SCOPEREF_LINEAGE, scope_ord = 65534) sitting
-- at the tail of a sift_col index must be relocated by tail shrink while a
-- derived index still holds it, and must remain readable for derived refresh.
CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (entity_id, ts, doc)
SELECT ((g - 1) % 50) + 1,
       DATE '2025-01-01' + ((g - 1) % 180),
       jsonb_build_object(
           'm', jsonb_build_object('k1', ((g % 10) + 1)::float8, 'k2', ((g % 5) + 1)::float8)
       )
FROM generate_series(1, 10000) g;

VACUUM FREEZE facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (
        key_order = 'entity_id, ts',
        paths = 'doc.m.* float8',
        preagg = 'basic'
    );

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule)
    WHERE deleted_at IS NULL;

-- Grow facts_col with col_delta updates + inserts + deletes and compact while
-- preagg_day lags behind so the lineage log stays held.
UPDATE facts SET doc = jsonb_set(doc, '{m,k1}', '9.0'::jsonb) WHERE id % 3 = 0;
INSERT INTO facts (entity_id, ts, doc)
SELECT ((g - 1) % 50) + 1,
       DATE '2025-01-01' + ((g - 1) % 180),
       jsonb_build_object('m', jsonb_build_object('k1', ((g % 10) + 1)::float8, 'k2', ((g % 5) + 1)::float8))
FROM generate_series(1, 15000) g;
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_col');

UPDATE facts SET doc = jsonb_set(doc, '{m,k1}', '8.0'::jsonb) WHERE id % 2 = 0;
DELETE FROM facts WHERE id % 10 <> 0;
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_col');
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_col');
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_col');

-- Base index parity must hold.
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT entity_id, count(*)::bigint AS n, round(avg((doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM facts WHERE deleted_at IS NULL GROUP BY 1 ORDER BY 1;

SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT entity_id, count(*)::bigint AS n, round(avg((doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM facts WHERE deleted_at IS NULL GROUP BY 1 ORDER BY 1;

SELECT count(*) = 0 AS parity_ok FROM (
    (TABLE res_on EXCEPT ALL TABLE res_off)
    UNION ALL
    (TABLE res_off EXCEPT ALL TABLE res_on)
) x;
COMMIT;

-- Relation must shrink rather than staying pinned at >50% free by the lineage log.
DO $$
DECLARE
    rel_blks bigint;
    used_blks bigint;
    free_blks bigint;
    reusable_blks bigint;
    blk_by text;
BEGIN
    SELECT relation_blocks, used_blocks, free_blocks, reusable_blocks, shrink_blocked_by
    INTO rel_blks, used_blks, free_blks, reusable_blks, blk_by
    FROM sift.space('facts_col');

    IF rel_blks > 0 AND free_blks * 100 >= rel_blks * 50 THEN
        RAISE EXCEPTION 'facts_col stayed bloated: rel=% used=% free=% reusable=% blocked_by=%',
            rel_blks, used_blks, free_blks, reusable_blks, coalesce(blk_by, 'NULL');
    END IF;
END $$;

SELECT count(*) = 0 AS base_check_ok FROM sift.check('facts_col');

-- Refresh the lagging derived index: it must still read the moved lineage log.
SELECT count(*) >= 0 AS ok FROM sift.maintain('preagg_day');
SELECT count(*) = 0 AS derived_check_ok FROM sift.check('preagg_day');

DROP TABLE facts;
DROP EXTENSION pg_sift;
