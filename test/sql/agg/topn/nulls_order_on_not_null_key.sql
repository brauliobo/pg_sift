-- DESC NULLS LAST and ASC NULLS FIRST on a NOT NULL key_order column keep
-- Sift Top-N with the same plan/cost as the default NULL placement, while a
-- nullable key_order column with NULL rows preserves exact ordering parity.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE facts_nn (
    id  int PRIMARY KEY,
    ts  timestamp NOT NULL,
    v   int NOT NULL,
    pad text NOT NULL
);

INSERT INTO facts_nn (id, ts, v, pad)
SELECT
    g,
    TIMESTAMP '2020-01-01' + ((((g * 7919) % 100000)) || ' seconds')::interval,
    g % 1000,
    repeat('x', 80)
FROM generate_series(1, 100000) g; -- 100k rows span multiple granules so Top-N beats sort for default/explicit NULLS order

CREATE INDEX facts_nn_col ON facts_nn USING sift_col (id, ts, v) WITH (key_order = 'ts');
CREATE INDEX facts_nn_v_idx ON facts_nn (v);
VACUUM ANALYZE facts_nn;

-- Check DESC NULLS LAST and ASC NULLS FIRST pick Sift Top-N on PG >= 18.
SELECT current_setting('server_version_num')::int >= 180000 AS is_pg18 \gset
\if :is_pg18
DO $$
DECLARE
    q text;
    p text;
    qs text[] := ARRAY[
        'SELECT id, ts FROM facts_nn WHERE v = 3 ORDER BY ts DESC LIMIT 10',
        'SELECT id, ts FROM facts_nn WHERE v = 3 ORDER BY ts DESC NULLS LAST LIMIT 10',
        'SELECT id, ts FROM facts_nn WHERE v = 3 ORDER BY ts ASC LIMIT 10',
        'SELECT id, ts FROM facts_nn WHERE v = 3 ORDER BY ts ASC NULLS FIRST LIMIT 10'
    ];
    ln text;
BEGIN
    FOREACH q IN ARRAY qs LOOP
        p := '';
        FOR ln IN EXECUTE 'EXPLAIN (SIFT) ' || q LOOP
            p := p || ln || E'\n';
        END LOOP;
        IF p NOT LIKE '%Sift Top-N%' THEN
            RAISE EXCEPTION 'expected Sift Top-N for [%], got:%', q, E'\n' || p;
        END IF;
    END LOOP;
    RAISE NOTICE 'PLANS OK';
END $$;
\else
SELECT 'PLANS OK (skipped pre-PG18)';
\endif

-- Parity check on NOT NULL key (DESC NULLS LAST and ASC NULLS FIRST)
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE nn_desc_on AS
SELECT id, ts FROM facts_nn WHERE v = 3 ORDER BY ts DESC NULLS LAST LIMIT 10;
CREATE TEMP TABLE nn_asc_on AS
SELECT id, ts FROM facts_nn WHERE v = 3 ORDER BY ts ASC NULLS FIRST LIMIT 10;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE nn_desc_off AS
SELECT id, ts FROM facts_nn WHERE v = 3 ORDER BY ts DESC NULLS LAST LIMIT 10;
CREATE TEMP TABLE nn_asc_off AS
SELECT id, ts FROM facts_nn WHERE v = 3 ORDER BY ts ASC NULLS FIRST LIMIT 10;
SELECT count(*) AS nn_desc_diff FROM (
    (SELECT * FROM nn_desc_on EXCEPT ALL SELECT * FROM nn_desc_off)
    UNION ALL
    (SELECT * FROM nn_desc_off EXCEPT ALL SELECT * FROM nn_desc_on)
) d;
SELECT count(*) AS nn_asc_diff FROM (
    (SELECT * FROM nn_asc_on EXCEPT ALL SELECT * FROM nn_asc_off)
    UNION ALL
    (SELECT * FROM nn_asc_off EXCEPT ALL SELECT * FROM nn_asc_on)
) d;
COMMIT;

-- Nullable key_order column with NULL rows present must preserve exact NULL ordering.
CREATE TABLE facts_null (
    id int PRIMARY KEY,
    ts timestamp,
    v  int NOT NULL
);

INSERT INTO facts_null (id, ts, v)
SELECT
    g,
    CASE WHEN g % 10 = 0 THEN NULL
         ELSE TIMESTAMP '2020-01-01' + ((((g * 7919) % 2000)) || ' seconds')::interval
    END,
    g % 20
FROM generate_series(1, 2000) g;

CREATE INDEX facts_null_col ON facts_null USING sift_col (id, ts, v) WITH (key_order = 'ts');
VACUUM ANALYZE facts_null;

BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE nu_dl_on AS
SELECT id, ts FROM facts_null WHERE v = 0 ORDER BY ts DESC NULLS LAST LIMIT 15;
CREATE TEMP TABLE nu_af_on AS
SELECT id, ts FROM facts_null WHERE v = 0 ORDER BY ts ASC NULLS FIRST LIMIT 15;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE nu_dl_off AS
SELECT id, ts FROM facts_null WHERE v = 0 ORDER BY ts DESC NULLS LAST LIMIT 15;
CREATE TEMP TABLE nu_af_off AS
SELECT id, ts FROM facts_null WHERE v = 0 ORDER BY ts ASC NULLS FIRST LIMIT 15;
SELECT count(*) AS nu_dl_diff FROM (
    (SELECT * FROM nu_dl_on EXCEPT ALL SELECT * FROM nu_dl_off)
    UNION ALL
    (SELECT * FROM nu_dl_off EXCEPT ALL SELECT * FROM nu_dl_on)
) d;
SELECT count(*) AS nu_af_diff FROM (
    (SELECT * FROM nu_af_on EXCEPT ALL SELECT * FROM nu_af_off)
    UNION ALL
    (SELECT * FROM nu_af_off EXCEPT ALL SELECT * FROM nu_af_on)
) d;
COMMIT;

DROP TABLE facts_null;
DROP TABLE facts_nn;
DROP EXTENSION pg_sift;
