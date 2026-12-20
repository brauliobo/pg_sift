\set ON_ERROR_STOP on
LOAD 'pg_sift';
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL client_min_messages = warning;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL sift.backend_cache_kb = 32768;

CREATE TABLE delta_size_items(id int PRIMARY KEY, kind text, region text, doc text);
INSERT INTO delta_size_items SELECT i, 'a', 'b', 'x' FROM generate_series(1, 2048) i;
CREATE INDEX delta_size_items_idx ON delta_size_items USING sift_col(id, kind, region, doc)
    WITH (key_order='id', track_changes='id');
ANALYZE delta_size_items;

-- Oversized replacement (5000 bytes > 3840 B payload cap) must not load the old granule
-- before rejecting the col-delta path, and must still return the updated row accurately.
DO $$
DECLARE
    n bigint;
    loaded bigint;
    fast int[];
    expected int[];
    q text := 'SELECT ARRAY(SELECT id FROM delta_size_items WHERE doc = repeat(''x'', 5000) ORDER BY id LIMIT 1)';
BEGIN
    SELECT count(*) INTO n FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 granule';
    UPDATE delta_size_items SET doc = repeat('x', 5000) WHERE id = 55;
    SELECT count(*) - n INTO loaded FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 granule';
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE q INTO fast;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE q INTO expected;
    IF fast IS DISTINCT FROM expected OR expected IS DISTINCT FROM ARRAY[55] THEN
        RAISE EXCEPTION 'oversized replacement row differs: fast=% expected=%', fast, expected;
    END IF;
    IF loaded <> 0 THEN
        RAISE EXCEPTION 'oversized replacement fetched % old granule(s)', loaded;
    END IF;
    RAISE NOTICE 'oversized: parity ok, loaded=%', loaded;
END $$;

-- Under-cap replacement (1000 bytes) still takes the col-delta path and preserves parity.
DO $$
DECLARE
    fast int[];
    expected int[];
    q text := 'SELECT ARRAY(SELECT id FROM delta_size_items WHERE doc = repeat(''y'', 1000) ORDER BY id LIMIT 1)';
BEGIN
    UPDATE delta_size_items SET doc = repeat('y', 1000) WHERE id = 56;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE q INTO fast;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE q INTO expected;
    IF fast IS DISTINCT FROM expected OR expected IS DISTINCT FROM ARRAY[56] THEN
        RAISE EXCEPTION 'under-cap replacement row differs: fast=% expected=%', fast, expected;
    END IF;
    RAISE NOTICE 'under-cap: parity ok';
END $$;

-- Near/at-cap replacement (3820 bytes) still takes the col-delta path and preserves parity.
DO $$
DECLARE
    fast int[];
    expected int[];
    q text := 'SELECT ARRAY(SELECT id FROM delta_size_items WHERE doc = repeat(''z'', 3820) ORDER BY id LIMIT 1)';
BEGIN
    UPDATE delta_size_items SET doc = repeat('z', 3820) WHERE id = 57;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE q INTO fast;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE q INTO expected;
    IF fast IS DISTINCT FROM expected OR expected IS DISTINCT FROM ARRAY[57] THEN
        RAISE EXCEPTION 'at-cap replacement row differs: fast=% expected=%', fast, expected;
    END IF;
    RAISE NOTICE 'at-cap: parity ok';
END $$;

ROLLBACK;
