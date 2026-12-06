-- A table whose rows sift.score() reads keeps the scan that scores them: no index path of a dimension replaces it, and no aggregate scan of another table takes the join.
SET client_min_messages = warning;
CREATE TABLE sd_entities (id int PRIMARY KEY, grp int);
INSERT INTO sd_entities SELECT i, i % 12 FROM generate_series(1, 60) i;
CREATE INDEX ON sd_entities USING sift_col (id, grp);
CREATE TABLE sd_events (id int, dim_id int, kind text, body text) USING sift_table;
INSERT INTO sd_events SELECT i, 1 + i % 60, 'k' || i % 7, 'word' || i % 8 || ' common text' FROM generate_series(1, 300) i;
CREATE INDEX ON sd_events USING sift (body);
CREATE INDEX ON sd_events (dim_id);
VACUUM ANALYZE sd_events, sd_entities;
SELECT f.kind, count(*), max(sift.score(f.ctid)) FROM sd_events f JOIN sd_entities s ON f.dim_id = s.id GROUP BY f.kind ORDER BY 1;
DROP TABLE sd_events, sd_entities;

-- 50k rows of a sift_col without a primary key: the aggregate scan of its index would take the join, with the scored table as its lookup dimension
CREATE TABLE sd_big_ent2 (id int, grp int);
INSERT INTO sd_big_ent2 SELECT i, i % 12 FROM generate_series(1, 50000) i;
CREATE INDEX ON sd_big_ent2 USING sift_col (id, grp);
CREATE TABLE sd_big_ev (id int, dim_id int, kind text, body text) USING sift_table;
INSERT INTO sd_big_ev SELECT i, 1 + i % 60, 'k' || i % 7, 'word' || i % 8 || ' common text' FROM generate_series(1, 300) i;
CREATE INDEX ON sd_big_ev USING sift (body);
CREATE INDEX sd_big_ev_dim_id_idx ON sd_big_ev (dim_id);
VACUUM ANALYZE sd_big_ev, sd_big_ent2;

-- the rows with and without sift.enable_agg are the same, and the plan reads sd_big_ev by a scan of sift's that scores its rows
CREATE FUNCTION same(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE d bigint; n bigint;
BEGIN
	SET sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE r_off AS %s', q);
	RESET sift.enable_agg;
	EXECUTE format('CREATE TEMP TABLE r_on AS %s', q);
	SELECT count(*) INTO d FROM ((TABLE r_on EXCEPT TABLE r_off) UNION ALL (TABLE r_off EXCEPT TABLE r_on)) x;
	SELECT count(*) INTO n FROM r_off;
	DROP TABLE r_on, r_off;
	RETURN d = 0 AND n > 0;
END $$;
CREATE FUNCTION scored(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; bm25 bool := false; other bool := false;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		bm25 := bm25 OR l ~ 'Sift BM25 .* on sd_big_ev f';
		other := other OR (l ~ '(on|using) sd_big_ev' AND l !~ 'Sift BM25');
	END LOOP;
	RETURN bm25 AND NOT other;
END $$;

SELECT q, same(q), scored(q) FROM (VALUES
	('SELECT f.kind, count(*), max(sift.score(f.ctid)) FROM sd_big_ev f JOIN sd_big_ent2 s ON f.dim_id = s.id GROUP BY f.kind'),
	('SELECT f.kind, count(*), max(sift.score(f.ctid)) FROM sd_big_ev f JOIN sd_big_ent2 s ON f.dim_id = s.id WHERE f.body @@> ''word1'' GROUP BY f.kind'),
	('SELECT f.kind, count(*), max(sift.score(f.ctid)) FROM sd_big_ev f JOIN sd_big_ent2 s ON f.dim_id = s.id WHERE s.id IN (1, 2, 3) GROUP BY f.kind'),
	('SELECT s.grp, count(*), max(sift.score(f.ctid)) FROM sd_big_ev f JOIN sd_big_ent2 s ON f.dim_id = s.id GROUP BY s.grp')
) t(q);
SELECT f.kind, count(*), max(sift.score(f.ctid)) FROM sd_big_ev f JOIN sd_big_ent2 s ON f.dim_id = s.id WHERE f.body @@> 'word1' GROUP BY f.kind ORDER BY 1;
SELECT f.kind, count(*), max(sift.score(f.ctid)) FROM sd_big_ev f JOIN sd_big_ent2 s ON f.dim_id = s.id WHERE s.id IN (1, 2, 3) GROUP BY f.kind ORDER BY 1;

-- a partitioned dimension with an index of its own on the key (a partitioned index, which no scan reads), scored or not
CREATE TABLE sd_part_ev (id int, dim_id int, kind text, body text) PARTITION BY RANGE (id);
CREATE TABLE sd_part_ev_1 PARTITION OF sd_part_ev FOR VALUES FROM (0) TO (150);
CREATE TABLE sd_part_ev_2 PARTITION OF sd_part_ev FOR VALUES FROM (150) TO (1000);
INSERT INTO sd_part_ev SELECT i, 1 + i % 60, 'k' || i % 7, 'word' || i % 8 || ' common text' FROM generate_series(1, 300) i;
CREATE INDEX ON sd_part_ev USING sift (body);
CREATE INDEX ON sd_part_ev (dim_id);
VACUUM ANALYZE sd_part_ev;
SELECT q, same(q) FROM (VALUES
	('SELECT f.kind, count(*) FROM sd_part_ev f JOIN sd_big_ent2 s ON f.dim_id = s.id WHERE s.id IN (1, 2, 3) GROUP BY f.kind'),
	('SELECT f.kind, count(*) FROM sd_part_ev f JOIN sd_big_ent2 s ON f.dim_id = s.id WHERE s.id IN (1, 2, 3) AND sift.score(f.ctid) >= 0 GROUP BY f.kind')
) t(q);
DROP TABLE sd_part_ev;
DROP FUNCTION same(text), scored(text);
DROP TABLE sd_big_ev, sd_big_ent2;
