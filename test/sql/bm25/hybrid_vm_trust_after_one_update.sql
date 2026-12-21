-- A single col_delta UPDATE anywhere in a sift_col partition must not
-- disable per-block visibility-map trust for the remaining all-visible rows
-- on a Sift Hybrid Scan.

LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE ents (
    id   int PRIMARY KEY,
    k1   text NOT NULL,
    body text NOT NULL,
    pad  text NOT NULL
);

INSERT INTO ents (id, k1, body, pad)
SELECT
    g,
    'v' || (1 + (g % 10)),
    CASE WHEN g % 8 = 0 THEN 'alpha common token ' || (g % 50)
         ELSE 'beta other token ' || (g % 50)
    END,
    repeat('x', 200)
FROM generate_series(1, 40000) g;

SET client_min_messages = warning;
CREATE INDEX ents_bm25 ON ents USING sift (body);
CREATE INDEX ents_col ON ents USING sift_col (id, k1) WITH (track_changes = id);
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) ents;

CREATE TEMP TABLE _baseline (buf bigint);
DO $$
DECLARE
    j json;
    b bigint;
    q text := $q$
        SELECT id FROM ents WHERE body @@> 'alpha' AND k1 <> 'v1'
    $q$;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;
    b := (j->0->'Plan'->>'Shared Hit Blocks')::bigint + (j->0->'Plan'->>'Shared Read Blocks')::bigint;
    INSERT INTO _baseline VALUES (b);
END $$;

UPDATE ents SET k1 = 'v9' WHERE id = 1;

-- Exact parity vs sift-off after the single col_delta UPDATE
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE res_on AS
SELECT id FROM ents WHERE body @@> 'alpha' AND k1 <> 'v1' ORDER BY id;

SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE res_off AS
SELECT id FROM ents WHERE body @@> 'alpha' AND k1 <> 'v1' ORDER BY id;

SELECT count(*) AS diff_cnt FROM (
    (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
    UNION ALL
    (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;
COMMIT;

-- Buffer bound check (EXPLAIN (SIFT) requires PG >= 18)
DO $$
DECLARE
    j         json;
    p_txt     text := '';
    ln        text;
    buf_clean bigint;
    buf_dirty bigint;
    q text := $q$
        SELECT id FROM ents WHERE body @@> 'alpha' AND k1 <> 'v1'
    $q$;
BEGIN
    SELECT buf INTO buf_clean FROM _baseline;
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q LOOP
            p_txt := p_txt || ln || E'\n';
        END LOOP;
        IF p_txt NOT LIKE '%Sift Hybrid Scan%' THEN
            RAISE EXCEPTION 'expected Sift Hybrid Scan:%', E'\n' || p_txt;
        END IF;
    END IF;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;
    buf_dirty := (j->0->'Plan'->>'Shared Hit Blocks')::bigint + (j->0->'Plan'->>'Shared Read Blocks')::bigint;
    IF buf_dirty > buf_clean * 2 + 50 THEN
        RAISE EXCEPTION '1-row col_delta UPDATE wiped VM on Sift Hybrid Scan (clean=% buffers -> dirty=% buffers)',
            buf_clean, buf_dirty;
    END IF;
END $$;

DROP TABLE ents;
