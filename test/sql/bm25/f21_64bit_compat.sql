-- Track 61-F: Format 2.1 64-bit BM25 segments, 128-doc BMW, FST automaton dictionary,
-- inline write-buffer positions, LZ4 parallel build runs, parallel per-segment ranked search,
-- and full Format 2.0 (32-bit) coexistence & merge compatibility.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
RESET client_min_messages;

-- 1. Mixed Format 2.0 (32-bit) and Format 2.1 (64-bit) segment coexistence, DML, VACUUM, and merge
CREATE TABLE docs (id int PRIMARY KEY, body text NOT NULL);
INSERT INTO docs
SELECT i,
	concat_ws(' ',
		CASE WHEN i % 2 = 0 THEN 'alpha' END,
		CASE WHEN i % 3 = 0 THEN 'beta' END,
		CASE WHEN i % 10 = 0 THEN 'alpha beta' END,
		'item' || lpad((i % 200)::text, 3, '0'),
		'metric' || (i % 40))
FROM generate_series(1, 2000) i;

-- Build legacy Format 2.0 (1.9) index first
SET sift.format_version = '2.0';
SET client_min_messages = warning;
CREATE INDEX docs_body_idx ON docs USING sift (body);
RESET client_min_messages;
VACUUM docs;
SELECT format <= 9 AS is_f20_legacy FROM sift._test_segment_formats('docs_body_idx') WHERE kind = 'immutable';

-- Strict 1.9/2.0 isolation: switching session GUC to '2.1' MUST NOT silently upgrade existing 1.9 index
-- on subsequent inserts, write-buffer seals, promotions, VACUUM, or merges.
SET sift.format_version = '2.1';
INSERT INTO docs
SELECT i,
	concat_ws(' ',
		'alpha beta',
		'stay20_' || lpad((i % 10)::text, 2, '0'),
		'item' || lpad((i % 200)::text, 3, '0'))
FROM generate_series(2001, 2050) i;

SELECT format <= 9 AS wbuf_stayed_f20 FROM sift._test_segment_formats('docs_body_idx') WHERE kind = 'buffer';
SELECT sift.promote('docs_body_idx') IS NOT NULL AS promoted_f20;
VACUUM docs;
SELECT sift.merge('docs_body_idx', true) >= 0 AS merged_f20;
SELECT bool_and(format <= 9) AS all_segs_stayed_f20,
	   max(format) FILTER (WHERE kind = 'metapage minor') <= 9 AS meta_stayed_f20
FROM sift._test_segment_formats('docs_body_idx');

-- Explicit in-place opt-in upgrade to Format 2.1 (1.10) preserves legacy segments without rewriting
SELECT sift._test_bm25_upgrade_format('docs_body_idx') AS upgraded_to_f21,
	   sift._test_bm25_upgrade_format('docs_body_idx') AS upgrade_idempotent;

-- Post-upgrade writes land in Format 10 write buffer with inline positions
INSERT INTO docs
SELECT i,
	concat_ws(' ',
		'alpha beta',
		'fresh' || lpad((i % 20)::text, 3, '0'),
		'item' || lpad((i % 200)::text, 3, '0'))
FROM generate_series(2051, 2150) i;

-- Phrase query over open Format 2.1 write buffer requires zero heap checks
CREATE FUNCTION bm25_heap_checks(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE format(
		'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) SELECT count(*) FROM docs WHERE body @@> %L',
		q) INTO j;
	RETURN coalesce((SELECT (n ->> 'Heap Checks')::bigint FROM jsonb_path_query(j, 'strict $.**') n
					 WHERE n ->> 'Custom Plan Provider' = 'Sift BM25 Count' LIMIT 1), 0);
END $$;

SELECT format = 10 AS wbuf_is_f21 FROM sift._test_segment_formats('docs_body_idx') WHERE kind = 'buffer';
SELECT count(*) AS wbuf_phrase_hits FROM docs WHERE body @@> '"alpha beta" fresh010';
SELECT bm25_heap_checks('"alpha beta" fresh010') = 0 AS wbuf_zero_heap_checks;

-- Promote Format 10 write buffer alongside legacy Format 2.0 immutable segment
SELECT sift.promote('docs_body_idx') IS NOT NULL AS promoted;
SELECT count(*) FILTER (WHERE format <= 9) AS legacy_segs,
	   count(*) FILTER (WHERE format >= 10) AS f21_segs
FROM sift._test_segment_formats('docs_body_idx') WHERE kind = 'immutable';

-- Queries across mixed 2.0 + 2.1 segments match heap oracle
SELECT (SELECT count(*) FROM docs WHERE body @@> 'alpha beta') =
	   (SELECT count(*) FROM docs WHERE body LIKE '%alpha%' AND body LIKE '%beta%') AS mixed_and_ok,
	   (SELECT count(*) FROM docs WHERE body @@> '"alpha beta"') =
	   (SELECT count(*) FROM docs WHERE body LIKE '%alpha beta%') AS mixed_phrase_ok;

-- DML + VACUUM + full merge upgrades cleanly to Format 10 and passes sift.verify
DELETE FROM docs WHERE id % 17 = 0;
UPDATE docs SET body = 'alpha beta updated_term' WHERE id % 29 = 0;
VACUUM docs;
SELECT sift.merge('docs_body_idx', true) >= 0 AS merged;
SELECT count(*) AS segs_after_merge, min(format) AS min_fmt, max(format) AS max_fmt
FROM sift._test_segment_formats('docs_body_idx') WHERE kind = 'immutable';
SELECT sift.verify('docs_body_idx', true) IS NOT NULL AS verified_after_merge;

-- 2. FST automaton wildcard / prefix / fuzzy / regex without full-dictionary scan
CREATE TABLE items (id int PRIMARY KEY, body text NOT NULL);
INSERT INTO items
SELECT i, 'k' || lpad((i % 500)::text, 4, '0') || ' ' || 'grp' || lpad((i % 250)::text, 3, '0') || ' ' ||
	   CASE WHEN i % 50 = 0 THEN 'metricalpha' ELSE 'metricbeta' END
FROM generate_series(1, 3000) i;
SET client_min_messages = warning;
CREATE INDEX items_body_idx ON items USING sift (body);
RESET client_min_messages;

SELECT count(*) > 0 AS fst_stats_reset FROM sift._test_read_stats(true);
SELECT count(*) AS prefix_hits FROM items WHERE body @@> 'k012*';
SELECT count(*) AS wildcard_hits FROM items WHERE body @@> 'k00?5';
SELECT count(*) AS regex_hits FROM items WHERE body @@> '/^k00(10|20)$/';
SELECT count(*) AS fuzzy_hits FROM items WHERE body @@> 'metricalphb~1';

-- Verify FST trailer persisted (>0 bytes) and FST automaton handled all 4 expansion queries
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'dict_fst_bytes') > 0 AS fst_persisted,
	   (SELECT value FROM sift._test_read_stats() WHERE key = 'dict_fst_queries') >= 4 AS fst_automaton_active;

-- Verify regex, prefix, and fuzzy match exact SQL oracle
SELECT (SELECT count(*) FROM items WHERE body @@> '/^k00(10|20)$/') =
	   (SELECT count(*) FROM items WHERE body ~ '(^| )k00(10|20)( |$)') AS regex_exact,
	   (SELECT count(*) FROM items WHERE body @@> 'k012*') =
	   (SELECT count(*) FROM items WHERE body ~ '(^| )k012[0-9]( |$)') AS prefix_exact,
	   (SELECT count(*) FROM items WHERE body @@> 'metricalphb~1') =
	   (SELECT count(*) FROM items WHERE body LIKE '%metricalpha%') AS fuzzy_exact;

-- 3. 128-doc BMW top-K and parallel build (LZ4 runs) + parallel per-segment ranked search
CREATE TABLE facts (id int PRIMARY KEY, body text NOT NULL);
INSERT INTO facts
SELECT i,
	repeat('pad ', (i % 40) + 1) ||
	CASE WHEN i % 100 = 0 THEN 'target target target'
		 WHEN i % 5 = 0 THEN 'target'
		 ELSE 'noise' END
FROM generate_series(1, 8000) i;

SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET client_min_messages = warning;
CREATE INDEX facts_body_idx ON facts USING sift (body);
RESET client_min_messages;
SELECT sift.verify('facts_body_idx', true) IS NOT NULL AS par_build_verified;

-- Compare serial vs parallel ranked search top-20 (identical IDs and scores)
SET sift.parallel_scan = on;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
ALTER TABLE facts SET (parallel_workers = 2);

CREATE FUNCTION top20_parity() RETURNS TABLE (par_rank_matches_serial bool, par_workers_launched bool, par_scan_active bool) LANGUAGE plpgsql AS $$
DECLARE
	s_ids int[];
	p_ids int[];
	plan jsonb;
BEGIN
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	SELECT array_agg(id ORDER BY rn) INTO s_ids FROM (
		SELECT id, row_number() OVER () AS rn FROM (
			SELECT id FROM facts WHERE body @@> 'target' ORDER BY sift.score(ctid) DESC, id LIMIT 20
		) a
	) b;
	PERFORM set_config('max_parallel_workers_per_gather', '2', true);
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) SELECT id FROM facts WHERE body @@> ''target'' ORDER BY sift.score(ctid) DESC, id LIMIT 20' INTO plan;
	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		max(COALESCE((n->>'Workers Launched')::int, 0)) >= 1,
		bool_or(COALESCE((n->>'Parallel Aware')::bool, false) AND (n->>'Index Name' = 'facts_body_idx' OR n->>'Custom Plan Provider' LIKE 'Sift%'))
	INTO par_workers_launched, par_scan_active
	FROM nodes;
	SELECT array_agg(id ORDER BY rn) INTO p_ids FROM (
		SELECT id, row_number() OVER () AS rn FROM (
			SELECT id FROM facts WHERE body @@> 'target' ORDER BY sift.score(ctid) DESC, id LIMIT 20
		) a
	) b;
	par_rank_matches_serial := s_ids IS NOT DISTINCT FROM p_ids AND array_length(s_ids, 1) = 20;
	RETURN NEXT;
END $$;

SELECT * FROM top20_parity();

RESET sift.parallel_scan;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_index_scan_size;
RESET max_parallel_maintenance_workers;
RESET min_parallel_table_scan_size;

-- 4. Format 2.1 FST automaton UTF-8 quantifier, negated-class, and ARE escape parity
CREATE TABLE docs_f20 (id int PRIMARY KEY, body text NOT NULL);
CREATE TABLE docs_f21 (id int PRIMARY KEY, body text NOT NULL);
CREATE TABLE docs_mix (id int PRIMARY KEY, body text NOT NULL);

INSERT INTO docs_f20 (id, body) VALUES
	(1, 'caf'),
	(2, 'caf0'),
	(3, 'cafa'),
	(4, 'alpha'),
	(5, 'café'),
	(6, 'caféé'),
	(7, 'naïve'),
	(8, 'über');
INSERT INTO docs_f20 (id, body)
SELECT 8 + i,
	'cafa' || lpad(i::text, 3, '0') || ' café' || lpad(i::text, 3, '0') || ' item' || lpad(i::text, 3, '0')
FROM generate_series(1, 200) i;

INSERT INTO docs_f21 SELECT * FROM docs_f20;

-- Paired Format 2.0 (1.9, non-FST) and Format 2.1 (1.10, FST-enabled) indexes
SET sift.format_version = '2.0';
SET client_min_messages = warning;
CREATE INDEX docs_f20_idx ON docs_f20 USING sift (body) WITH (accent_folding = false);
SET sift.format_version = '2.1';
CREATE INDEX docs_f21_idx ON docs_f21 USING sift (body) WITH (accent_folding = false);
RESET client_min_messages;

-- Mixed Format 1.9 + 1.10 upgraded index over identical rows
INSERT INTO docs_mix SELECT * FROM docs_f20 WHERE id <= 4 OR (id >= 9 AND id <= 108);
SET sift.format_version = '2.0';
SET client_min_messages = warning;
CREATE INDEX docs_mix_idx ON docs_mix USING sift (body) WITH (accent_folding = false);
RESET client_min_messages;
SELECT sift._test_bm25_upgrade_format('docs_mix_idx') AS mix_upgraded;
INSERT INTO docs_mix SELECT * FROM docs_f20 WHERE (id >= 5 AND id <= 8) OR id >= 109;
SELECT sift.promote('docs_mix_idx') IS NOT NULL AS mix_promoted;
SELECT count(*) FILTER (WHERE format <= 9) AS mix_legacy_segs,
	   count(*) FILTER (WHERE format >= 10) AS mix_f21_segs
FROM sift._test_segment_formats('docs_mix_idx') WHERE kind = 'immutable';

CREATE FUNCTION fst_parity(q text, rx text, expect_fst bool)
RETURNS TABLE (pat text, hits bigint, fst_ok bool, diff_f20 bigint, diff_mix bigint, diff_seq bigint)
LANGUAGE plpgsql AS $$
DECLARE
	fst_q bigint;
BEGIN
	PERFORM sift._test_read_stats(true);
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('sift.enable_scan', 'on', true);
	EXECUTE format('SELECT count(*) FROM docs_f21 WHERE body @@> %L', q) INTO hits;
	SELECT value INTO fst_q FROM sift._test_read_stats() WHERE key = 'dict_fst_queries';
	fst_ok := (fst_q > 0) = expect_fst;

	EXECUTE format($sql$
		SELECT count(*) FROM (
			(SELECT id FROM docs_f21 WHERE body @@> %1$L EXCEPT ALL SELECT id FROM docs_f20 WHERE body @@> %1$L)
			UNION ALL
			(SELECT id FROM docs_f20 WHERE body @@> %1$L EXCEPT ALL SELECT id FROM docs_f21 WHERE body @@> %1$L)
		) d
	$sql$, q) INTO diff_f20;

	EXECUTE format($sql$
		SELECT count(*) FROM (
			(SELECT id FROM docs_f21 WHERE body @@> %1$L EXCEPT ALL SELECT id FROM docs_mix WHERE body @@> %1$L)
			UNION ALL
			(SELECT id FROM docs_mix WHERE body @@> %1$L EXCEPT ALL SELECT id FROM docs_f21 WHERE body @@> %1$L)
		) d
	$sql$, q) INTO diff_mix;

	EXECUTE format($sql$
		WITH idx_rows AS (
			SELECT id FROM docs_f21 WHERE body @@> %1$L
		),
		seq_rows AS (
			SELECT id FROM docs_f20 WHERE body COLLATE "C" ~ %2$L
		)
		SELECT count(*) FROM (
			(SELECT id FROM idx_rows EXCEPT ALL SELECT id FROM seq_rows)
			UNION ALL
			(SELECT id FROM seq_rows EXCEPT ALL SELECT id FROM idx_rows)
		) d
	$sql$, q, rx) INTO diff_seq;

	pat := q;
	RETURN NEXT;
END $$;

SELECT p.*
FROM (VALUES
	(1,  '/café?/',    '(^| )café?( |$)',                      true),
	(2,  '/café+/',    '(^| )café+( |$)',                      true),
	(3,  '/café*/',    '(^| )café*( |$)',                      true),
	(4,  '/caf\D/',    '(^| )caf\D( |$)',                      true),
	(5,  '/caf\S/',    '(^| )caf\S( |$)',                      true),
	(6,  '/caf\W/',    '(^| )caf\W( |$)',                      true),
	(7,  '/caf[\D]/',  '(^| )caf[\D]( |$)',                    true),
	(8,  '/caf[^\D]/', '(^| )caf[^\D]( |$)',                   true),
	(9,  '/\x61lpha/', '(^| )\x61lpha( |$)',                   false),
	(10, '/caf\u00e9/','(^| )caf\u00e9( |$)',                  false),
	(11, 'caf?',       '(^| )caf.( |$)',                       true),
	(12, 'na*ve',      '(^| )na\S*ve( |$)',                    true),
	(13, 'café~1',     '(^| )(caf|caf0|cafa|café|caféé)( |$)', true),
	(14, 'naïvb~1',    '(^| )naïve( |$)',                      true)
) AS cases(ord, q, rx, expect_fst)
CROSS JOIN LATERAL fst_parity(cases.q, cases.rx, cases.expect_fst) p
ORDER BY cases.ord;

-- Multi-field Format 2.1 index: field-qualified wildcard/fuzzy and multi-field regex
CREATE TABLE docs_mf (id int PRIMARY KEY, title text NOT NULL, body text NOT NULL);
INSERT INTO docs_mf (id, title, body) VALUES
	(1, 'caf',   'other'),
	(2, 'café',  'other'),
	(3, 'caféé', 'other'),
	(4, 'naïve', 'other'),
	(5, 'über',  'other'),
	(6, 'other', 'café'),
	(7, 'other', 'naïve');
INSERT INTO docs_mf (id, title, body)
SELECT 7 + i,
	'cafa' || lpad(i::text, 3, '0') || ' café' || lpad(i::text, 3, '0'),
	'item' || lpad(i::text, 3, '0')
FROM generate_series(1, 200) i;

SET sift.format_version = '2.1';
SET client_min_messages = warning;
CREATE INDEX docs_mf_idx ON docs_mf USING sift (title, body) WITH (accent_folding = false);
RESET client_min_messages;

SELECT count(*) > 0 AS mf_stats_reset FROM sift._test_read_stats(true);
SET enable_seqscan = off;
SELECT
	(SELECT count(*) FROM (
		(SELECT id FROM docs_mf WHERE sift.sections(title, body) @@> 'title:caf?'
		 EXCEPT ALL SELECT id FROM docs_mf WHERE title COLLATE "C" ~ '(^| )caf.( |$)')
		UNION ALL
		(SELECT id FROM docs_mf WHERE title COLLATE "C" ~ '(^| )caf.( |$)'
		 EXCEPT ALL SELECT id FROM docs_mf WHERE sift.sections(title, body) @@> 'title:caf?')
	) d) AS mf_title_wild_diff,
	(SELECT count(*) FROM (
		(SELECT id FROM docs_mf WHERE sift.sections(title, body) @@> 'title:na*ve'
		 EXCEPT ALL SELECT id FROM docs_mf WHERE title COLLATE "C" ~ '(^| )na\S*ve( |$)')
		UNION ALL
		(SELECT id FROM docs_mf WHERE title COLLATE "C" ~ '(^| )na\S*ve( |$)'
		 EXCEPT ALL SELECT id FROM docs_mf WHERE sift.sections(title, body) @@> 'title:na*ve')
	) d) AS mf_title_star_diff,
	(SELECT count(*) FROM (
		(SELECT id FROM docs_mf WHERE sift.sections(title, body) @@> 'title:café~1'
		 EXCEPT ALL SELECT id FROM docs_mf WHERE title COLLATE "C" ~ '(^| )(caf|café|caféé)( |$)')
		UNION ALL
		(SELECT id FROM docs_mf WHERE title COLLATE "C" ~ '(^| )(caf|café|caféé)( |$)'
		 EXCEPT ALL SELECT id FROM docs_mf WHERE sift.sections(title, body) @@> 'title:café~1')
	) d) AS mf_title_fuzzy_diff,
	(SELECT count(*) FROM (
		(SELECT id FROM docs_mf WHERE sift.sections(title, body) @@> '/café?/'
		 EXCEPT ALL SELECT id FROM docs_mf WHERE title COLLATE "C" ~ '(^| )café?( |$)' OR body COLLATE "C" ~ '(^| )café?( |$)')
		UNION ALL
		(SELECT id FROM docs_mf WHERE title COLLATE "C" ~ '(^| )café?( |$)' OR body COLLATE "C" ~ '(^| )café?( |$)'
		 EXCEPT ALL SELECT id FROM docs_mf WHERE sift.sections(title, body) @@> '/café?/')
	) d) AS mf_sections_re_diff;
RESET enable_seqscan;
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'dict_fst_queries') >= 4 AS mf_fst_active;

DROP FUNCTION bm25_heap_checks(text), top20_parity(), fst_parity(text, text, bool);
DROP TABLE docs, items, facts, docs_f20, docs_f21, docs_mix, docs_mf;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
