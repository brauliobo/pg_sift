-- Chunked SB-range passes in sift.facets() under tight work_mem match full-memory passes and SQL GROUP BY.
SET client_min_messages = warning;
SET sift.async_maintenance = off;

CREATE TABLE docs (id int PRIMARY KEY, body text, tag text, pad text) WITH (autovacuum_enabled = off);
INSERT INTO docs
SELECT i,
       'common w' || (i % 7) || CASE WHEN i % 13 = 0 THEN ' rare' ELSE '' END,
       CASE WHEN i % 11 = 0 THEN NULL WHEN i % 17 = 0 THEN '' ELSE 't' || (i % 12) END,
       repeat('p', 900)
FROM generate_series(1, 4500) i;

CREATE INDEX docs_body ON docs USING sift (body);
CREATE INDEX docs_tag ON docs USING sift (tag) WITH (analyzer = keyword, dead_rewrite_pct = 100);

-- Make 3 dirty segments spanning ~5 superblocks (~250 KB of live views > 64 kB work_mem) plus an open write buffer
SELECT format('UPDATE docs SET tag = %L || (id %% 5) WHERE id %% 3 = %s', 'u' || r, r),
       'SELECT sift.promote(''docs_tag'') >= 0 AS promoted'
FROM generate_series(0, 2) r \gexec
DELETE FROM docs WHERE id % 19 = 0;
VACUUM docs;
INSERT INTO docs
SELECT 10000 + i, 'common w' || (i % 7), 't' || (i % 12), repeat('p', 900)
FROM generate_series(1, 200) i;

CREATE FUNCTION facet_parity(q text, lim int, show_nulls bool) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_mem bigint;
	diff_sql bigint;
BEGIN
	SET LOCAL work_mem = '64kB';
	CREATE TEMP TABLE f_tight ON COMMIT DROP AS
		SELECT value, count FROM sift.facets('docs_body', 'docs_tag', q, lim, show_nulls);
	SET LOCAL work_mem = '64MB';
	CREATE TEMP TABLE f_wide ON COMMIT DROP AS
		SELECT value, count FROM sift.facets('docs_body', 'docs_tag', q, lim, show_nulls);
	SELECT count(*) INTO diff_mem FROM ((TABLE f_tight EXCEPT ALL TABLE f_wide) UNION ALL (TABLE f_wide EXCEPT ALL TABLE f_tight)) d;
	EXECUTE format($sql$
		CREATE TEMP TABLE f_oracle ON COMMIT DROP AS
		SELECT v AS value, count(*)::bigint AS count FROM (
			SELECT (SELECT t.token FROM sift.tokenize(tag, 'docs_tag') t) AS v
			FROM docs WHERE body @@> %L
		) s
		WHERE %s OR v IS NOT NULL
		GROUP BY v
		ORDER BY count DESC, v COLLATE "C"
		LIMIT %s$sql$, q, show_nulls::text, coalesce(lim::text, 'ALL'));
	SELECT count(*) INTO diff_sql FROM ((TABLE f_tight EXCEPT ALL TABLE f_oracle) UNION ALL (TABLE f_oracle EXCEPT ALL TABLE f_tight)) d;
	DROP TABLE f_tight, f_wide, f_oracle;
	RETURN diff_mem = 0 AND diff_sql = 0;
END $$;

BEGIN; SELECT facet_parity('common', NULL, false) AS all_nonnull; COMMIT;
BEGIN; SELECT facet_parity('common', NULL, true) AS all_with_nulls; COMMIT;
BEGIN; SELECT facet_parity('common', 5, true) AS top5_with_nulls; COMMIT;
BEGIN; SELECT facet_parity('w2 OR w5', 4, false) AS or_top4; COMMIT;
BEGIN; SELECT facet_parity('"common w1"', NULL, true) AS phrase_with_nulls; COMMIT;
BEGIN; SELECT facet_parity('rare', 3, true) AS selective_with_nulls; COMMIT;

DROP FUNCTION facet_parity(text, int, bool);
DROP TABLE docs;

CREATE EXTENSION pg_sift_test;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.enable_agg = off;
SET sift.enable_scan = off;

CREATE TABLE pages (id int, body text DEFAULT 'common', tag text, pad text DEFAULT repeat('x', 4100))
	WITH (autovacuum_enabled = off);
ALTER TABLE pages ALTER pad SET STORAGE PLAIN;

CREATE VIEW page_data AS
	SELECT i AS id, CASE WHEN i > 2048 OR i % 17 <> 0 THEN lpad((i % 12)::text, 2, '0') END AS tag
	FROM generate_series(1, 4096) i;

CREATE FUNCTION check_chunks(u int, sbs int, lim int, unordered bool DEFAULT false)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	chunks int := 16 / sbs;
	terms int;
	queued int;
	stats jsonb;
BEGIN
	IF (SELECT ndocs FROM sift._test_wbuf_reads('pages_tag')) IS DISTINCT FROM u THEN
		RAISE EXCEPTION 'expected % buffered documents', u;
	END IF;
	SELECT sum(nterms) INTO terms FROM sift.segments('pages_tag') WHERE kind = 'immutable';
	queued := CASE WHEN sbs = 16 THEN 0 ELSE u END;
	IF unordered THEN
		SELECT 512 + count(*) INTO queued FROM pages WHERE id > 4096 AND (ctid::text::point)[0] >= sbs * 256;
		IF queued <= 512 OR queued >= u THEN
			RAISE EXCEPTION 'expected reused pages across the chunk boundary';
		END IF;
	END IF;
	SET LOCAL work_mem = '2MB';
	PERFORM set_config('sift.test_limits', 'bm25_facet_chunk_sbs=' || sbs, true);
	PERFORM sift._test_read_stats(true);
	CREATE TEMP TABLE actual ON COMMIT DROP AS
		SELECT * FROM sift.facets('pages_body', 'pages_tag', 'common', lim, true) WITH ORDINALITY;
	SELECT jsonb_object_agg(key, value) INTO stats FROM sift._test_read_stats() WHERE key LIKE 'facet_%';
	IF terms IS DISTINCT FROM 12 OR stats IS NULL OR NOT stats @> jsonb_build_object(
		'facet_chunks', chunks, 'facet_dict_chunks', chunks, 'facet_superblocks', 16, 'facet_terms', terms * chunks) THEN
		RAISE EXCEPTION 'wrong facet path for % chunks and % buffered documents: %', chunks, u, stats;
	END IF;
	IF NOT stats @> jsonb_build_object('facet_binds', 1, 'facet_opens', 1, 'facet_docs', u) THEN
		RAISE EXCEPTION 'repeated facet work for % chunks and % buffered documents: %', chunks, u, stats;
	END IF;
	IF ((stats->>'facet_peak_bytes')::int BETWEEN 1 AND 2097152
		AND (stats->>'facet_ordered')::int = queued
		AND (stats->>'facet_consumed')::int = queued
		AND (stats->>'facet_order_mem_kb')::int BETWEEN 0 AND 256
		AND ((stats->>'facet_order_disk_kb')::int > 0) = unordered) IS NOT TRUE THEN
		RAISE EXCEPTION 'wrong buffer ordering for % queued records: %', queued, stats;
	END IF;

	SET LOCAL sift.test_limits = '';
	SET LOCAL work_mem = '64MB';
	CREATE TEMP TABLE wide ON COMMIT DROP AS
		SELECT * FROM sift.facets('pages_body', 'pages_tag', 'common', lim, true) WITH ORDINALITY;
	CREATE TEMP TABLE expected ON COMMIT DROP AS
		SELECT v, count(*), row_number() OVER (ORDER BY count(*) DESC, v COLLATE "C") AS pos
		FROM (SELECT (SELECT token FROM sift.tokenize(tag, 'pages_tag')) v FROM pages) t
		GROUP BY v ORDER BY pos LIMIT lim;
	IF EXISTS ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE actual)
			UNION ALL (TABLE actual EXCEPT ALL TABLE wide) UNION ALL (TABLE wide EXCEPT ALL TABLE actual)) THEN
		RAISE EXCEPTION 'wrong facet counts or order for % chunks and % buffered documents', chunks, u;
	END IF;
	DROP TABLE actual, wide, expected;
END $$;

SELECT 'TRUNCATE pages',
	format('INSERT INTO pages(id, tag) SELECT * FROM page_data WHERE id <= %s', 4096 - u),
	'CREATE INDEX pages_body ON pages USING sift (body)',
	'CREATE INDEX pages_tag ON pages USING sift (tag) WITH (analyzer = keyword, write_buffer_limit = 65536)',
	format('INSERT INTO pages(id, tag) SELECT * FROM page_data WHERE id > %s', 4096 - u),
	'VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP OFF) pages',
	'DO $$ BEGIN IF (SELECT count(*) = 4096 AND count(DISTINCT (ctid::text::point)[0]) = 4096
		AND count(DISTINCT ((ctid::text::point)[0]::int >> 8)) = 16 FROM pages) IS NOT TRUE THEN
		RAISE EXCEPTION ''expected 4096 pages in 16 superblocks''; END IF; END $$',
	format('DO $$ BEGIN PERFORM check_chunks(%s, s, n) FROM unnest(%L::int[]) s CROSS JOIN (VALUES (NULL::int), (5)) l(n); END $$',
		u, CASE WHEN u = 512 THEN '{16,4,1}' ELSE '{4}' END),
	'DELETE FROM pages WHERE id IN (3, 4095)',
	format('DO $$ BEGIN PERFORM check_chunks(%s, 4, NULL); END $$', u),
	CASE WHEN u <> 512 THEN 'DROP INDEX pages_body, pages_tag' END
FROM (VALUES (128), (2048), (512)) b(u) \gexec

-- Shorter tuples fit on the earlier pages, behind the buffered tail in arrival order.
INSERT INTO pages(id, tag, pad)
SELECT 4096 + i, repeat('t', 190) || lpad((i % 12)::text, 2, '0'), repeat('p', 3300)
FROM generate_series(1, 3072) i;
DO $$ BEGIN
	PERFORM check_chunks(3584, 4, NULL, true);
	PERFORM check_chunks(3584, 4, 5, true);
END $$;

DROP FUNCTION check_chunks(int, int, int, bool);
DROP VIEW page_data;
DROP TABLE pages;
DROP EXTENSION pg_sift_test;
