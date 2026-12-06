-- A table whose rows sift.score() reads, joined as the dimension of an aggregate scan, keeps the scan that scores them: a read of the whole table replaces only an index path.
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
