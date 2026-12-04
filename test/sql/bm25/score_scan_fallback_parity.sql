-- The Sift BM25 Score Scan (sift.enable_scan off, or a policy that keeps the index scan away) scores as the index does: a leaf of a field of sift.sections normalized by the length of its
-- field (BM25F), and a plain match by the BM25 parameters of the full sift index of lowest OID on its key, whatever the order of the planner's index list. A clause of the role above a policy's
-- cut of the score runs only on the rows the cut keeps: a function of the role that is not LEAKPROOF never sees the others, and adds nothing to the score the policy cuts by.
SET client_min_messages = warning;
CREATE ROLE ssf_bob;
CREATE FUNCTION ssf_scores(q text, on_index boolean) RETURNS TABLE (id int, score numeric) LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.enable_scan', on_index::text, true);
	PERFORM set_config('enable_seqscan', (NOT on_index)::text, true);
	RETURN QUERY EXECUTE 'SELECT t.id, round(sift.score(t.ctid)::numeric, 4) FROM (' || q || ') t';
END $$;
CREATE FUNCTION ssf_differ(q text, OUT rows bigint, OUT differ bigint) LANGUAGE sql AS $$
	SELECT count(*), count(*) FILTER (WHERE a.score IS DISTINCT FROM b.score) FROM ssf_scores(q, true) a FULL JOIN ssf_scores(q, false) b USING (id) $$;
GRANT EXECUTE ON FUNCTION ssf_scores(text, boolean), ssf_differ(text) TO ssf_bob;

-- BM25F: a short title and a long body, the title's leaves normalized by the title's length
CREATE TABLE ssf_sec (id int PRIMARY KEY, title text, body text);
INSERT INTO ssf_sec SELECT i, CASE WHEN i % 3 = 0 THEN 'alpha' ELSE 'beta gamma' END || CASE WHEN i % 5 = 0 THEN ' alpha delta' ELSE '' END,
	repeat('lorem ipsum dolor ', 5 + i % 17) || CASE WHEN i % 4 = 0 THEN ' alpha' ELSE '' END FROM generate_series(1, 200) i;
CREATE INDEX ssf_sec_idx ON ssf_sec USING sift (title, body);
VACUUM ANALYZE ssf_sec;
SELECT q, (ssf_differ(format('SELECT id, ctid FROM ssf_sec WHERE sift.sections(title, body) @@> %L', q))).*
FROM unnest(ARRAY['title:alpha', 'body:alpha', 'title:alpha body:lorem', 'title:alpha OR body:alpha']) q ORDER BY q;
-- the same under a policy, which keeps the index scan away: the role's scores are those of its rows on either path
ALTER TABLE ssf_sec ENABLE ROW LEVEL SECURITY;
CREATE POLICY ssf_even ON ssf_sec USING (id % 2 = 0);
GRANT SELECT ON ssf_sec TO ssf_bob;
SET ROLE ssf_bob;
SELECT (ssf_differ($q$SELECT id, ctid FROM ssf_sec WHERE sift.sections(title, body) @@> 'title:alpha'$q$)).*;
RESET ROLE;

-- the BM25 parameters of a plain match: the full index, of lowest OID, before the partial one created first
CREATE TABLE ssf_kix (id int, body text);
INSERT INTO ssf_kix SELECT i, repeat('w' || i % 7 || ' ', 1 + i % 9) || CASE WHEN i % 3 = 0 THEN 'alpha alpha' ELSE 'beta' END FROM generate_series(1, 300) i;
CREATE INDEX ssf_kix_p ON ssf_kix USING sift (body) WITH (k1 = 3.0, b = 1.0) WHERE id > 0;
CREATE INDEX ssf_kix_a ON ssf_kix USING sift (body) WITH (k1 = 0.5, b = 0.2);
CREATE INDEX ssf_kix_b ON ssf_kix USING sift (body) WITH (k1 = 2.0, b = 0.9);
VACUUM ANALYZE ssf_kix;
CREATE TEMP TABLE ssf_all AS SELECT * FROM ssf_scores('SELECT id, ctid FROM ssf_kix WHERE id > 0 AND body @@> ''alpha''', false);
BEGIN;
DROP INDEX ssf_kix_p, ssf_kix_b;
SELECT count(*) AS rows, count(*) FILTER (WHERE a.score IS DISTINCT FROM b.score) AS differ
FROM ssf_all a FULL JOIN ssf_scores('SELECT id, ctid FROM ssf_kix WHERE id > 0 AND body @@> ''alpha''', false) b USING (id);
ROLLBACK;

-- a policy cuts by the score: the role's clause runs after the cut, on the rows it keeps alone
CREATE TABLE ssf_cut (id int, body text);
INSERT INTO ssf_cut VALUES (1, 'fox SECRET a b c d e f g h i j k l m n o p q r s t alpha'), (2, 'fox fox fox alpha'), (3, 'dog alpha'), (4, 'fox fox alpha');
CREATE INDEX ssf_cut_idx ON ssf_cut USING sift (body);
ALTER TABLE ssf_cut ENABLE ROW LEVEL SECURITY;
CREATE POLICY ssf_high ON ssf_cut USING (body @@> 'fox' AND sift.score(ctid) > 0.15);
CREATE FUNCTION ssf_leak(t text) RETURNS text LANGUAGE plpgsql COST 0.0001 AS $$
BEGIN
	IF t ~ 'SECRET' THEN RAISE EXCEPTION 'ssf_leak saw a row the policy hides'; END IF;
	RETURN t;
END $$;
GRANT SELECT ON ssf_cut TO ssf_bob;
GRANT EXECUTE ON FUNCTION ssf_leak(text) TO ssf_bob;
SET sift.enable_scan = off;
SET ROLE ssf_bob;
SELECT id, round(sift.score(ctid)::numeric, 4) AS score FROM ssf_cut WHERE ssf_leak(body) @@> 'alpha' ORDER BY id;
RESET ROLE;
RESET sift.enable_scan;

DROP TABLE ssf_sec, ssf_kix, ssf_cut;
DROP FUNCTION ssf_scores(text, boolean), ssf_differ(text), ssf_leak(text);
DROP ROLE ssf_bob;
RESET client_min_messages;
