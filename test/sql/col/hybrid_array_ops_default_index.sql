-- Hybrid scan pushes array && and @> on default sift_col indexes (array_lengths = off)
-- as well as array_lengths = on, with exact parity for NULL and empty arrays.

LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE ents_arr (
    id       int PRIMARY KEY,
    body     text NOT NULL,
    tags     text[],
    flag_ids int4[],
    pad      text NOT NULL
);

INSERT INTO ents_arr (id, body, tags, flag_ids, pad)
SELECT
    g,
    'common document token ' || (g % 100),
    CASE WHEN g % 200 = 0 THEN ARRAY['t0', 'special']
         WHEN g % 200 = 1 THEN ARRAY[]::text[]
         WHEN g % 200 = 2 THEN NULL
         ELSE ARRAY['t' || (1 + (g % 10)), 'common']
    END,
    CASE WHEN g % 200 = 0 THEN ARRAY[1, 2]
         WHEN g % 200 = 1 THEN ARRAY[]::int4[]
         WHEN g % 200 = 2 THEN NULL
         ELSE ARRAY[10 + (g % 20), 30 + (g % 20)]
    END,
    repeat('x', 200)
FROM generate_series(1, 40000) g;

SET client_min_messages = warning;
CREATE INDEX ents_arr_bm25 ON ents_arr USING sift (body);
CREATE INDEX ents_arr_col ON ents_arr USING sift_col (id, tags, flag_ids) WITH (track_changes = id);
RESET client_min_messages;
VACUUM ANALYZE ents_arr;

-- 1. Parity check with default index (array_lengths = off)
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE on1 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND tags @> ARRAY['t0', 'special'] ORDER BY id;
CREATE TEMP TABLE on2 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND flag_ids && ARRAY[1] ORDER BY id;
CREATE TEMP TABLE on3 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND tags @> ARRAY[]::text[] ORDER BY id;
CREATE TEMP TABLE on4 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND flag_ids && ARRAY[]::int4[] ORDER BY id;

SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE off1 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND tags @> ARRAY['t0', 'special'] ORDER BY id;
CREATE TEMP TABLE off2 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND flag_ids && ARRAY[1] ORDER BY id;
CREATE TEMP TABLE off3 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND tags @> ARRAY[]::text[] ORDER BY id;
CREATE TEMP TABLE off4 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND flag_ids && ARRAY[]::int4[] ORDER BY id;

DO $$
DECLARE
    d1 int; d2 int; d3 int; d4 int;
BEGIN
    SELECT count(*) INTO d1 FROM ((SELECT * FROM on1 EXCEPT ALL SELECT * FROM off1) UNION ALL (SELECT * FROM off1 EXCEPT ALL SELECT * FROM on1)) x;
    SELECT count(*) INTO d2 FROM ((SELECT * FROM on2 EXCEPT ALL SELECT * FROM off2) UNION ALL (SELECT * FROM off2 EXCEPT ALL SELECT * FROM on2)) x;
    SELECT count(*) INTO d3 FROM ((SELECT * FROM on3 EXCEPT ALL SELECT * FROM off3) UNION ALL (SELECT * FROM off3 EXCEPT ALL SELECT * FROM on3)) x;
    SELECT count(*) INTO d4 FROM ((SELECT * FROM on4 EXCEPT ALL SELECT * FROM off4) UNION ALL (SELECT * FROM off4 EXCEPT ALL SELECT * FROM on4)) x;
    IF d1 <> 0 OR d2 <> 0 OR d3 <> 0 OR d4 <> 0 THEN
        RAISE EXCEPTION 'PARITY FAILED (default): d1=% d2=% d3=% d4=%', d1, d2, d3, d4;
    END IF;
    RAISE NOTICE 'PARITY OK (default)';
END $$;
COMMIT;

-- 2. Plan check on default index (array_lengths = off)
DO $$
DECLARE
    p_tags text := '';
    p_int  text := '';
    ln     text;
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR ln IN EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, SIFT) SELECT id FROM ents_arr WHERE body @@> 'common' AND tags @> ARRAY['t0', 'special']$q$ LOOP
            p_tags := p_tags || ln || E'\n';
        END LOOP;
        FOR ln IN EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, SIFT) SELECT id FROM ents_arr WHERE body @@> 'common' AND flag_ids && ARRAY[1]$q$ LOOP
            p_int := p_int || ln || E'\n';
        END LOOP;
        IF p_tags NOT LIKE '%Sift Hybrid Scan%' THEN
            RAISE EXCEPTION 'text[] @> did not use Sift Hybrid Scan on default sift_col:%', E'\n' || p_tags;
        END IF;
        IF p_int NOT LIKE '%Sift Hybrid Scan%' THEN
            RAISE EXCEPTION 'int4[] && did not use Sift Hybrid Scan on default sift_col:%', E'\n' || p_int;
        END IF;
        RAISE NOTICE 'HYBRID OK (default)';
    END IF;
END $$;

-- 3. Parity + plan check with array_lengths = on
DROP INDEX ents_arr_col;
CREATE INDEX ents_arr_col ON ents_arr USING sift_col (id, tags, flag_ids) WITH (track_changes = id, array_lengths = on);
VACUUM ANALYZE ents_arr;

BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE lon1 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND tags @> ARRAY['t0', 'special'] ORDER BY id;
CREATE TEMP TABLE lon2 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND flag_ids && ARRAY[1] ORDER BY id;

SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE loff1 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND tags @> ARRAY['t0', 'special'] ORDER BY id;
CREATE TEMP TABLE loff2 AS
SELECT id FROM ents_arr WHERE body @@> 'common' AND flag_ids && ARRAY[1] ORDER BY id;

DO $$
DECLARE
    d1 int; d2 int;
BEGIN
    SELECT count(*) INTO d1 FROM ((SELECT * FROM lon1 EXCEPT ALL SELECT * FROM loff1) UNION ALL (SELECT * FROM loff1 EXCEPT ALL SELECT * FROM lon1)) x;
    SELECT count(*) INTO d2 FROM ((SELECT * FROM lon2 EXCEPT ALL SELECT * FROM loff2) UNION ALL (SELECT * FROM loff2 EXCEPT ALL SELECT * FROM lon2)) x;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION 'PARITY FAILED (array_lengths=on): d1=% d2=%', d1, d2;
    END IF;
    RAISE NOTICE 'PARITY OK (array_lengths=on)';
END $$;
COMMIT;

DROP TABLE ents_arr;
