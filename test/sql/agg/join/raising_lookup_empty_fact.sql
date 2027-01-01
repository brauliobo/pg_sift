-- A join to an aggregated sub-select that divides by zero, over a fact table that has no row left. PostgreSQL reads the first fact row before it builds the hash
-- of the sub-select, so the division never runs. The single-level scan builds its lookups first: it is not planned, and explain_why() names the error order.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT string_agg(r::text, '' | '' ORDER BY r::text) FROM (' || q || ') r' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN 'error: ' || SQLERRM;
END $$;

-- whether the normal plan gives the same answer, and the answer
CREATE FUNCTION check_q(q text, OUT same bool, OUT got text) LANGUAGE plpgsql AS $$
DECLARE want text;
BEGIN
	got := answer(q);
	SET LOCAL sift.enable_agg = off;
	want := answer(q);
	SET LOCAL sift.enable_agg = on;
	same := got IS NOT DISTINCT FROM want;
END $$;

CREATE TABLE ef (id int PRIMARY KEY, k int NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX ef_col ON ef USING sift_col (id, k);
CREATE TABLE ei (k int NOT NULL, x int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO ef SELECT g, g % 4 FROM generate_series(1, 20000) g;
INSERT INTO ei SELECT g % 4, CASE WHEN g = 7 THEN 0 ELSE 1 END FROM generate_series(1, 40) g;
ANALYZE ef, ei;
DELETE FROM ef;

\set q 'SELECT f.k, sum(t.s) FROM ef f JOIN (SELECT k, sum(100 / x) AS s FROM ei GROUP BY k) t ON t.k = f.k GROUP BY 1'
SELECT * FROM check_q(:'q');
SELECT arm, used, slug, reason LIKE '%eval-order:%' AS eval_order FROM sift.explain_why(:'q') WHERE arm = 'single' AND slug = 'join';

-- a fact row: both plans run the division
INSERT INTO ef VALUES (1, 1);
SELECT * FROM check_q(:'q');

DROP TABLE ef, ei;
DROP FUNCTION answer(text), check_q(text);
