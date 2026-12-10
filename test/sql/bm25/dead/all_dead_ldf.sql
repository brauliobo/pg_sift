-- When every doc of a segment is dead and the dead-posting table is still short (under the recount threshold), a term's live df is 0.
-- Keeping 1 makes df exceed the live docs and changes the score of a term the new rows share with the dead segment.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;

CREATE TABLE orders (id int PRIMARY KEY, body text) WITH (autovacuum_enabled = off);
INSERT INTO orders SELECT i, 'q w' || i FROM generate_series(1, 100) i;
CREATE INDEX orders_idx ON orders USING sift (body) WITH (dead_rewrite_pct = 100);
VACUUM orders;

DELETE FROM orders WHERE id <= 96;
VACUUM orders;
DELETE FROM orders;
SET sift.test_dsm_fail = 'bm25_short_dead';
VACUUM orders;
RESET sift.test_dsm_fail;

SELECT bool_and(dirty) AND bool_and(dead_docs = ndocs) AND bool_or(ndocs > 0) AS segment_fully_dead
FROM sift.segments('orders_idx') WHERE kind = 'immutable';

INSERT INTO orders SELECT i, 'q w' || i FROM generate_series(1, 8) i;
CREATE TABLE items (id int PRIMARY KEY, body text);
INSERT INTO items SELECT id, body FROM orders;
CREATE INDEX items_idx ON items USING sift (body);

SET enable_seqscan = off;
SELECT count(*) = 8 AND bool_and(abs(a.s - b.s) < 0.00001) AS same_score
FROM (SELECT id, sift.score(ctid) AS s FROM orders WHERE body @@> 'q') a
JOIN (SELECT id, sift.score(ctid) AS s FROM items WHERE body @@> 'q') b USING (id);
SELECT count(*) = 0 AS dead_term_gone FROM orders WHERE body @@> 'w50';
RESET enable_seqscan;

DROP TABLE orders, items;
DROP EXTENSION pg_sift;
