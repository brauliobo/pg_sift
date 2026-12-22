-- Format 2.5 Bit 58 (SIFT_F25_COL_LINEAGE_DIGEST): SEC_TRANSFORM_EVENT v2
-- per-granule attnum_bloom + per-column content digests eliminate false
-- derived-index dirtying on unrelated-column DML while preserving 100%
-- backward compatibility with v1 SEC_TRANSFORM_EVENT records.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;

CREATE TABLE f25_facts (
    id      bigint NOT NULL,
    ent_id  int    NOT NULL,
    dt      date   NOT NULL,
    c1      int    NOT NULL,
    val     int    NOT NULL,
    extra   text   NOT NULL
);

INSERT INTO f25_facts
SELECT
    g::bigint,
    1 + ((g - 1) % 256),
    DATE '2025-01-01' + ((g - 1) / 256),
    (g % 4),
    ((g * 7) % 100),
    'v0_' || (g % 100)
FROM generate_series(1, 65536) g; -- 8 granules so mixed DML dirties granule 0 while carrying granules 1..7 zero-copy
VACUUM (FREEZE, ANALYZE) f25_facts;

CREATE INDEX f25_col_idx ON f25_facts USING sift_col (id, ent_id, dt, c1, val, extra)
    WITH (key_order = 'dt, ent_id', preagg = 'off', track_changes = 'ctid');

CREATE INDEX f25_preagg_part ON f25_facts USING sift_preagg (ent_id, dt, c1)
    WITH (granularity = 'part', refresh = 'manual', measures = 'sum(val), count(val)');

CREATE INDEX f25_preagg_gran ON f25_facts USING sift_preagg (ent_id, dt, c1)
    WITH (granularity = 'granule', refresh = 'manual', measures = 'sum(val), count(val)');

CREATE FUNCTION pg_temp.assert_parity(tag text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    d1 bigint;
    d2 bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _sift_res ON COMMIT DROP AS
        SELECT ent_id, c1, sum(val) AS sval, count(val) AS cval
        FROM f25_facts
        WHERE dt BETWEEN DATE '2025-01-01' AND DATE '2025-02-28'
        GROUP BY ent_id, c1;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    CREATE TEMP TABLE _pg_res ON COMMIT DROP AS
        SELECT ent_id, c1, sum(val) AS sval, count(val) AS cval
        FROM f25_facts
        WHERE dt BETWEEN DATE '2025-01-01' AND DATE '2025-02-28'
        GROUP BY ent_id, c1;
    RESET sift.enable_agg;
    RESET sift.enable_scan;
    SELECT count(*) INTO d1 FROM (TABLE _sift_res EXCEPT ALL TABLE _pg_res) t;
    SELECT count(*) INTO d2 FROM (TABLE _pg_res EXCEPT ALL TABLE _sift_res) t;
    DROP TABLE _sift_res, _pg_res;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION '[%] parity mismatch: % / %', tag, d1, d2;
    END IF;
END $$;

CREATE TEMP TABLE _gens (
    col_before      bigint,
    col_after       bigint,
    pa_part_before  bigint,
    pa_part_after   bigint,
    pa_gran_before  bigint,
    pa_gran_after   bigint
);

INSERT INTO _gens (col_before, pa_part_before, pa_gran_before)
SELECT
    (SELECT part_gen FROM sift.parts('f25_col_idx') WHERE level = 2 LIMIT 1),
    (SELECT part_gen FROM sift.parts('f25_preagg_part') LIMIT 1),
    (SELECT part_gen FROM sift.parts('f25_preagg_gran') LIMIT 1);

-- 1. Update ONLY unrelated column `extra` on 2,000 rows in granule 0, then compact.
UPDATE f25_facts SET extra = 'u1_' || id WHERE id BETWEEN 1 AND 2000;
VACUUM (INDEX_CLEANUP ON) f25_facts;
SELECT busy, status FROM sift.maintain('f25_col_idx');

UPDATE _gens SET col_after = (SELECT part_gen FROM sift.parts('f25_col_idx') WHERE level = 2 LIMIT 1);
SELECT col_after <> col_before AS base_compacted FROM _gens;

-- 1a. Part-granularity preagg must carry payload zero-copy (same derived part_gen, 0 rescanned rows, low WAL).
SELECT sift.stats_reset();
DO $$
DECLARE
    j jsonb;
    wal_b bigint;
BEGIN
    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON)
        SELECT * FROM sift.maintain('f25_preagg_part')
    $q$ INTO j;
    wal_b := coalesce((j->0->'Plan'->>'WAL Bytes')::bigint, 0);
    IF wal_b > 4096 THEN
        RAISE EXCEPTION 'part preagg unrelated-col carry WAL too high: % bytes', wal_b;
    END IF;
END $$;
SELECT coalesce((SELECT value FROM sift.stats(local => true)
                 WHERE name = 'base_rows_rescanned'), 0) = 0 AS part_zero_rescan;

UPDATE _gens SET pa_part_after = (SELECT part_gen FROM sift.parts('f25_preagg_part') LIMIT 1);
SELECT pa_part_after = pa_part_before AS part_payload_carried_zero_copy FROM _gens;

-- 1b. Granule-granularity preagg must also carry payload zero-copy (same derived part_gen, 0 rescanned rows).
SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('f25_preagg_gran');
SELECT coalesce((SELECT value FROM sift.stats(local => true)
                 WHERE name = 'base_rows_rescanned'), 0) = 0 AS gran_zero_rescan;

UPDATE _gens SET pa_gran_after = (SELECT part_gen FROM sift.parts('f25_preagg_gran') LIMIT 1);
SELECT pa_gran_after = pa_gran_before AS gran_payload_carried_zero_copy FROM _gens;

SELECT pg_temp.assert_parity('after_unrelated_col_compaction');
SELECT count(*) AS part_check_problems FROM sift.check('f25_preagg_part', true);
SELECT count(*) AS gran_check_problems FROM sift.check('f25_preagg_gran', true);

-- 2. Mixed DML: relevant column `val` updated in granule 0, unrelated `extra` updated in granule 1.
--    Granule preagg must rescan ONLY granule 0 (<= 8,192 rows) and carry granules 1..7 zero-copy.
UPDATE f25_facts SET val = val + 3 WHERE id BETWEEN 1 AND 100;
UPDATE f25_facts SET extra = 'v2_' || id WHERE id BETWEEN 8200 AND 8500;
VACUUM (INDEX_CLEANUP ON) f25_facts;
SELECT busy, status FROM sift.maintain('f25_col_idx');

SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('f25_preagg_gran');
SELECT coalesce((SELECT value FROM sift.stats(local => true)
                 WHERE name = 'base_rows_rescanned'), 0) <= 8192 AS mixed_dml_one_granule_only;
SELECT busy, status FROM sift.maintain('f25_preagg_part');
SELECT pg_temp.assert_parity('after_mixed_dml');
SELECT count(*) AS part_check_after_mixed FROM sift.check('f25_preagg_part', true);
SELECT count(*) AS gran_check_after_mixed FROM sift.check('f25_preagg_gran', true);

-- 3. Backward compatibility: v1 SEC_TRANSFORM_EVENT written under sift.format_version = '2.3'
--    remains 100% readable and refreshable alongside v2 support.
SET sift.format_version = '2.3';
CREATE TABLE f25_legacy_facts (
    id      bigint NOT NULL,
    ent_id  int    NOT NULL,
    dt      date   NOT NULL,
    val     int    NOT NULL,
    extra   text   NOT NULL
);
INSERT INTO f25_legacy_facts
SELECT g::bigint, 1 + ((g - 1) % 64), DATE '2025-01-01' + ((g - 1) / 64), (g % 50), 'u0_' || (g % 10)
FROM generate_series(1, 16384) g;
VACUUM (FREEZE, ANALYZE) f25_legacy_facts;
CREATE INDEX f25_legacy_col ON f25_legacy_facts USING sift_col (id, ent_id, dt, val, extra)
    WITH (key_order = 'dt, ent_id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX f25_legacy_preagg ON f25_legacy_facts USING sift_preagg (ent_id, dt)
    WITH (granularity = 'granule', refresh = 'manual', measures = 'sum(val)');
UPDATE f25_legacy_facts SET extra = 'u1_' || id WHERE id BETWEEN 1 AND 500;
VACUUM (INDEX_CLEANUP ON) f25_legacy_facts;
SELECT busy, status FROM sift.maintain('f25_legacy_col');
RESET sift.format_version;
SELECT busy, status FROM sift.maintain('f25_legacy_preagg');
SELECT count(*) AS legacy_check_problems FROM sift.check('f25_legacy_preagg', true);

DROP TABLE f25_legacy_facts, f25_facts CASCADE;
DROP EXTENSION pg_sift;
