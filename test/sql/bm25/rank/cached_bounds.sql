CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.grouped_min_df = 64;
SET sift.test_rank_mode = 0;

CREATE TABLE cb (k int, t text, pad text);
ALTER TABLE cb ALTER pad SET STORAGE PLAIN;
INSERT INTO cb
SELECT g, CASE g % 4 WHEN 0 THEN 'alpha' WHEN 1 THEN 'alpine' ELSE 'beta' END, repeat('x', 4100)
FROM generate_series(1, 17000) g;
CREATE INDEX cb_idx ON cb USING sift (t) WITH (positions = off);
SELECT term, get_byte(blob, 0) = 2 AND get_byte(blob, 8) >= 64 AS grouped
FROM unnest(ARRAY['alpha', 'alpine']) term, LATERAL sift._test_term_blob('cb_idx', term);

CREATE FUNCTION cb_rank(q text) RETURNS TABLE (k int, score real) LANGUAGE sql AS $$
  SELECT cb.k, sift.score(ctid) FROM cb WHERE t @@> q ORDER BY sift.score(ctid) DESC LIMIT 20
$$;
CREATE TEMP TABLE cb_first AS SELECT * FROM cb_rank('al* OR alpine');
CREATE TEMP TABLE cb_second AS SELECT * FROM cb_rank('al* OR alpine');
SELECT count(*) = 20 AND min(score) > 0 AS scored,
       NOT EXISTS (TABLE cb_first EXCEPT ALL TABLE cb_second) AND
       NOT EXISTS (TABLE cb_second EXCEPT ALL TABLE cb_first) AS same
FROM cb_first;

DROP TABLE cb, cb_first, cb_second;
DROP FUNCTION cb_rank(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
