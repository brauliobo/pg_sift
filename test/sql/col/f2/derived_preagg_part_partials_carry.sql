\set ON_ERROR_STOP on
\pset pager off
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE SCHEMA part_partials_carry;
SET search_path = part_partials_carry, public;

CREATE TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    ts date NOT NULL,
    c1 int NOT NULL,
    v1 double precision NOT NULL
) WITH (autovacuum_enabled = false);

-- 12 full 8,192-row granules = 98,304 rows in one L2 part.
INSERT INTO facts
SELECT g,
       1 + (g - 1) / 8192,
       date '2024-01-01' + (g % 365),
       g % 257,
       (g % 100)::double precision
FROM generate_series(1, 98304) g; -- 12 granules (8192 rows each) for part-partials carry

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX col_idx ON facts USING sift_col (id, k1, ts, c1, v1)
    WITH (key_order = 'k1, ts', preagg = 'off', track_changes = 'ctid');
SELECT sift.merge('col_idx', true) \g /dev/null

CREATE INDEX preagg_a ON facts USING sift_preagg (k1, ts)
    WITH (base = col_idx, measures = 'count(*), count(distinct c1), min(v1), max(v1)',
          granularity = 'part', refresh = 'manual');

CREATE TEMP TABLE base_parts AS
SELECT part_gen, bytes, granules FROM sift.parts('preagg_a');

CREATE FUNCTION pg_temp.assert_parity(tag text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    check_errs bigint;
    bad_parity bigint;
BEGIN
    SELECT count(*) INTO check_errs FROM sift.check('preagg_a', true);
    IF check_errs <> 0 THEN
        RAISE EXCEPTION '%: sift.check(preagg_a, true) returned % problems', tag, check_errs;
    END IF;

    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE ref_out ON COMMIT DROP AS
    SELECT k1, ts, count(*) AS cnt, count(distinct c1) AS dc1,
           min(v1) AS mn_val1, max(v1) AS mx_val1
    FROM facts GROUP BY 1, 2;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    PERFORM set_config('enable_nestloop', 'off', true);
    PERFORM set_config('enable_indexscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    CREATE TEMP TABLE sift_out ON COMMIT DROP AS
    SELECT k1, ts, count(*) AS cnt, count(distinct c1) AS dc1,
           min(v1) AS mn_val1, max(v1) AS mx_val1
    FROM facts GROUP BY 1, 2;

    SELECT count(*) INTO bad_parity FROM (
        (SELECT * FROM ref_out EXCEPT ALL SELECT * FROM sift_out)
        UNION ALL
        (SELECT * FROM sift_out EXCEPT ALL SELECT * FROM ref_out)
    ) d;
    DROP TABLE ref_out, sift_out;
    IF bad_parity <> 0 THEN
        RAISE EXCEPTION '%: parity mismatch: % rows', tag, bad_parity;
    END IF;
END $$;

SELECT pg_temp.assert_parity('initial');

-- Round 1: delete 1 row in granule 0; 11 clean granules must be carried zero-copy.
DELETE FROM facts WHERE id = 1;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('preagg_a') \g /dev/null

SELECT
    coalesce(sum(total) FILTER (WHERE resource_id = 'rows.copied'), 0) = 0 AS zero_copied,
    coalesce(sum(total) FILTER (WHERE resource_id = 'rows.carried'), 0) >= 90112 AS clean_carried,
    coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0) = 1 AS one_decoded,
    coalesce(sum(total) FILTER (WHERE resource_id = 'payload.bytes.written'), 0) <= (SELECT sum(bytes) / 4 FROM base_parts) AS small_write,
    (SELECT count(*) FROM sift.parts('preagg_a') p JOIN base_parts b ON b.part_gen = p.part_gen) = 1 AS prior_preserved
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate';

SELECT pg_temp.assert_parity('after_dv_1');

-- No-op maintain must decode and copy zero rows.
SELECT sift.maintain('preagg_a') \g /dev/null
SELECT
    coalesce(sum(total) FILTER (WHERE resource_id = 'rows.copied'), 0) = 0 AS noop_copied,
    coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0) = 0 AS noop_decoded,
    coalesce(sum(total) FILTER (WHERE resource_id = 'payload.bytes.written'), 0) = 0 AS noop_written
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate';

-- Round 2: delete 1 row in granule 1; still carries clean slices (shadowed share reaches 2/12 = 16.7% >= 15%).
DELETE FROM facts WHERE id = 8193;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('preagg_a') \g /dev/null

SELECT
    coalesce(sum(total) FILTER (WHERE resource_id = 'rows.copied'), 0) = 0 AS round2_zero_copied,
    coalesce(sum(total) FILTER (WHERE resource_id = 'rows.carried'), 0) >= 81920 AS round2_carried,
    coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0) = 1 AS round2_one_decoded
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate';

SELECT pg_temp.assert_parity('after_dv_2');

-- Round 3: delete 1 row in granule 2; repack triggers once shadowed share >= 15%, consolidating back to 1 part.
DELETE FROM facts WHERE id = 16385;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('preagg_a') \g /dev/null

SELECT count(*) = 1 AS repacked_to_one_part FROM sift.parts('preagg_a');
SELECT pg_temp.assert_parity('after_repack');

DROP SCHEMA part_partials_carry CASCADE;
DROP EXTENSION pg_sift;
