-- The SB directory of a segment's docmap (24 bytes per superblock, read and summed by every query that reads the
-- documents of the segment) is kept by the backend: the second query of a ranked scan reads none of it again
-- (sift._test_read_stats counts the bytes), while a rewritten segment (merge, promotion) has its own.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;

-- 7 superblocks of 256 pages
CREATE TABLE rd (id serial, body text, pad text);
INSERT INTO rd (body, pad) SELECT 'w' || (g % 50) || ' x' || (g % 7) || ' common', repeat('p', 1500) FROM generate_series(1, 9000) g;
CREATE INDEX rd_idx ON rd USING sift (body);
ANALYZE rd;
SELECT pg_relation_size('rd') / 8192 / 256 AS superblocks;

CREATE FUNCTION rd_top(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT string_agg(id || '':'' || s, '','' ORDER BY n) FROM (SELECT row_number() OVER () AS n, id, s FROM
		(SELECT id, sift.score(ctid) s FROM rd WHERE body @@> $1 ORDER BY sift.score(ctid) DESC, id LIMIT 25) x) y' INTO r USING q;
	RETURN r;
END $$;
SELECT sum(ndocs) > 0 AS segments_have_docs FROM sift.segments('rd_idx'::regclass) WHERE kind = 'immutable';

-- the answers do not depend on the directory being kept
SET sift.test_docdir_min_sb = 100000;
CREATE TEMP TABLE rd_ref AS SELECT q, rd_top(q) AS a FROM unnest(ARRAY['w1', 'w2 OR x3', 'common x1', 'w49 x6']) q;

-- directories of at least 2 superblocks are kept
SET sift.test_docdir_min_sb = 2;
SELECT count(*) > 0 AS reset FROM sift._test_read_stats(true);
SELECT q FROM rd_ref WHERE rd_top(q) IS DISTINCT FROM a;
SELECT value AS first_bytes FROM sift._test_read_stats() WHERE key = 'docdir_bytes_read' \gset
SELECT count(*) > 0 AS reset FROM sift._test_read_stats(true);
SELECT q FROM rd_ref WHERE rd_top(q) IS DISTINCT FROM a;
SELECT :first_bytes > 0 AS first_queries_read_the_directory,
	   (SELECT value FROM sift._test_read_stats() WHERE key = 'docdir_bytes_read') AS second_queries_bytes,
	   (SELECT value FROM sift._test_read_stats() WHERE key = 'docdir_hits') > 0 AS found_in_cache;
RESET sift.test_docdir_min_sb;

DROP FUNCTION rd_top(text);
DROP TABLE rd;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

RESET ALL;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
SET sift.grouped_min_df = 64;
SET max_parallel_workers_per_gather = 0;

-- Two postings exceed the inline position budget and keep their phrase records.
CREATE TABLE cliff_rare (id int, body text);
INSERT INTO cliff_rare VALUES (1, repeat('rare ', 350) || 'target'), (2, repeat('rare ', 350) || 'gap target');
CREATE INDEX cliff_rare_idx ON cliff_rare USING sift (body);
SELECT sift.verify('cliff_rare_idx', true);
SELECT id FROM cliff_rare WHERE body @@> '"rare target"' ORDER BY sift.score(ctid) DESC;
SELECT value > 0 AS stored_phrase_positions FROM sift._test_read_stats() WHERE key = 'pos_ckpt_bytes';

-- The merge decodes GROUPED postings and their tf streams one group at a time.
CREATE TABLE cliff_merge (id int, body text, pad text);
ALTER TABLE cliff_merge ALTER pad SET STORAGE PLAIN;
INSERT INTO cliff_merge SELECT i, repeat('common ', 16 + i % 31) || 'phrase', repeat('x', 720)
FROM generate_series(1, 32000) i;
CREATE INDEX cliff_merge_idx ON cliff_merge USING sift (body) WITH (build_segments=2, vacuum_segments=1);
DELETE FROM cliff_merge WHERE id % 4 = 0;
SELECT count(*) > 0 AS reset FROM sift._test_read_stats(true);
VACUUM (FREEZE, DISABLE_PAGE_SKIPPING) cliff_merge;
SELECT value > 0 AS streamed_groups FROM sift._test_read_stats() WHERE key = 'stream_groups';
SELECT count(*) = 24000 AS live_postings FROM cliff_merge WHERE body @@> '"common phrase"';
SELECT sift.verify('cliff_merge_idx', true);
SELECT sift.score(ctid) AS cached_score FROM cliff_merge
WHERE body @@> '"common phrase"' ORDER BY sift.score(ctid) DESC LIMIT 1 \gset
SET sift.backend_cache_kb = 0;
SELECT count(*) > 0 AS reset FROM sift._test_read_stats(true);
SELECT abs(sift.score(ctid) - :cached_score) < 0.0001 AS streamed_score FROM cliff_merge
WHERE body @@> '"common phrase"' ORDER BY sift.score(ctid) DESC LIMIT 1;
SELECT value > 0 AS streamed_search FROM sift._test_read_stats() WHERE key = 'stream_groups';
RESET sift.backend_cache_kb;

-- A fielded search skips nonmatching buffer pages and still uses every field length.
CREATE TABLE cliff_field (id int, title text, body text);
CREATE INDEX cliff_field_idx ON cliff_field USING sift (title, body) WITH (write_buffer_limit=8192);
INSERT INTO cliff_field SELECT i, CASE WHEN i = 2200 THEN 'needle' ELSE repeat('filler ', 1 + i % 25) END,
  repeat('word ', 1 + i % 7)
FROM generate_series(1, 2200) i;
SELECT walked AS before FROM sift._test_wbuf_reads('cliff_field_idx') \gset
SELECT id, sift.score(ctid) AS score FROM cliff_field
WHERE sift.sections(title, body) @@> 'title:needle' ORDER BY sift.score(ctid) DESC LIMIT 1 \gset
SELECT :id = 2200 AS field_hit, walked - :before < ndocs / 4 AS field_bloom_skips
FROM sift._test_wbuf_reads('cliff_field_idx');
SELECT sift.promote('cliff_field_idx') > 0 AS promoted;
SELECT abs(sift.score(ctid) - :score) < 0.0001 AS same_score FROM cliff_field
WHERE sift.sections(title, body) @@> 'title:needle' ORDER BY sift.score(ctid) DESC LIMIT 1;
SELECT sift.verify('cliff_field_idx', true);

DROP TABLE cliff_rare, cliff_merge, cliff_field;
DROP EXTENSION pg_sift_test, pg_sift;
