\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET jit = off;

CREATE SCHEMA rc9_mvcc;
SET search_path = rc9_mvcc, public;

SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
    current_database(), current_user, current_setting('port'),
    split_part(current_setting('unix_socket_directories'), ',', 1))) \g /dev/null
SELECT dblink_exec('writer', 'SET sift.async_maintenance = off; SET search_path = rc9_mvcc, public;') \g /dev/null

CREATE TABLE ticks (
    seq integer PRIMARY KEY,
    device integer NOT NULL,
    tick date NOT NULL,
    band integer NOT NULL,
    extra integer NOT NULL DEFAULT 0,
    readings jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE channels (
    band integer,
    wire text,
    label text NOT NULL,
    PRIMARY KEY (band, wire)
);

INSERT INTO channels VALUES
    (0, 'a', 'north'), (1, 'a', 'south'), (2, 'a', 'east'), (3, 'a', 'west'),
    (0, 'b', 'south'), (1, 'b', 'north'), (2, 'b', 'west'), (3, 'b', 'east');

INSERT INTO ticks (seq, device, tick, band, readings)
SELECT i,
       i % 8,
       make_date(2021 + (i / 8) % 3, 2, 1) + (i / 24) % 59,
       (i / 1416) % 2,
       jsonb_build_object('a', i % 17, 'b', i % 19)
FROM generate_series(0, 24575) i;

VACUUM (FREEZE, ANALYZE) ticks, channels;

CREATE INDEX ticks_col ON ticks USING sift_col (seq, device, tick, band, extra, readings)
WITH (key_order='device, tick', paths='readings.* float8', preagg='off', track_changes='seq');

CREATE INDEX ticks_month ON ticks USING sift_preagg (device, date_trunc('month', tick::timestamp), band)
WITH (base='ticks_col', unnest='readings.*', measures='avg(value), count(value)', refresh='manual', granularity='granule');

CREATE INDEX ticks_day ON ticks USING sift_preagg (device, tick, band)
WITH (base='ticks_col', unnest='readings.*', measures='avg(value), count(value)', refresh='manual', granularity='granule');

CREATE FUNCTION pg_temp.probe(y integer, aligned boolean)
RETURNS TABLE (idx text, stored integer, scanned integer, misses bigint, parity boolean)
LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        SELECT t.device, c.label, count(*) AS n, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS reading
        FROM ticks t CROSS JOIN LATERAL jsonb_each(t.readings) r
        LEFT JOIN channels c ON c.band = t.band AND c.wire = r.key
        WHERE t.tick >= %L::date AND t.tick <= %L::date
        GROUP BY 1, 2
    $q$, make_date(y, 2, CASE WHEN aligned THEN 1 ELSE 11 END),
         make_date(y, 3, CASE WHEN aligned THEN 1 ELSE 11 END) - 1);
    j jsonb;
    node jsonb;
    prev bigint;
    acc_rows text;
    ref_rows text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    SELECT coalesce(sum(units), 0) INTO prev FROM sift.col_rollup_misses() WHERE rel = 'ticks_col'::regclass;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) ' || q INTO j;
    node := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    IF node IS NULL THEN RAISE EXCEPTION 'no aggregate plan'; END IF;
    idx := node->>'Derived Index';
    stored := coalesce((node #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0);
    scanned := coalesce((node #>> '{Sift,Granules,Scanned}')::int, 0);
    SELECT coalesce(sum(units), 0) - prev INTO misses FROM sift.col_rollup_misses() WHERE rel = 'ticks_col'::regclass;

    EXECUTE format('SELECT string_agg(format(''%%s:%%s:%%s:%%s'', device, coalesce(label, ''<null>''), n, reading), '';'' ORDER BY device, label NULLS LAST) FROM (%s) s', q) INTO acc_rows;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE format('SELECT string_agg(format(''%%s:%%s:%%s:%%s'', device, coalesce(label, ''<null>''), n, reading), '';'' ORDER BY device, label NULLS LAST) FROM (%s) s', q) INTO ref_rows;
    parity := (acc_rows IS NOT NULL AND acc_rows = ref_rows);
    RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.maintain_rescanned(idx regclass) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    before_rows bigint;
    after_rows bigint;
BEGIN
    SELECT coalesce(value, 0) INTO before_rows
    FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
    IF (SELECT busy FROM sift.maintain(idx)) IS DISTINCT FROM false THEN
        RAISE EXCEPTION 'maintain busy on %', idx;
    END IF;
    SELECT coalesce(value, 0) INTO after_rows
    FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
    RETURN after_rows - before_rows;
END $$;

-- 1. Initial clean state: 6/6 stored granules for both monthly and daily cubes
SELECT 'initial',
       bool_and(idx = CASE WHEN aligned THEN 'ticks_month' ELSE 'ticks_day' END) AS idx_ok,
       bool_and(stored = 6 AND scanned = 0 AND misses = 0 AND parity) AS all_stored
FROM (VALUES (2021), (2022), (2023)) yrs(y)
CROSS JOIN (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(y, aligned);

-- 2. Sparse 3-row edit hitting 2 of 6 granules
UPDATE ticks SET band = band + 1 WHERE seq IN (361, 369, 377);

SELECT 'patched_lag', relation::text, dirty_granules
FROM sift.status()
WHERE relation IN ('ticks_day'::regclass, 'ticks_month'::regclass)
ORDER BY relation::text;

SELECT 'patched_read',
       bool_and(idx = CASE WHEN aligned THEN 'ticks_month' ELSE 'ticks_day' END) AS idx_ok,
       bool_and(stored = 6 AND scanned = 0 AND misses = 0 AND parity) AS live_overlay
FROM (VALUES (2021), (2022), (2023)) yrs(y)
CROSS JOIN (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(y, aligned);

-- 3. Derived maintenance: bounded dirty work (<= 2 granules = 8192 rows), 0 dirty after
SELECT 'refresh_bounded',
       pg_temp.maintain_rescanned('ticks_month') BETWEEN 1 AND 8192 AS month_bounded,
       pg_temp.maintain_rescanned('ticks_day') BETWEEN 1 AND 8192 AS day_bounded;

SELECT 'refreshed_lag', relation::text, dirty_granules
FROM sift.status()
WHERE relation IN ('ticks_day'::regclass, 'ticks_month'::regclass)
ORDER BY relation::text;

-- Post-refresh (BEFORE VACUUM): all 6/6 stored granules reused, 0 granule_skipped!
SELECT 'refreshed_read',
       bool_and(idx = CASE WHEN aligned THEN 'ticks_month' ELSE 'ticks_day' END) AS idx_ok,
       bool_and(stored = 6 AND scanned = 0 AND misses = 0 AND parity) AS all_stored
FROM (VALUES (2021), (2022), (2023)) yrs(y)
CROSS JOIN (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(y, aligned);

SELECT 'no_granule_skipped',
       coalesce((SELECT units FROM sift.col_rollup_misses() WHERE rel = 'ticks_col'::regclass AND reason = 'granule_skipped'), 0) = 0;

-- 4. No-op refresh (while SIFT_DERIVED_BATCH_CD is active) does zero work and keeps 6/6 reusable
CREATE TEMP TABLE parts_before AS
SELECT 'ticks_month' AS idx, part_gen FROM sift.parts('ticks_month')
UNION ALL
SELECT 'ticks_day' AS idx, part_gen FROM sift.parts('ticks_day');

SELECT 'noop_refresh',
       pg_temp.maintain_rescanned('ticks_month') = 0 AS month_zero,
       pg_temp.maintain_rescanned('ticks_day') = 0 AS day_zero,
       NOT EXISTS (
           (SELECT 'ticks_month' AS idx, part_gen FROM sift.parts('ticks_month')
            UNION ALL
            SELECT 'ticks_day' AS idx, part_gen FROM sift.parts('ticks_day'))
           EXCEPT TABLE parts_before
       ) AS parts_unchanged;

-- Irrelevant column edit (extra is not in preagg inputs): 0 dirty, 0 rescanned, 6/6 reusable
UPDATE ticks SET extra = extra + 1 WHERE seq IN (10, 5000);
SELECT 'irrelevant_edit',
       (SELECT sum(dirty_granules) FROM sift.status() WHERE relation IN ('ticks_day'::regclass, 'ticks_month'::regclass)) = 0 AS zero_dirty,
       pg_temp.maintain_rescanned('ticks_month') = 0 AS month_zero,
       pg_temp.maintain_rescanned('ticks_day') = 0 AS day_zero,
       (SELECT bool_and(stored = 6 AND scanned = 0 AND parity)
        FROM (VALUES (false), (true)) b(aligned)
        CROSS JOIN LATERAL pg_temp.probe(2021, aligned)) AS all_stored;
DROP TABLE parts_before;

-- 5a. MVCC REPEATABLE READ isolation: older snapshot must NOT see committed UPDATE + refresh
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SELECT 'rr_before',
       bool_and(stored = 6 AND scanned = 0 AND parity) AS all_stored
FROM (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(2022, aligned);

-- Concurrent writer commits a new sparse update and refreshes both cubes
SELECT dblink_exec('writer', 'UPDATE ticks SET band = band + 1, readings = jsonb_build_object(''a'', 987654, ''b'', 123456) WHERE seq IN (361, 369, 377)') \g /dev/null
SELECT dblink_exec('writer', 'DO $$ BEGIN PERFORM sift.maintain(''ticks_month''); PERFORM sift.maintain(''ticks_day''); END $$') \g /dev/null

-- Older REPEATABLE READ snapshot MUST fall back for the 2 updated granules and match PG seqscan!
SELECT 'rr_after_concurrent_refresh',
       bool_and(stored = 4 AND scanned = 2 AND parity) AS mvcc_isolated
FROM (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(2022, aligned);
COMMIT;

-- Fresh snapshot after COMMIT sees the refreshed cubes at 6/6 stored!
SELECT 'fresh_after_rr',
       bool_and(stored = 6 AND scanned = 0 AND parity) AS all_stored
FROM (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(2022, aligned);

-- 5b. Uncommitted concurrent writer must NOT leak into reader's snapshot
SELECT dblink_exec('writer', 'BEGIN; UPDATE ticks SET band = band + 1 WHERE seq IN (361, 369, 377);') \g /dev/null
SELECT 'uncommitted_writer_isolated',
       bool_and(stored = 6 AND scanned = 0 AND parity) AS all_stored
FROM (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(2023, aligned);
SELECT dblink_exec('writer', 'ROLLBACK;') \g /dev/null

-- 5c. Own-transaction uncommitted UPDATE and DELETE of already-patched row must stay exact
BEGIN;
UPDATE ticks SET band = band + 1 WHERE seq = 361;
SELECT 'own_uncommitted_update',
       bool_and(stored = 5 AND scanned = 1 AND parity) AS own_update_exact
FROM (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(2021, aligned);

DELETE FROM ticks WHERE seq = 361;
SELECT 'own_uncommitted_delete_patched_row',
       bool_and(scanned >= 1 AND parity) AS own_delete_exact
FROM (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(2021, aligned);
ROLLBACK;

SELECT 'after_rollback',
       bool_and(stored = 6 AND scanned = 0 AND parity) AS all_stored
FROM (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(2021, aligned);

-- 6. Post-VACUUM settlement keeps 6/6 stored and exact parity
VACUUM (FREEZE, ANALYZE) ticks;
SELECT sift.maintain('ticks_month') \g /dev/null
SELECT sift.maintain('ticks_day') \g /dev/null
SELECT 'settled',
       bool_and(stored = 6 AND scanned = 0 AND misses = 0 AND parity) AS all_stored
FROM (VALUES (2021), (2022), (2023)) yrs(y)
CROSS JOIN (VALUES (false), (true)) b(aligned)
CROSS JOIN LATERAL pg_temp.probe(y, aligned);

SELECT dblink_disconnect('writer') \g /dev/null
DROP FUNCTION pg_temp.probe(integer, boolean), pg_temp.maintain_rescanned(regclass);
DROP SCHEMA rc9_mvcc CASCADE;
DROP EXTENSION dblink, pg_sift_test, pg_sift;
