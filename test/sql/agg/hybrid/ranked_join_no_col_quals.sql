-- Ranked BM25 join with no columnar predicates on the BM25 relation:
-- adding an unrelated sift_col index must not replace Sift BM25 Search
-- with an unranked Sift Hybrid Scan, and both plans must return identical rows.

SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE ents (
    id   int PRIMARY KEY,
    kind text NOT NULL,
    body text NOT NULL,
    pad  text NOT NULL
);

CREATE TABLE mem1 (
    id     serial PRIMARY KEY,
    k1     int NOT NULL,
    ent_id int NOT NULL,
    active boolean NOT NULL
);

INSERT INTO ents (id, kind, body, pad)
SELECT
    g,
    (ARRAY['a','b','c','d'])[1 + (g % 4)],
    CASE WHEN g % 8 = 0 THEN 'alpha common token ' || (g % 50)
         ELSE 'beta other token ' || (g % 50)
    END,
    repeat('x', 220)
FROM generate_series(1, 50000) g;

INSERT INTO mem1 (k1, ent_id, active)
SELECT
    1 + (g % 20),
    CASE WHEN g <= 100 AND (g % 20) = 0 THEN (g * 8)
         ELSE 1 + ((g * 13) % 50000)
    END,
    (g % 2 = 0)
FROM generate_series(1, 5000) g;

SET client_min_messages = warning;
CREATE INDEX ents_bm25 ON ents USING sift (body) INCLUDE (id);
RESET client_min_messages;
VACUUM ANALYZE ents;
VACUUM ANALYZE mem1;

UPDATE ents SET kind = 'z' WHERE id IN (8, 800, 8000, 16000, 24000, 32000);

-- Baseline without sift_col index
CREATE TEMP TABLE rows_without AS
SELECT e.id
FROM ents e
JOIN mem1 m ON m.ent_id = e.id
WHERE e.body @@> 'alpha' AND m.k1 = 1 AND m.active
ORDER BY sift.score(e.ctid) DESC, e.id
LIMIT 10;

DO $$
DECLARE
    p text := '';
    ln text;
BEGIN
    FOR ln IN EXECUTE $q$
        EXPLAIN (COSTS OFF)
        SELECT e.id, sift.score(e.ctid)
        FROM ents e
        JOIN mem1 m ON m.ent_id = e.id
        WHERE e.body @@> 'alpha' AND m.k1 = 1 AND m.active
        ORDER BY sift.score(e.ctid) DESC, e.id
        LIMIT 10
    $q$ LOOP
        p := p || ln || E'\n';
    END LOOP;
    RAISE NOTICE 'without_col: bm25=% hybrid=%',
        (p LIKE '%Sift BM25 Search%'),
        (p LIKE '%Sift Hybrid Scan%');
END $$;

-- Add unrelated sift_col index
SET client_min_messages = warning;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);
RESET client_min_messages;

CREATE TEMP TABLE rows_with AS
SELECT e.id
FROM ents e
JOIN mem1 m ON m.ent_id = e.id
WHERE e.body @@> 'alpha' AND m.k1 = 1 AND m.active
ORDER BY sift.score(e.ctid) DESC, e.id
LIMIT 10;

DO $$
DECLARE
    p text := '';
    ln text;
    diff_cnt int;
BEGIN
    FOR ln IN EXECUTE $q$
        EXPLAIN (COSTS OFF)
        SELECT e.id, sift.score(e.ctid)
        FROM ents e
        JOIN mem1 m ON m.ent_id = e.id
        WHERE e.body @@> 'alpha' AND m.k1 = 1 AND m.active
        ORDER BY sift.score(e.ctid) DESC, e.id
        LIMIT 10
    $q$ LOOP
        p := p || ln || E'\n';
    END LOOP;
    RAISE NOTICE 'with_col: bm25=% hybrid=%',
        (p LIKE '%Sift BM25 Search%'),
        (p LIKE '%Sift Hybrid Scan%');

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM rows_without EXCEPT ALL SELECT * FROM rows_with)
        UNION ALL
        (SELECT * FROM rows_with EXCEPT ALL SELECT * FROM rows_without)
    ) d;
    RAISE NOTICE 'diff_cnt=%', diff_cnt;
END $$;

DROP TABLE mem1, ents;
