-- Regression test: compacting >= 16 overlapping L2 parts uses the streaming
-- key-order merge rather than decoding every row into an uncompressed tuplesort.
-- Asserts sift-on vs sift-off query parity and that temp bytes spilled during
-- compaction stay within a small multiple of the compressed output size.

\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

DROP TABLE IF EXISTS facts CASCADE;
CREATE TABLE facts(
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL,
    body text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, ts, doc, body)
    WITH (key_order = 'entity_id, ts', paths = 'doc.a text, doc.b text, doc.c text');

-- Build 15 overlapping L2 parts across the same (entity_id, ts) range.
SET maintenance_work_mem = '4MB';
DO $$
DECLARE
    b int;
BEGIN
    FOR b IN 1..15 LOOP
        INSERT INTO facts
        SELECT (b - 1) * 8000 + g,
               1 + (g % 200),
               date '2024-01-01' + (g % 365),
               jsonb_build_object(
                   'a', 'val_' || ((g + b) % 50) || '_' || repeat('x', 40),
                   'b', 'lbl_' || ((g * 3 + b) % 50) || '_' || repeat('y', 40),
                   'c', 'tag_' || ((g * 7 + b) % 50) || '_' || repeat('z', 40)
               ),
               'payload_' || (g % 25) || '_' || repeat('abcdefghij', 20)
        FROM generate_series(1, 8000) g;
        PERFORM * FROM sift.maintain('facts_col');
    END LOOP;
END $$;

-- Insert batch 16 so the next maintain compacts >= 16 overlapping L2 parts.
INSERT INTO facts
SELECT 15 * 8000 + g,
       1 + (g % 200),
       date '2024-01-01' + (g % 365),
       jsonb_build_object(
           'a', 'val_' || ((g + 16) % 50) || '_' || repeat('x', 40),
           'b', 'lbl_' || ((g * 3 + 16) % 50) || '_' || repeat('y', 40),
           'c', 'tag_' || ((g * 7 + 16) % 50) || '_' || repeat('z', 40)
       ),
       'payload_' || (g % 25) || '_' || repeat('abcdefghij', 20)
FROM generate_series(1, 8000) g;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();

CREATE TEMP TABLE run_stats(
    l2_before int,
    bytes_before bigint,
    temp_before bigint,
    l2_after int,
    bytes_after bigint,
    temp_after bigint,
    temp_delta bigint
);

SELECT count(*)::int AS l2_before,
       coalesce(sum(bytes), 0)::bigint AS bytes_before
FROM sift.parts('facts_col') WHERE level = 2 \gset

SELECT temp_bytes AS temp_before
FROM pg_stat_database WHERE datname = current_database() \gset

SELECT * FROM sift.maintain('facts_col') \gset

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();

SELECT count(*)::int AS l2_after,
       coalesce(sum(bytes), 0)::bigint AS bytes_after
FROM sift.parts('facts_col') WHERE level = 2 \gset

SELECT temp_bytes AS temp_after
FROM pg_stat_database WHERE datname = current_database() \gset

INSERT INTO run_stats VALUES (
    :l2_before, :bytes_before, :temp_before,
    :l2_after, :bytes_after, :temp_after,
    :temp_after - :temp_before
);

-- Verify sift-on vs sift-off query parity in one REPEATABLE READ transaction.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT entity_id, count(*)::bigint AS cnt, min(ts) AS min_ts, max(ts) AS max_ts
FROM facts GROUP BY 1 ORDER BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT entity_id, count(*)::bigint AS cnt, min(ts) AS min_ts, max(ts) AS max_ts
FROM facts GROUP BY 1 ORDER BY 1;

DO $$
DECLARE diff int;
BEGIN
    SELECT count(*)::int INTO diff FROM (
        (TABLE res_on EXCEPT ALL TABLE res_off)
        UNION ALL
        (TABLE res_off EXCEPT ALL TABLE res_on)
    ) d;
    IF diff <> 0 THEN
        RAISE EXCEPTION 'PARITY FAILURE: % mismatched rows between sift on and sift off', diff;
    END IF;
END $$;
COMMIT;

DO $$
DECLARE
    r run_stats%ROWTYPE;
BEGIN
    SELECT * INTO r FROM run_stats;
    IF r.l2_before < 12 THEN
        RAISE EXCEPTION 'PRECONDITION FAILED: expected >= 12 overlapping L2 parts before batch 16 maintain, got %', r.l2_before;
    END IF;
    IF r.bytes_after <= 0 THEN
        RAISE EXCEPTION 'PRECONDITION FAILED: expected positive L2 output bytes, got %', r.bytes_after;
    END IF;
    IF r.temp_delta > r.bytes_after * 2 THEN
        RAISE EXCEPTION
            'FAIL: overlapping L2 compaction spilled % B temp to emit % B output (%x amplification; l2_parts %->%)',
            r.temp_delta, r.bytes_after, round(r.temp_delta::numeric / r.bytes_after, 1),
            r.l2_before, r.l2_after;
    END IF;
    -- Ensure streaming merge keeps output part count bounded (no per-granule/small-part explosion).
    IF r.l2_after > ceil(128000.0 / 6000.0) THEN
        RAISE EXCEPTION
            'FAIL: overlapping L2 compaction produced too many parts: % (expected <= %)',
            r.l2_after, ceil(128000.0 / 6000.0);
    END IF;
    -- Ensure compressed output stays well within the input bytes (including L1 + batch 16 at L2 rate).
    IF r.bytes_after > r.bytes_before * 2 THEN
        RAISE EXCEPTION
            'FAIL: overlapping L2 compaction output % B exceeded 2x prior L2 bytes % B',
            r.bytes_after, r.bytes_before;
    END IF;
END $$;

SELECT 'ok' AS overlap_merge_check;

DROP TABLE facts CASCADE;
DROP EXTENSION pg_sift;
