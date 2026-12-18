-- The inserter that finds the directory nearly full merges segments itself, at a directory of 64 entries: with the asynchronous worker off, every insert seals a
-- segment, and the directory never fills: every document is found, once, and verified.
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET sift.test_limits = 'max_segments=64';

CREATE TABLE bp (id serial, body text);
CREATE INDEX bp_idx ON bp USING sift (body) WITH (write_buffer_limit = 64);

-- every doc has enough distinct terms to fill a 64 kB write buffer: 80 inserts seal more segments than the directory holds
DO $$
BEGIN
	FOR i IN 1..80 LOOP
		INSERT INTO bp (body) SELECT 'common ' || string_agg('t' || i || 'x' || g, ' ') FROM generate_series(1, 6000) g;
	END LOOP;
END $$;

SELECT count(*) < 64 AS directory_has_room, sum(ndocs) = 80 AS every_doc_once FROM sift.segments('bp_idx');
SELECT count(*) FROM bp WHERE body @@> 'common';
SELECT count(*) FROM bp WHERE body @@> 't7x5999';
SELECT sift.promote('bp_idx') >= 0 AS promoted;
SELECT sift.verify('bp_idx', true);

DROP TABLE bp;
DROP EXTENSION pg_sift_test;
