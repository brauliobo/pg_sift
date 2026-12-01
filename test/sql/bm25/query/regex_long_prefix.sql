-- Long regex literal prefixes (> SIFT_MAX_TERM_BYTES) must not overflow SiftDictIter.lo[256]
CREATE EXTENSION pg_sift;

CREATE TABLE items (id int PRIMARY KEY, body text);
INSERT INTO items VALUES
	(1, 'hello world'),
	(2, repeat('a', 300) || ' ' || repeat('a', 990));
CREATE INDEX items_idx ON items USING sift (body);
VACUUM ANALYZE items;

-- Indexed scan and seq scan must agree and not crash on 300 / 990 byte regex prefixes
SET enable_seqscan = off;
SELECT count(*) FROM items WHERE body @@> ('/' || repeat('a', 300) || '/');
SELECT count(*) FROM items WHERE body @@> ('/' || repeat('a', 990) || '/');
SELECT count(*) FROM items WHERE body @@> ('/' || repeat('a', 300) || '.*/');
SELECT id FROM items WHERE body @@> ('hello OR /' || repeat('a', 300) || '/') ORDER BY id;
SELECT id FROM items WHERE body @@> ('hello OR /' || repeat('a', 990) || '/') ORDER BY id;
SELECT id FROM items WHERE body @@> ('/' || repeat('a', 300) || '/') ORDER BY sift.score(ctid) DESC LIMIT 5;
RESET enable_seqscan;

SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM items WHERE body @@> ('/' || repeat('a', 300) || '/');
SELECT count(*) FROM items WHERE body @@> ('/' || repeat('a', 990) || '/');
SELECT id FROM items WHERE body @@> ('hello OR /' || repeat('a', 300) || '/') ORDER BY id;
RESET enable_indexscan;
RESET enable_bitmapscan;

-- Fielded variant: multi-column index and explicit fields option
CREATE TABLE docs (id int PRIMARY KEY, title text, body text);
INSERT INTO docs VALUES
	(1, 'alpha', 'hello world'),
	(2, 'beta', repeat('a', 300) || ' ' || repeat('a', 990));
CREATE INDEX docs_idx ON docs USING sift (title, body);
VACUUM ANALYZE docs;

SET enable_seqscan = off;
SELECT id FROM docs WHERE body @@> ('/' || repeat('a', 300) || '/') ORDER BY id;
SELECT id FROM docs WHERE body @@> ('/' || repeat('a', 990) || '/') ORDER BY id;
SELECT id FROM docs WHERE title @@> ('alpha OR /' || repeat('a', 300) || '/') ORDER BY id;
SELECT id FROM docs WHERE sift.sections(title, body) @@> ('title:alpha AND /' || repeat('a', 300) || '/') ORDER BY id;
SELECT id FROM docs WHERE sift.sections(title, body) @@> ('title:(' || repeat('a', 254) || '?*)') ORDER BY id;
RESET enable_seqscan;

DROP TABLE items, docs;
DROP EXTENSION pg_sift;
