-- Boundary tests for BM25 query & bind limits:
--   1. SIFT_MAX_LEAVES closed in sift_query_weigh() across weighted fields (at_limit vs over_limit).
--   2. query_any_bytes limit in sift_query_parse_any() for @@> ANY(ARRAY[...]) (at_limit vs over_limit).
--   3. plan_expansions global expansion budget across multiple wildcard/prefix leaves (exact parity).
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE qc_docs (id int PRIMARY KEY, title text, body text, tags text, meta text) WITH (autovacuum_enabled = false);
INSERT INTO qc_docs
SELECT i,
       'p' || lpad((i % 8)::text, 2, '0') || ' w' || (i % 5),
       'b' || lpad((i % 8)::text, 2, '0') || ' q' || lpad(((i * 3) % 8)::text, 2, '0'),
       't' || (i % 4),
       'm' || (i % 6)
FROM generate_series(1, 300) i;

CREATE INDEX qc_idx ON qc_docs USING sift (sift.sections(title, body, tags, meta))
	WITH (fields = 'title,body,tags,meta');
VACUUM ANALYZE qc_docs;

SET sift.test_limits = 'query_leaves=8, query_any_bytes=24, plan_expansions=6';
SET enable_seqscan = off;

-- 1. 4 weighted fields => 2 unqualified leaves expand to 8 leaves (at_limit passes), 3 -> 12 (over_limit rejects)
SELECT count(*) FROM qc_docs
WHERE sift.sections(title, body, tags, meta) @@> sift.field_query('p00 OR w1', 'title^2,body,tags,meta');
\set VERBOSITY sqlstate
SELECT count(*) FROM qc_docs
WHERE sift.sections(title, body, tags, meta) @@> sift.field_query('p00 OR w1 OR t1', 'title^2,body,tags,meta');
\set VERBOSITY default

-- 2. ANY(array) aggregate byte cap (24 bytes): at_limit (24) passes, over_limit (25) rejects
SELECT count(*) FROM qc_docs WHERE sift.sections(title, body, tags, meta) @@> ANY (ARRAY['p00000000000', 'w11111111111']);
\set VERBOSITY sqlstate
SELECT count(*) FROM qc_docs WHERE sift.sections(title, body, tags, meta) @@> ANY (ARRAY['p00000000000', 'w111111111111']);
\set VERBOSITY default

-- 3. Global plan_expansions budget (6) across two 8-term prefixes: index scan widens and matches seqscan parity
CREATE FUNCTION qc_cnt(q text) RETURNS table(idx bigint, seq bigint) LANGUAGE plpgsql AS $$
DECLARE a bigint; b bigint;
BEGIN
	SET LOCAL sift.enable_scan = on;
	EXECUTE 'SELECT count(*) FROM qc_docs WHERE sift.sections(title, body, tags, meta) @@> ' || quote_literal(q) INTO a;
	SET LOCAL sift.enable_scan = off;
	EXECUTE 'SELECT count(*) FROM qc_docs WHERE sift.sections(title, body, tags, meta) @@> ' || quote_literal(q) INTO b;
	RESET sift.enable_scan;
	RETURN QUERY SELECT a, b;
END $$;

SELECT *, idx = seq AS parity_under_budget FROM qc_cnt('p0* OR q0*');
SELECT *, idx = seq AS parity_at_budget FROM qc_cnt('p00 OR p01 OR p02 OR p03');

-- Compare ranked top-K under global plan_expansions=6 vs widened per-leaf sift.max_expansions=1
SET sift.enable_scan = on;
CREATE TEMP TABLE qc_idx_top AS
SELECT id, sift.score(ctid) AS sc FROM qc_docs WHERE sift.sections(title, body, tags, meta) @@> 'p0* OR q0*' ORDER BY 2 DESC, 1 LIMIT 5;
SET sift.max_expansions = 1;
CREATE TEMP TABLE qc_wide_top AS
SELECT id, sift.score(ctid) AS sc FROM qc_docs WHERE sift.sections(title, body, tags, meta) @@> 'p0* OR q0*' ORDER BY 2 DESC, 1 LIMIT 5;
RESET sift.max_expansions;
RESET sift.enable_scan;
SELECT (SELECT count(*) FROM ((TABLE qc_idx_top EXCEPT ALL TABLE qc_wide_top) UNION ALL (TABLE qc_wide_top EXCEPT ALL TABLE qc_idx_top)) d) = 0 AS ranked_parity;

RESET enable_seqscan;
RESET sift.test_limits;
DROP TABLE qc_idx_top, qc_wide_top, qc_docs;
DROP FUNCTION qc_cnt(text);
DROP EXTENSION pg_sift_test;
