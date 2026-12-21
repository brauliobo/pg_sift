-- BM25 INCLUDE semi-join pushdown must not depend on FROM-clause table order
-- or refuse a small dimension table just because it has a selective index.
\set ON_ERROR_STOP on
\pset format unaligned
\pset footer off
SET client_min_messages = warning;
SET statement_timeout = '2s';
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;

CREATE TABLE ents (id int PRIMARY KEY, body text NOT NULL);
CREATE TABLE mem1 (id serial PRIMARY KEY, k1 int NOT NULL, ent_id int NOT NULL, active boolean NOT NULL);

INSERT INTO ents (id, body)
SELECT g, CASE WHEN g % 8 = 0 THEN 'alpha common token ' || (g % 50)
               ELSE 'beta other token ' || (g % 50) END
FROM generate_series(1, 40000) g;

INSERT INTO mem1 (k1, ent_id, active)
SELECT 1 + (g % 20),
       CASE WHEN g <= 100 AND (g % 20) = 0 THEN (g * 8)
            ELSE 1 + ((g * 13) % 40000) END,
       (g % 2 = 0)
FROM generate_series(1, 4000) g;

CREATE INDEX ents_bm25 ON ents USING sift (body) INCLUDE (id);
CREATE INDEX mem1_k1_idx ON mem1 (k1, ent_id);
VACUUM ANALYZE ents;
VACUUM ANALYZE mem1;

-- Both FROM orders attach semi-join pushdown.
SELECT sift_helpers.plan_text($$SELECT e.id, sift.score(e.ctid)
	FROM ents e JOIN mem1 m ON m.ent_id = e.id
	WHERE e.body @@> 'alpha' AND m.k1 = 1 AND m.active
	ORDER BY sift.score(e.ctid) DESC, e.id LIMIT 10$$)
	LIKE '%Included-Column and Join Tests%' AS ents_first_semi;

SELECT sift_helpers.plan_text($$SELECT e.id, sift.score(e.ctid)
	FROM mem1 m JOIN ents e ON m.ent_id = e.id
	WHERE e.body @@> 'alpha' AND m.k1 = 1 AND m.active
	ORDER BY sift.score(e.ctid) DESC, e.id LIMIT 10$$)
	LIKE '%Included-Column and Join Tests%' AS mem1_first_semi;

-- Exact parity vs sift-off for both FROM orders.
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE on_ef AS
SELECT e.id FROM ents e JOIN mem1 m ON m.ent_id = e.id
WHERE e.body @@> 'alpha' AND m.k1 = 1 AND m.active
ORDER BY sift.score(e.ctid) DESC, e.id LIMIT 10;

CREATE TEMP TABLE on_me AS
SELECT e.id FROM mem1 m JOIN ents e ON m.ent_id = e.id
WHERE e.body @@> 'alpha' AND m.k1 = 1 AND m.active
ORDER BY sift.score(e.ctid) DESC, e.id LIMIT 10;

SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE off_ref AS
SELECT e.id FROM ents e JOIN mem1 m ON m.ent_id = e.id
WHERE e.body @@> 'alpha' AND m.k1 = 1 AND m.active
ORDER BY sift.score(e.ctid) DESC, e.id LIMIT 10;

SELECT (SELECT count(*) FROM (
	(SELECT * FROM on_ef EXCEPT ALL SELECT * FROM off_ref)
	UNION ALL
	(SELECT * FROM off_ref EXCEPT ALL SELECT * FROM on_ef)
) x) = 0 AS ents_first_parity,
(SELECT count(*) FROM (
	(SELECT * FROM on_me EXCEPT ALL SELECT * FROM off_ref)
	UNION ALL
	(SELECT * FROM off_ref EXCEPT ALL SELECT * FROM on_me)
) x) = 0 AS mem1_first_parity;
COMMIT;

DROP TABLE ents, mem1;
DROP EXTENSION pg_sift_helpers, pg_sift;
