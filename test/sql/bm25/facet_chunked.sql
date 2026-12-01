-- Chunked SB-range passes in sift.facets() under tight work_mem match full-memory passes and SQL GROUP BY.
CREATE EXTENSION pg_sift;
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
DROP EXTENSION pg_sift;
