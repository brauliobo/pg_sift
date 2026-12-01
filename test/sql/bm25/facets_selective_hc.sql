-- Selective sift.facets() on a high-cardinality keyword index uses the forward
-- heap-fetch fast path instead of scanning the full dictionary and all posting blobs.
CREATE EXTENSION pg_sift;

CREATE TABLE docs (
	id int PRIMARY KEY,
	body text,
	tag text
) WITH (autovacuum_enabled = off);

INSERT INTO docs
SELECT i,
	CASE WHEN i <= 5 THEN 'tok_rare common' ELSE 'common tok' || (i % 100) END,
	CASE i
		WHEN 1 THEN NULL
		WHEN 2 THEN ''
		WHEN 3 THEN 'Tag0001'
		WHEN 4 THEN 'Tág0001'
		WHEN 5 THEN 'tag0002'
		ELSE CASE
			WHEN i % 97 = 0 THEN NULL
			WHEN i % 97 = 1 THEN ''
			ELSE 'tag' || lpad((i % 6000)::text, 4, '0')
		END
	END
FROM generate_series(1, 60000) i; -- 60,000 rows give 6,000 non-inline keyword facets (df >= 9 > SIFT_INLINE_MAX)

SET client_min_messages = warning;
CREATE INDEX docs_body ON docs USING sift (body);
CREATE INDEX docs_tag ON docs USING sift (tag) WITH (analyzer = keyword);
RESET client_min_messages;
VACUUM ANALYZE docs;

-- 6,000 distinct non-inline keyword terms
SELECT sum(nterms) = 6000 AS has_6000_terms FROM sift.segments('docs_tag');

CREATE FUNCTION facet_oracle(q text, lim int, show_nulls bool)
RETURNS TABLE (val text, cnt bigint) LANGUAGE plpgsql
	SET sift.enable_scan = off SET enable_bitmapscan = off SET enable_indexscan = off AS $$
BEGIN
	RETURN QUERY EXECUTE format($f$
		SELECT v, count(*)::bigint FROM (
			SELECT (SELECT t.token FROM sift.tokenize(tag, 'docs_tag') t) AS v
			FROM docs WHERE body @@> %L
		) s
		WHERE %s OR v IS NOT NULL
		GROUP BY v
		ORDER BY 2 DESC, v COLLATE "C"
		LIMIT %s$f$, q, show_nulls::text, coalesce(lim::text, 'ALL'));
END $$;

CREATE FUNCTION check_facets_parity(q text, lim int, show_nulls bool)
RETURNS bool LANGUAGE sql AS $$
	WITH act AS (
		SELECT value AS val, count AS cnt FROM sift.facets('docs_body', 'docs_tag', q, lim, show_nulls)
	), exp AS (
		SELECT val, cnt FROM facet_oracle(q, lim, show_nulls)
	)
	SELECT (SELECT count(*) FROM ((TABLE act EXCEPT ALL TABLE exp) UNION ALL (TABLE exp EXCEPT ALL TABLE act)) d) = 0
$$;

-- Selective 5-row match: verify < 20 facet-index buffer touches and exact parity (NULLs & folding)
BEGIN;
SELECT coalesce(pg_stat_get_xact_blocks_fetched('docs_tag'::regclass), 0) AS b0 \gset
SELECT value, count FROM sift.facets('docs_body', 'docs_tag', 'tok_rare', 100, true) ORDER BY count DESC, value COLLATE "C";
SELECT coalesce(pg_stat_get_xact_blocks_fetched('docs_tag'::regclass), 0) - :b0 < 20 AS under_20_touches;
COMMIT;

SELECT check_facets_parity('tok_rare', 100, true) AS parity_nulls_true;
SELECT check_facets_parity('tok_rare', 100, false) AS parity_nulls_false;
SELECT check_facets_parity('tok_rare', 1, true) AS parity_lim1;

-- Also verify fallback path on non-selective query agrees with oracle
SELECT check_facets_parity('tok10', 10, true) AS parity_fallback;

-- Write-buffer insert + delete still match oracle via fast path
INSERT INTO docs VALUES (60001, 'tok_rare common', 'TAG0003');
DELETE FROM docs WHERE id = 5;
SELECT check_facets_parity('tok_rare', 100, true) AS parity_after_dml_nulls;
SELECT check_facets_parity('tok_rare', 100, false) AS parity_after_dml;

DROP FUNCTION check_facets_parity(text, int, bool), facet_oracle(text, int, bool);
DROP TABLE docs;
DROP EXTENSION pg_sift;
