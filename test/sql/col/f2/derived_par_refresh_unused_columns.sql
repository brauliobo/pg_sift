\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET jit = off;
CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
    LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
CREATE FUNCTION pg_temp.parity() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    diff bigint;
BEGIN
    SET LOCAL sift.agg_force = on;
    CREATE TEMP TABLE sift_res ON COMMIT DROP AS SELECT entity_id, grp, count(e.value::float8) AS c, sum(e.value::float8) AS s
        FROM samples CROSS JOIN LATERAL jsonb_each_text(ratings) e GROUP BY 1, 2;
    SET LOCAL sift.agg_force = off;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_bitmapscan = off;
    CREATE TEMP TABLE pg_res ON COMMIT DROP AS SELECT entity_id, grp, count(e.value::float8) AS c, sum(e.value::float8) AS s
        FROM samples CROSS JOIN LATERAL jsonb_each_text(ratings) e GROUP BY 1, 2;
    SELECT count(*) INTO diff FROM ((TABLE sift_res EXCEPT ALL TABLE pg_res) UNION ALL (TABLE pg_res EXCEPT ALL TABLE sift_res)) d;
    DROP TABLE sift_res, pg_res;
    RETURN diff = 0;
END $$;

CREATE TEMP TABLE claims (pad int, more bool, done bool, base_bytes numeric, parts bigint, dead numeric);

\set pad 18
\ir test/common/sql/col/f2/padded_refresh.sql
\set pad 38
\ir test/common/sql/col/f2/padded_refresh.sql
SELECT 'wider base', w.base_bytes > 2 * n.base_bytes FROM claims n, claims w WHERE n.pad = 18 AND w.pad = 38;
SELECT pad, dead, done AND NOT more, parts FROM claims ORDER BY pad;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
