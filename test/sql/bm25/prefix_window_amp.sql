-- Wide prefix expansion under tight work_mem spills in a single pass into
-- superblock-range BufFile partitions without re-opening term posting blobs per window.
CREATE EXTENSION pg_sift;

CREATE TABLE docs (
	id int PRIMARY KEY,
	body text,
	pad text
) WITH (autovacuum_enabled = off);
ALTER TABLE docs ALTER COLUMN pad SET STORAGE PLAIN;

INSERT INTO docs
SELECT i,
	'tok' || lpad((i % 300)::text, 3, '0') ||
	' tok' || lpad(((i + 37) % 300)::text, 3, '0') ||
	' tok' || lpad(((i + 73) % 300)::text, 3, '0') ||
	' tok' || lpad(((i + 131) % 300)::text, 3, '0') ||
	' tok' || lpad(((i + 197) % 300)::text, 3, '0') ||
	' tok' || lpad(((i + 251) % 300)::text, 3, '0') ||
	CASE WHEN i <= 300 THEN ' tok' || lpad((i % 300)::text, 3, '0') ELSE '' END ||
	' w' || (i % 5) || repeat(' p', i % 19),
	repeat('p', 1800)
FROM generate_series(1, 12000) i;

SET client_min_messages = warning;
CREATE INDEX docs_body ON docs USING sift (body);
RESET client_min_messages;
VACUUM ANALYZE docs;

SELECT sum(sb_hi - sb_lo + 1) = 12 AS twelve_sbs FROM sift.segments('docs_body');
SELECT count(DISTINCT t.token) = 300 AS three_hundred_terms
FROM (SELECT body FROM docs WHERE id <= 300) d, LATERAL sift.tokenize(d.body) t
WHERE t.token LIKE 'tok%';

-- Warm directory/relcache metadata, disable backend blob/union caches so each run reads its blobs.
SELECT count(*) > 0 AS warmed FROM docs WHERE body @@> 'w0';
SET sift.backend_cache_kb = 0;
SET sift.max_expansions = 16;

CREATE TEMP TABLE top20_64mb (id int, score float4);
CREATE TEMP TABLE top20_64kb (id int, score float4);

BEGIN;
SET LOCAL work_mem = '64MB';
SELECT coalesce(pg_stat_get_xact_blocks_fetched('docs_body'::regclass), 0) AS b0 \gset
INSERT INTO top20_64mb
SELECT id, sift.score(ctid) FROM docs WHERE body @@> 'tok*' ORDER BY sift.score(ctid) DESC, id LIMIT 20;
SELECT coalesce(pg_stat_get_xact_blocks_fetched('docs_body'::regclass), 0) - :b0 AS blks_64mb \gset
COMMIT;

BEGIN;
SET LOCAL work_mem = '64kB';
SELECT coalesce(pg_stat_get_xact_blocks_fetched('docs_body'::regclass), 0) AS b1 \gset
INSERT INTO top20_64kb
SELECT id, sift.score(ctid) FROM docs WHERE body @@> 'tok*' ORDER BY sift.score(ctid) DESC, id LIMIT 20;
SELECT coalesce(pg_stat_get_xact_blocks_fetched('docs_body'::regclass), 0) - :b1 AS blks_64kb \gset
COMMIT;

SELECT count(*) = 20 AS has_20_rows, count(DISTINCT score) > 1 AS varied_scores FROM top20_64mb;
SELECT (SELECT count(*) FROM ((TABLE top20_64mb EXCEPT ALL TABLE top20_64kb) UNION ALL (TABLE top20_64kb EXCEPT ALL TABLE top20_64mb)) d) = 0 AS scores_match;
SELECT :blks_64mb > 0 AND :blks_64kb <= :blks_64mb * 2 AS within_2x_blocks;

DO $$
DECLARE
	a text;
	b text;
	q text := 'SELECT string_agg(id || '':'' || s, '','' ORDER BY rn) FROM (SELECT row_number() OVER () AS rn, id, s FROM (SELECT id, sift.score(ctid) s FROM docs WHERE body @@> ''tok* AND w1'' ORDER BY sift.score(ctid) DESC, id LIMIT 20) t) x';
BEGIN
	SET LOCAL work_mem = '64MB';
	EXECUTE q INTO a;
	SET LOCAL work_mem = '64kB';
	EXECUTE q INTO b;
	IF a IS DISTINCT FROM b THEN
		RAISE EXCEPTION 'score mismatch: % vs %', a, b;
	END IF;
END $$;

DROP TABLE top20_64mb, top20_64kb, docs;
DROP EXTENSION pg_sift;
