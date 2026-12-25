\set ON_ERROR_STOP on
\pset pager off
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;

CREATE EXTENSION pg_sift;

CREATE SCHEMA disjoint_append_relink;
SET search_path = disjoint_append_relink, public;

CREATE TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    ts date NOT NULL,
    c1 int NOT NULL,
    v1 double precision NOT NULL
) WITH (autovacuum_enabled = false);

-- 12 full 8,192-row granules = 98,304 rows across keys 1..12.
INSERT INTO facts
SELECT g,
       1 + (g - 1) / 8192,
       date '2024-01-01' + (g % 60),
       g % 257,
       (g % 100)::double precision
FROM generate_series(1, 98304) g; -- 12 granules (8192 rows each) for multi-part compaction relink

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX col_idx ON facts USING sift_col (id, k1, ts, c1, v1)
    WITH (key_order = 'k1, ts', preagg = 'off');
SELECT count(*) >= 0 AS merged FROM (SELECT sift.merge('col_idx', true)) s;

CREATE INDEX preagg_a ON facts USING sift_preagg (k1, ts, c1)
    WITH (base = col_idx, measures = 'count(*), sum(v1), avg(v1)', granularity = 'granule');

CREATE TEMP TABLE base_parts AS
SELECT part_gen, bytes, granules FROM sift.parts('preagg_a');

-- Append 1 row at a disjoint tail key (k1 = 13); granules 0..11 stay exact from the prior L2 part.
INSERT INTO facts VALUES (999999, 13, date '2024-01-01', 0, 10.0);
SELECT count(*) >= 0 AS promoted FROM (SELECT sift.promote('col_idx')) s;
SELECT count(*) >= 0 AS merged FROM (SELECT sift.merge('col_idx', true)) s;

DO $$
DECLARE
    full_bytes      bigint;
    new_part_bytes  bigint;
    rows_copied     bigint;
    rows_carried    bigint;
    decoded_gran    bigint;
    preserved_gens  int;
    check_errs      bigint;
    bad_parity      bigint;
BEGIN
    SELECT sum(bytes)::bigint INTO full_bytes FROM base_parts;

    PERFORM sift.maintain('preagg_a');

    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'rows.copied'), 0)::bigint,
           coalesce(sum(total) FILTER (WHERE resource_id = 'rows.carried'), 0)::bigint,
           coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0)::bigint
      INTO rows_copied, rows_carried, decoded_gran
      FROM sift.resource_usage()
     WHERE source = 'last' AND scope = 'aggregate';

    SELECT count(*)::int INTO preserved_gens
      FROM sift.parts('preagg_a') p
      JOIN base_parts b ON b.part_gen = p.part_gen;

    SELECT coalesce(sum(p.bytes), 0)::bigint INTO new_part_bytes
      FROM sift.parts('preagg_a') p
     WHERE NOT EXISTS (SELECT 1 FROM base_parts b WHERE b.part_gen = p.part_gen);

    SELECT count(*) INTO check_errs FROM sift.check('preagg_a', true);
    IF check_errs <> 0 THEN
        RAISE EXCEPTION 'sift.check(preagg_a, true) returned % problems', check_errs;
    END IF;

    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE ref_out ON COMMIT DROP AS
    SELECT k1, ts, c1, count(*) AS cnt, sum(v1)::numeric(20,4) AS s_val1
    FROM facts GROUP BY 1, 2, 3;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    PERFORM set_config('enable_nestloop', 'off', true);
    PERFORM set_config('enable_indexscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    CREATE TEMP TABLE sift_out ON COMMIT DROP AS
    SELECT k1, ts, c1, count(*) AS cnt, sum(v1)::numeric(20,4) AS s_val1
    FROM facts GROUP BY 1, 2, 3;

    SELECT count(*) INTO bad_parity FROM (
        (SELECT * FROM ref_out EXCEPT ALL SELECT * FROM sift_out)
        UNION ALL
        (SELECT * FROM sift_out EXCEPT ALL SELECT * FROM ref_out)
    ) d;
    IF bad_parity <> 0 THEN
        RAISE EXCEPTION 'bidirectional EXCEPT ALL parity mismatch: % rows', bad_parity;
    END IF;

    IF rows_copied <> 0 OR rows_carried < 98304 OR preserved_gens < 2 OR
       decoded_gran > 1 OR new_part_bytes > full_bytes / 10 THEN
        RAISE EXCEPTION 'disjoint append relink failed: rows_copied=%, rows_carried=%, preserved_gens=%, decoded_gran=%, new_part_bytes=% vs full_bytes=%',
            rows_copied, rows_carried, preserved_gens, decoded_gran, new_part_bytes, full_bytes;
    END IF;
END $$;

SELECT 'ok' AS disjoint_append_status;

DROP SCHEMA disjoint_append_relink CASCADE;
DROP EXTENSION pg_sift;
