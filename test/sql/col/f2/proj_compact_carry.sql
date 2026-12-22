-- Whole-part base compaction of already-indexed unchanged parts must carry
-- existing sorted sift_proj parts zero-copy under SIFT_DERIVED_MULTI_GEN,
-- stay current across subsequent maintenance, handle multi-round compaction,
-- and fall back to rebuild when base compaction excises unabsorbed deletes.

\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    c1 int NOT NULL,
    v1 int NOT NULL
) WITH (autovacuum_enabled = false);

-- Batch 1: 8 granules (65,536 rows), k1 in 1..8 -> L2 part
INSERT INTO facts
SELECT g, 1 + (g - 1) / 8192, (g * 7919) % 10000, g % 1000
FROM generate_series(1, 65536) g; -- 8 granules (8192 rows each) for L2 compaction carry

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX col_idx ON facts USING sift_col (id, k1, c1, v1)
    WITH (key_order = 'k1, id', preagg = 'off');
SELECT sift.merge('col_idx', true) IS NOT NULL AS merged;

CREATE INDEX proj_a ON facts USING sift_proj (c1, id) INCLUDE (k1, v1)
    WITH (base = col_idx, refresh = 'manual');

-- Batch 2: 2 granules (16,384 rows), k1 in 9..10 -> L1 part, indexed by proj_a
INSERT INTO facts
SELECT 100000 + g, 9 + (g - 1) / 8192, ((100000 + g) * 7919) % 10000, g % 1000
FROM generate_series(1, 16384) g;

VACUUM (FREEZE) facts;
SELECT sift.promote('col_idx') IS NOT NULL AS promoted;
SELECT status FROM sift.maintain('col_idx');
SELECT status FROM sift.maintain('proj_a');

CREATE TEMP TABLE base_parts AS
SELECT part_gen, bytes, rows FROM sift.parts('proj_a');

-- Round 1: compact the two unchanged, already-indexed parts into one L2 part.
SELECT sift.merge('col_idx', true) IS NOT NULL AS merged;

DO $$
DECLARE
    written_bytes   bigint;
    new_part_bytes  bigint;
    rows_carried    bigint;
    rows_copied     bigint;
    rescanned_0     bigint;
    rescanned_1     bigint;
    preserved_gens  int;
    check_errs      bigint;
    bad_parity      bigint;
BEGIN
    SELECT coalesce(value, 0) INTO rescanned_0 FROM sift.stats() WHERE name = 'base_rows_rescanned';
    PERFORM sift.maintain('proj_a');
    SELECT coalesce(value, 0) INTO rescanned_1 FROM sift.stats() WHERE name = 'base_rows_rescanned';

    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'payload.bytes.written'), 0)::bigint,
           coalesce(sum(total) FILTER (WHERE resource_id = 'rows.carried'), 0)::bigint,
           coalesce(sum(total) FILTER (WHERE resource_id = 'rows.copied'), 0)::bigint
      INTO written_bytes, rows_carried, rows_copied
      FROM sift.resource_usage()
     WHERE source = 'last' AND scope = 'aggregate';

    SELECT count(*)::int INTO preserved_gens
      FROM sift.parts('proj_a') p
      JOIN base_parts b ON b.part_gen = p.part_gen;

    SELECT coalesce(sum(p.bytes), 0)::bigint INTO new_part_bytes
      FROM sift.parts('proj_a') p
     WHERE NOT EXISTS (SELECT 1 FROM base_parts b WHERE b.part_gen = p.part_gen);

    SELECT count(*) INTO check_errs FROM sift.check('proj_a', true);
    IF check_errs <> 0 THEN
        RAISE EXCEPTION 'round 1: sift.check returned % problems', check_errs;
    END IF;
    IF preserved_gens < 2 OR new_part_bytes <> 0 OR written_bytes <> 0 OR
       rows_carried < 81920 OR rows_copied <> 0 OR rescanned_1 <> rescanned_0 THEN
        RAISE EXCEPTION 'round 1 carry failed: preserved_gens=%, new_part_bytes=%, written_bytes=%, rows_carried=%, rows_copied=%, rescanned_delta=%',
            preserved_gens, new_part_bytes, written_bytes, rows_carried, rows_copied, rescanned_1 - rescanned_0;
    END IF;

    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE ref_out ON COMMIT DROP AS
    SELECT c1, id, k1, v1 FROM facts WHERE c1 < 200 ORDER BY c1, id;

    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    PERFORM set_config('enable_seqscan', 'off', true);
    PERFORM set_config('enable_indexscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    CREATE TEMP TABLE sift_out ON COMMIT DROP AS
    SELECT c1, id, k1, v1 FROM facts WHERE c1 < 200 ORDER BY c1, id;

    SELECT count(*) INTO bad_parity FROM (
        (SELECT * FROM ref_out EXCEPT ALL SELECT * FROM sift_out)
        UNION ALL
        (SELECT * FROM sift_out EXCEPT ALL SELECT * FROM ref_out)
    ) d;
    IF bad_parity <> 0 THEN
        RAISE EXCEPTION 'round 1: parity mismatch %', bad_parity;
    END IF;
    RAISE NOTICE 'round1_carry_ok';
END $$;

-- Subsequent maintain with change audit must keep carried multi-part entries untouched.
SET sift.test_derived_change_audit = on;
SELECT status FROM sift.maintain('proj_a');
RESET sift.test_derived_change_audit;

SELECT count(*) = (SELECT count(*) FROM base_parts) AS preserved_after_audit_maintain
FROM sift.parts('proj_a') p
JOIN base_parts b ON b.part_gen = p.part_gen;

-- Round 2: insert a 3rd batch, index it, then compact the carried L2 + new L1.
INSERT INTO facts
SELECT 200000 + g, 11, ((200000 + g) * 7919) % 10000, g % 1000
FROM generate_series(1, 8192) g;

VACUUM (FREEZE) facts;
SELECT sift.promote('col_idx') IS NOT NULL AS promoted;
SELECT status FROM sift.maintain('col_idx');
SELECT status FROM sift.maintain('proj_a');

TRUNCATE base_parts;
INSERT INTO base_parts SELECT part_gen, bytes, rows FROM sift.parts('proj_a');

SELECT sift.merge('col_idx', true) IS NOT NULL AS merged;

DO $$
DECLARE
    written_bytes   bigint;
    new_part_bytes  bigint;
    rows_carried    bigint;
    preserved_gens  int;
    check_errs      bigint;
    bad_parity      bigint;
BEGIN
    PERFORM sift.maintain('proj_a');

    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'payload.bytes.written'), 0)::bigint,
           coalesce(sum(total) FILTER (WHERE resource_id = 'rows.carried'), 0)::bigint
      INTO written_bytes, rows_carried
      FROM sift.resource_usage()
     WHERE source = 'last' AND scope = 'aggregate';

    SELECT count(*)::int INTO preserved_gens
      FROM sift.parts('proj_a') p
      JOIN base_parts b ON b.part_gen = p.part_gen;

    SELECT coalesce(sum(p.bytes), 0)::bigint INTO new_part_bytes
      FROM sift.parts('proj_a') p
     WHERE NOT EXISTS (SELECT 1 FROM base_parts b WHERE b.part_gen = p.part_gen);

    SELECT count(*) INTO check_errs FROM sift.check('proj_a', true);
    IF check_errs <> 0 THEN
        RAISE EXCEPTION 'round 2: sift.check returned % problems', check_errs;
    END IF;
    IF preserved_gens < 3 OR new_part_bytes <> 0 OR written_bytes <> 0 OR rows_carried < 90112 THEN
        RAISE EXCEPTION 'round 2 carry failed: preserved_gens=%, new_part_bytes=%, written_bytes=%, rows_carried=%',
            preserved_gens, new_part_bytes, written_bytes, rows_carried;
    END IF;

    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE ref_out ON COMMIT DROP AS
    SELECT c1, id, k1, v1 FROM facts WHERE c1 < 200 ORDER BY c1, id;

    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    PERFORM set_config('enable_seqscan', 'off', true);
    PERFORM set_config('enable_indexscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    CREATE TEMP TABLE sift_out ON COMMIT DROP AS
    SELECT c1, id, k1, v1 FROM facts WHERE c1 < 200 ORDER BY c1, id;

    SELECT count(*) INTO bad_parity FROM (
        (SELECT * FROM ref_out EXCEPT ALL SELECT * FROM sift_out)
        UNION ALL
        (SELECT * FROM sift_out EXCEPT ALL SELECT * FROM ref_out)
    ) d;
    IF bad_parity <> 0 THEN
        RAISE EXCEPTION 'round 2: parity mismatch %', bad_parity;
    END IF;
    RAISE NOTICE 'round2_carry_ok';
END $$;

-- Unabsorbed deletes excised by base compaction must NOT carry stale projection parts.
DELETE FROM facts WHERE c1 < 50;
VACUUM (FREEZE) facts;
SELECT sift.merge('col_idx', true) IS NOT NULL AS merged;
SELECT status FROM sift.maintain('proj_a');

DO $$
DECLARE
    check_errs bigint;
    bad_parity bigint;
BEGIN
    SELECT count(*) INTO check_errs FROM sift.check('proj_a', true);
    IF check_errs <> 0 THEN
        RAISE EXCEPTION 'delete fallback: sift.check returned % problems', check_errs;
    END IF;

    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE ref_out ON COMMIT DROP AS
    SELECT c1, id, k1, v1 FROM facts WHERE c1 < 200 ORDER BY c1, id;

    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    PERFORM set_config('enable_seqscan', 'off', true);
    PERFORM set_config('enable_indexscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    CREATE TEMP TABLE sift_out ON COMMIT DROP AS
    SELECT c1, id, k1, v1 FROM facts WHERE c1 < 200 ORDER BY c1, id;

    SELECT count(*) INTO bad_parity FROM (
        (SELECT * FROM ref_out EXCEPT ALL SELECT * FROM sift_out)
        UNION ALL
        (SELECT * FROM sift_out EXCEPT ALL SELECT * FROM ref_out)
    ) d;
    IF bad_parity <> 0 THEN
        RAISE EXCEPTION 'delete fallback: parity mismatch %', bad_parity;
    END IF;
    RAISE NOTICE 'delete_fallback_ok';
END $$;

DROP TABLE base_parts;
DROP TABLE facts;
DROP EXTENSION pg_sift;
