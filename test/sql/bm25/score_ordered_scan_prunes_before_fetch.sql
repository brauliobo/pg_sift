-- Ordered scan / aggregate reading sift.score(ctid) must not heap-fetch every
-- BM25 match before zone-map pruning when the document text is not needed for
-- recheck; visibility is deferred to the downstream scan for surviving rows.

LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE ents (
    id         int PRIMARY KEY,
    body       text NOT NULL,
    updated_at timestamp NOT NULL,
    pad        text NOT NULL
);

INSERT INTO ents (id, body, updated_at, pad)
SELECT
    g,
    'common token ' || (g % 50),
    TIMESTAMP '2020-01-01' + (g || ' seconds')::interval,
    repeat('x', 200)
FROM generate_series(1, 40000) g;

SET client_min_messages = warning;
CREATE INDEX ents_bm25 ON ents USING sift (body);
CREATE INDEX ents_col ON ents USING sift_col (id, updated_at) WITH (key_order = 'updated_at');
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) ents;

-- 1. Parity check on frozen (all-visible) table vs sift-off
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE res_on AS
SELECT id, updated_at
FROM ents
WHERE body @@> 'common'
ORDER BY updated_at DESC, sift.score(ctid) DESC
LIMIT 10;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE res_off AS
SELECT id, updated_at
FROM ents
WHERE body @@> 'common'
ORDER BY updated_at DESC, sift.score(ctid) DESC
LIMIT 10;

DO $$
DECLARE
    diff_cnt int;
BEGIN
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
        UNION ALL
        (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'frozen parity failed: % differing rows', diff_cnt;
    END IF;
    RAISE NOTICE 'frozen parity ok';
END $$;
COMMIT;

-- 2. Buffer bound: reading sift.score(ctid) on a frozen table must not fetch all 40,000 heap rows
DO $$
DECLARE
    has_sift_opt boolean := current_setting('server_version_num')::int >= 180000;
    j_no  json;
    j_sc  json;
    p_sc  text := '';
    ln    text;
    b_no  bigint;
    b_sc  bigint;
    q_no  text := $q$
        SELECT id, updated_at
        FROM ents
        WHERE body @@> 'common'
        ORDER BY updated_at DESC
        LIMIT 10
    $q$;
    q_sc  text := $q$
        SELECT id, updated_at, sift.score(ctid)
        FROM ents
        WHERE body @@> 'common'
        ORDER BY updated_at DESC, sift.score(ctid) DESC
        LIMIT 10
    $q$;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q_no INTO j_no;
    FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS' ||
                      CASE WHEN has_sift_opt THEN ', SIFT' ELSE '' END ||
                      ') ' || q_sc LOOP
        p_sc := p_sc || ln || E'\n';
    END LOOP;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q_sc INTO j_sc;

    b_no := (j_no->0->'Plan'->>'Shared Hit Blocks')::bigint +
            (j_no->0->'Plan'->>'Shared Read Blocks')::bigint;
    b_sc := (j_sc->0->'Plan'->>'Shared Hit Blocks')::bigint +
            (j_sc->0->'Plan'->>'Shared Read Blocks')::bigint;

    RAISE NOTICE 'buffers bounded: %', (b_sc <= b_no * 3 + 100);
    IF p_sc NOT LIKE '%Sift Ordered Scan%' THEN
        RAISE EXCEPTION 'expected Sift Ordered Scan:%', E'\n' || p_sc;
    END IF;
    IF b_sc > b_no * 3 + 100 THEN
        RAISE EXCEPTION 'unbounded heap fetch before zone pruning (without=%, with=%):%',
            b_no, b_sc, E'\n' || p_sc;
    END IF;
END $$;

-- 3. Parity on non-frozen pages with dead, updated, and aborted rows
DELETE FROM ents WHERE id >= 39995;
UPDATE ents SET updated_at = updated_at + interval '100 years' WHERE id IN (10, 20);
UPDATE ents SET body = 'other token' WHERE id = 39994;

BEGIN;
INSERT INTO ents (id, body, updated_at, pad)
VALUES (40001, 'common aborted', TIMESTAMP '2099-01-01', repeat('x', 200));
UPDATE ents SET body = 'common aborted update' WHERE id = 39993;
DELETE FROM ents WHERE id = 39992;
ROLLBACK;

BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE dirty_on AS
SELECT id, updated_at
FROM ents
WHERE body @@> 'common'
ORDER BY updated_at DESC, sift.score(ctid) DESC
LIMIT 15;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE dirty_off AS
SELECT id, updated_at
FROM ents
WHERE body @@> 'common'
ORDER BY updated_at DESC, sift.score(ctid) DESC
LIMIT 15;

DO $$
DECLARE
    diff_cnt int;
BEGIN
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM dirty_on EXCEPT ALL SELECT * FROM dirty_off)
        UNION ALL
        (SELECT * FROM dirty_off EXCEPT ALL SELECT * FROM dirty_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'dirty parity failed: % differing rows', diff_cnt;
    END IF;
    RAISE NOTICE 'dirty parity ok';
END $$;
COMMIT;

DROP TABLE ents;
