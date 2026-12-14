-- BM25 search with fields across >= 220 immutable segments (> MAX_SIMUL_LWLOCKS = 200):
-- segment metadata/totals loops must release seg->sr per segment rather than accumulating
-- BUFFER_LOCK_SHARE LWLocks across segments.
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;

CREATE FUNCTION docs_text(title text, city text) RETURNS text LANGUAGE sql IMMUTABLE AS
	$$ SELECT coalesce(title, '') || chr(29) || coalesce(city, '') $$;

CREATE TABLE docs (id int PRIMARY KEY, title text, city text);
CREATE INDEX docs_idx ON docs USING sift (docs_text(title, city)) WITH (fields = 'title,city');

DO $$
DECLARE
	titles text[] := ARRAY['harbor', 'harborline', 'harborview', 'harborport', 'beacon', 'canyon', 'meadow', 'summit'];
	cities text[] := ARRAY['north', 'south', 'east', 'west'];
BEGIN
	FOR i IN 1..225 LOOP
		INSERT INTO docs VALUES (
			i,
			titles[1 + (i % 8)] || CASE WHEN i % 15 = 0 THEN ' harbor' ELSE '' END,
			cities[1 + (i % 4)] || CASE WHEN i % 12 = 0 THEN ' north' ELSE '' END
		);
		PERFORM sift.promote('docs_idx');
	END LOOP;
END $$;

SELECT count(*) >= 220 AS has_many_segments
FROM sift._test_segment_formats('docs_idx')
WHERE kind = 'immutable';

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;

-- Field-scored single-term top-K
SELECT id, title, city, round(sift.score(ctid)::numeric, 4) AS score
FROM docs
WHERE docs_text(title, city) @@> 'title:harbor'
ORDER BY sift.score(ctid) DESC, id
LIMIT 10;

-- Field-scored multi-term top-K (OR and AND)
SELECT id, title, city, round(sift.score(ctid)::numeric, 4) AS score
FROM docs
WHERE docs_text(title, city) @@> 'title:harbor OR city:north'
ORDER BY sift.score(ctid) DESC, id
LIMIT 10;

SELECT id, title, city, round(sift.score(ctid)::numeric, 4) AS score
FROM docs
WHERE docs_text(title, city) @@> 'title:harbor AND city:north'
ORDER BY sift.score(ctid) DESC, id
LIMIT 10;

-- Field-scored prefix top-K
SELECT id, title, city, round(sift.score(ctid)::numeric, 4) AS score
FROM docs
WHERE docs_text(title, city) @@> 'title:harb*'
ORDER BY sift.score(ctid) DESC, id
LIMIT 10;

-- Wide prefix (deferred tail / wmemo / prefix union across >= 220 segments)
BEGIN;
SET LOCAL sift.max_expansions = 2;
SELECT id, title, city, round(sift.score(ctid)::numeric, 4) AS score
FROM docs
WHERE docs_text(title, city) @@> 'title:harb*'
ORDER BY sift.score(ctid) DESC, id
LIMIT 10;
COMMIT;

-- Exact count agreement with sequential scan
WITH idx_counts AS (
	SELECT q,
	       (SELECT count(*) FROM docs WHERE docs_text(title, city) @@> q) AS n_idx
	FROM unnest(ARRAY['title:harbor', 'title:harbor OR city:north', 'title:harbor AND city:north', 'title:harb*']) AS q
)
SELECT q, n_idx FROM idx_counts ORDER BY q;

RESET enable_seqscan;
RESET enable_bitmapscan;
RESET enable_indexscan;
SET sift.enable_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;

WITH seq_counts AS (
	SELECT q,
	       (SELECT count(*) FROM docs WHERE docs_text(title, city) @@> q) AS n_seq
	FROM unnest(ARRAY['title:harbor', 'title:harbor OR city:north', 'title:harbor AND city:north', 'title:harb*']) AS q
)
SELECT q, n_seq FROM seq_counts ORDER BY q;

RESET sift.enable_scan;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET sift.async_maintenance;

DROP TABLE docs;
DROP FUNCTION docs_text(text, text);
DROP EXTENSION pg_sift_test;
