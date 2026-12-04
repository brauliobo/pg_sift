-- The Sift BM25 Score Scan runs the clauses of a policy before those of the role that reads through it, a cut of the score among them: a function of the role that is not LEAKPROOF
-- never sees a row the policy cuts by its score, as PostgreSQL orders the clauses by their security levels.
SET client_min_messages = notice;
CREATE ROLE scp_bob;
CREATE TABLE scp_docs (id int, secret text, body text);
INSERT INTO scp_docs VALUES (1, 'TOP_SECRET', 'fox a b c d e f g h i j k l m n o p'), (2, 'PUBLIC', 'fox fox fox'), (3, 'OTHER', 'dog');
CREATE INDEX scp_idx ON scp_docs USING sift (body);
ALTER TABLE scp_docs ENABLE ROW LEVEL SECURITY;
CREATE POLICY high_score_only ON scp_docs USING (body @@> 'fox' AND sift.score(ctid) > 0.5);
CREATE FUNCTION scp_leak(t text) RETURNS bool LANGUAGE plpgsql COST 0.0001 AS $$ BEGIN RAISE NOTICE 'scp_leak saw %', t; RETURN true; END $$;
GRANT SELECT ON scp_docs TO scp_bob;
CREATE FUNCTION scp_score_scan(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Sift BM25 Score Scan' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
GRANT EXECUTE ON FUNCTION scp_leak(text), scp_score_scan(text) TO scp_bob;
SELECT id, round(sift.score(ctid)::numeric, 3) > 0.5 AS above FROM scp_docs WHERE body @@> 'fox' ORDER BY id;

SET sift.enable_scan = off;
SET ROLE scp_bob;
SET client_min_messages = warning;
SELECT scp_score_scan('SELECT id FROM scp_docs WHERE scp_leak(secret)') AS score_scan;
SET client_min_messages = notice;
SELECT id FROM scp_docs WHERE scp_leak(secret) ORDER BY id;
RESET ROLE;
RESET sift.enable_scan;

DROP TABLE scp_docs;
DROP FUNCTION scp_leak(text), scp_score_scan(text);
DROP ROLE scp_bob;
