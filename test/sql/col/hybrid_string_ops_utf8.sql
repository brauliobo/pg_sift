-- Hybrid scan pushes ILIKE / lower() on deterministic UTF-8 collations,
-- case-sensitive LIKE / ^@, and NOT IN / <> ALL with exact parity.

LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE ents_str (
    id     int PRIMARY KEY,
    region text,
    title  text NOT NULL,
    body   text NOT NULL,
    pad    text NOT NULL
);

INSERT INTO ents_str (id, region, title, body, pad)
SELECT
    g,
    CASE WHEN g % 200 = 0 THEN 'rare_reg'
         WHEN g % 200 = 1 THEN NULL
         ELSE 'r' || (1 + (g % 5))
    END,
    CASE WHEN g % 200 = 0 THEN 'RarePrefix Item ' || g
         ELSE 'Common Item ' || g
    END,
    'common document token ' || (g % 100),
    repeat('x', 200)
FROM generate_series(1, 40000) g;

SET client_min_messages = warning;
CREATE INDEX ents_str_bm25 ON ents_str USING sift (body);
CREATE INDEX ents_str_col ON ents_str USING sift_col (id, region, title) WITH (track_changes = id);
RESET client_min_messages;
VACUUM ANALYZE ents_str;

-- 1. Parity check on default collation (C.UTF-8) and COLLATE "C"
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE on1 AS
SELECT id FROM ents_str WHERE body @@> 'common' AND title ILIKE 'rareprefix%' ORDER BY id;
CREATE TEMP TABLE on2 AS
SELECT id FROM ents_str WHERE body @@> 'common' AND title LIKE 'RarePrefix%' ORDER BY id;
CREATE TEMP TABLE on3 AS
SELECT id FROM ents_str WHERE body @@> 'common' AND region NOT IN ('r1', 'r2', 'r3', 'r4', 'r5') ORDER BY id;
CREATE TEMP TABLE on4 AS
SELECT id FROM ents_str WHERE body @@> 'common' AND title COLLATE "C" ILIKE 'rareprefix%' ORDER BY id;

SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE off1 AS
SELECT id FROM ents_str WHERE body @@> 'common' AND title ILIKE 'rareprefix%' ORDER BY id;
CREATE TEMP TABLE off2 AS
SELECT id FROM ents_str WHERE body @@> 'common' AND title LIKE 'RarePrefix%' ORDER BY id;
CREATE TEMP TABLE off3 AS
SELECT id FROM ents_str WHERE body @@> 'common' AND region NOT IN ('r1', 'r2', 'r3', 'r4', 'r5') ORDER BY id;
CREATE TEMP TABLE off4 AS
SELECT id FROM ents_str WHERE body @@> 'common' AND title COLLATE "C" ILIKE 'rareprefix%' ORDER BY id;

DO $$
DECLARE
    d1 int; d2 int; d3 int; d4 int;
BEGIN
    SELECT count(*) INTO d1 FROM ((SELECT * FROM on1 EXCEPT ALL SELECT * FROM off1) UNION ALL (SELECT * FROM off1 EXCEPT ALL SELECT * FROM on1)) x;
    SELECT count(*) INTO d2 FROM ((SELECT * FROM on2 EXCEPT ALL SELECT * FROM off2) UNION ALL (SELECT * FROM off2 EXCEPT ALL SELECT * FROM on2)) x;
    SELECT count(*) INTO d3 FROM ((SELECT * FROM on3 EXCEPT ALL SELECT * FROM off3) UNION ALL (SELECT * FROM off3 EXCEPT ALL SELECT * FROM on3)) x;
    SELECT count(*) INTO d4 FROM ((SELECT * FROM on4 EXCEPT ALL SELECT * FROM off4) UNION ALL (SELECT * FROM off4 EXCEPT ALL SELECT * FROM on4)) x;
    IF d1 <> 0 OR d2 <> 0 OR d3 <> 0 OR d4 <> 0 THEN
        RAISE EXCEPTION 'PARITY FAILED: d1=% d2=% d3=% d4=%', d1, d2, d3, d4;
    END IF;
    RAISE NOTICE 'PARITY OK';
END $$;
COMMIT;

-- 2. Plan assertions
DO $$
DECLARE
    p_ilike   text := '';
    p_ilike_c text := '';
    p_like    text := '';
    p_notin   text := '';
    ln        text;
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR ln IN EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, SIFT) SELECT id FROM ents_str WHERE body @@> 'common' AND title ILIKE 'rareprefix%'$q$ LOOP
            p_ilike := p_ilike || ln || E'\n';
        END LOOP;
        FOR ln IN EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, SIFT) SELECT id FROM ents_str WHERE body @@> 'common' AND title COLLATE "C" ILIKE 'rareprefix%'$q$ LOOP
            p_ilike_c := p_ilike_c || ln || E'\n';
        END LOOP;
        FOR ln IN EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, SIFT) SELECT id FROM ents_str WHERE body @@> 'common' AND title LIKE 'RarePrefix%'$q$ LOOP
            p_like := p_like || ln || E'\n';
        END LOOP;
        FOR ln IN EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, SIFT) SELECT id FROM ents_str WHERE body @@> 'common' AND region NOT IN ('r1', 'r2', 'r3', 'r4', 'r5')$q$ LOOP
            p_notin := p_notin || ln || E'\n';
        END LOOP;

        IF p_ilike_c NOT LIKE '%Sift Hybrid Scan%' THEN
            RAISE EXCEPTION 'COLLATE "C" ILIKE did not use Sift Hybrid Scan:%', E'\n' || p_ilike_c;
        END IF;
        IF p_ilike NOT LIKE '%Sift Hybrid Scan%' THEN
            RAISE EXCEPTION 'ILIKE on default collation did not use Sift Hybrid Scan:%', E'\n' || p_ilike;
        END IF;
        IF p_like NOT LIKE '%Sift Hybrid Scan%' THEN
            RAISE EXCEPTION 'case-sensitive LIKE did not use Sift Hybrid Scan:%', E'\n' || p_like;
        END IF;
        IF p_notin NOT LIKE '%Sift Hybrid Scan%' THEN
            RAISE EXCEPTION 'NOT IN did not use Sift Hybrid Scan:%', E'\n' || p_notin;
        END IF;
        RAISE NOTICE 'HYBRID OK';
    END IF;
END $$;

DROP TABLE ents_str;
