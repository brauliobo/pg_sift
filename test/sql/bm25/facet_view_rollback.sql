-- sift.facets() under a tight work_mem gives back the views of the dirty segments when the view of a later segment does not fit: a segment whose part of a superblock had no
-- vacuumed doc uses the query's group itself as its view, which is not its own to free. Two dirty segments share superblock 2, the first with no vacuumed doc there.
SET client_min_messages = warning;
CREATE TABLE fr (id int PRIMARY KEY, body text, cat text, pad text) WITH (autovacuum_enabled = off, fillfactor = 50);
ALTER TABLE fr ALTER pad SET STORAGE PLAIN;
CREATE INDEX fr_body ON fr USING sift (body);
CREATE INDEX fr_cat ON fr USING sift (cat) WITH (analyzer = keyword, vacuum_segments = 128, dead_rewrite_pct = 100);
-- one row a page: the first segment holds pages 0 to 519, the second pages 520 to 1349
INSERT INTO fr SELECT i, 'common', 'c' || i % 3, repeat('p', 2000) FROM generate_series(1, 520) i;
SELECT sift.promote('fr_cat') >= 0 AS promoted;
INSERT INTO fr SELECT i, 'common', 'c' || i % 3, repeat('p', 2000) FROM generate_series(521, 1350) i;
SELECT sift.promote('fr_cat') >= 0 AS promoted;
DELETE FROM fr WHERE (id <= 256 AND id % 50 = 0) OR (id BETWEEN 257 AND 500 AND id % 50 <> 0) OR (id BETWEEN 521 AND 767 AND id % 10 = 0);
VACUUM fr;
SELECT count(*) AS segments, bool_and(dirty) AS dirty FROM sift.segments('fr_cat') WHERE kind = 'immutable';
SET work_mem = '64kB';
SELECT f.value, f.count, f.count = (SELECT count(*) FROM fr WHERE cat = f.value) AS same FROM sift.facets('fr_body', 'fr_cat', 'common', 3) f ORDER BY f.value;
SELECT f.value, f.count FROM sift.facets('fr_body', 'fr_cat', 'common', 3) f ORDER BY f.value;
RESET work_mem;
DROP TABLE fr;
