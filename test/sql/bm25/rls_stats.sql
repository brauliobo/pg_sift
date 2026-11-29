-- Row-level security: what a role under a policy sees of the plan, the estimates and the scores does not depend on the rows the policy hides.
-- Two tables hold the same visible rows (20 documents with "needle" owned by the role); the hidden rows of one repeat "needle" 3,000 times
-- and those of the other never do. Before the scan and the match estimate learned to keep out of a relation with security quals, the
-- statistics of the whole index made the plan, the estimated rows and the scores of the two tables differ for the role.
CREATE EXTENSION pg_sift;
\set VERBOSITY terse
CREATE ROLE sift_t_rls;
GRANT USAGE ON SCHEMA sift TO sift_t_rls;

CREATE TABLE rls_a (id int, owner text, body text);
CREATE TABLE rls_b (id int, owner text, body text);
INSERT INTO rls_a SELECT i, 'sift_t_rls', 'needle visible ' || i FROM generate_series(1, 20) i;
INSERT INTO rls_b SELECT i, 'sift_t_rls', 'needle visible ' || i FROM generate_series(1, 20) i;
INSERT INTO rls_a SELECT i, 'hidden', 'needle needle hidden ' || i FROM generate_series(21, 3020) i;
INSERT INTO rls_b SELECT i, 'hidden', 'zzzzzz yyyyyy hidden ' || i FROM generate_series(21, 3020) i;
CREATE INDEX rls_a_idx ON rls_a USING sift (body);
CREATE INDEX rls_b_idx ON rls_b USING sift (body);
VACUUM ANALYZE rls_a, rls_b;
GRANT SELECT ON rls_a, rls_b TO sift_t_rls;

-- the plan and the estimates of a statement (EXPLAIN with costs) with the table named t
CREATE FUNCTION rls_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN ' || q LOOP r := r || l || E'\n'; END LOOP;
	RETURN r;
END $$;
GRANT EXECUTE ON FUNCTION rls_plan(text) TO sift_t_rls;

-- the table owner is not under the policy: it keeps the scan
SELECT rls_plan('SELECT count(*) FROM rls_a WHERE body @@> ''needle''') ~ 'Sift BM25 Count' AS owner_counts_with_the_index;

ALTER TABLE rls_a ENABLE ROW LEVEL SECURITY;
ALTER TABLE rls_b ENABLE ROW LEVEL SECURITY;
CREATE POLICY own ON rls_a USING (owner = current_user);
CREATE POLICY own ON rls_b USING (owner = current_user);

SET ROLE sift_t_rls;
SELECT count(*) FROM rls_a WHERE body @@> 'needle';
SELECT count(*) FROM rls_b WHERE body @@> 'needle';
-- no scan and no estimate from the index: the plans and their costs are the same whatever the hidden rows hold
SELECT rls_plan('SELECT count(*) FROM rls_a WHERE body @@> ''needle''') ~ 'Sift' AS scan_a,
	   rls_plan('SELECT count(*) FROM rls_b WHERE body @@> ''needle''') ~ 'Sift' AS scan_b;
SELECT replace(rls_plan('SELECT id FROM rls_a WHERE body @@> ''needle'' ORDER BY id LIMIT 5'), 'rls_a', 'rls_x')
	 = replace(rls_plan('SELECT id FROM rls_b WHERE body @@> ''needle'' ORDER BY id LIMIT 5'), 'rls_b', 'rls_x') AS same_plan_and_estimates;
SELECT replace(rls_plan('SELECT id FROM rls_a WHERE body @@> ''needle OR visible'''), 'rls_a', 'rls_x')
	 = replace(rls_plan('SELECT id FROM rls_b WHERE body @@> ''needle OR visible'''), 'rls_b', 'rls_x') AS same_plan_and_estimates_or;
-- a score is computed from the rows the role sees
SELECT id FROM rls_a WHERE body @@> 'needle' ORDER BY sift.score(ctid) DESC, id LIMIT 3;
SELECT id FROM rls_b WHERE body @@> 'needle' ORDER BY sift.score(ctid) DESC, id LIMIT 3;
SELECT sift.score(ctid) FROM rls_a WHERE body @@> 'needle' LIMIT 1;
SELECT (SELECT sift.score(ctid) FROM rls_a WHERE body @@> 'needle' ORDER BY id LIMIT 1) = (SELECT sift.score(ctid) FROM rls_b WHERE body @@> 'needle' ORDER BY id LIMIT 1) AS scores_ignore_hidden_rows;
RESET ROLE;

-- a security barrier view is the same
CREATE VIEW rls_v WITH (security_barrier) AS SELECT * FROM rls_a WHERE owner = 'sift_t_rls';
GRANT SELECT ON rls_v TO sift_t_rls;
SET ROLE sift_t_rls;
SELECT rls_plan('SELECT count(*) FROM rls_v WHERE body @@> ''needle''') ~ 'Sift' AS scan_view;
RESET ROLE;

-- a partition and an inheritance child carry the parent's policy in their restrictions, not in their range table entry: a word that
-- only the hidden rows hold must estimate as a word that no row holds, and a score is refused for them as for any table under a policy
CREATE TABLE rls_pt (id int, owner text, body text) PARTITION BY RANGE (id);
CREATE TABLE rls_pt1 PARTITION OF rls_pt FOR VALUES FROM (0) TO (2000);
CREATE TABLE rls_pt2 PARTITION OF rls_pt FOR VALUES FROM (2000) TO (4000);
CREATE TABLE rls_inh (id int, owner text, body text);
CREATE TABLE rls_inh_c () INHERITS (rls_inh);
INSERT INTO rls_pt SELECT i, (ARRAY['sift_t_rls', 'hidden'])[1 + i % 2], 'needle visible ' || i FROM generate_series(1, 3999) i;
INSERT INTO rls_pt SELECT 2000 + i, 'hidden', 'zebrazebra zebrazebra' FROM generate_series(1, 1500) i;
INSERT INTO rls_inh_c SELECT i, (ARRAY['sift_t_rls', 'hidden'])[1 + i % 2], 'needle visible ' || i FROM generate_series(1, 2000) i;
INSERT INTO rls_inh_c SELECT i, 'hidden', 'zebrazebra zebrazebra' FROM generate_series(2001, 3500) i;
CREATE INDEX rls_pt1_idx ON rls_pt1 USING sift (body);
CREATE INDEX rls_pt2_idx ON rls_pt2 USING sift (body);
CREATE INDEX rls_inh_c_idx ON rls_inh_c USING sift (body);
ANALYZE rls_pt, rls_inh, rls_inh_c;
GRANT SELECT ON rls_pt, rls_inh TO sift_t_rls;
ALTER TABLE rls_pt ENABLE ROW LEVEL SECURITY;
ALTER TABLE rls_inh ENABLE ROW LEVEL SECURITY;
CREATE POLICY own ON rls_pt USING (owner = current_user);
CREATE POLICY own ON rls_inh USING (owner = current_user);
SET ROLE sift_t_rls;
SELECT replace(rls_plan('SELECT id FROM rls_pt WHERE body @@> ''zebrazebra'''), 'zebrazebra', 'x')
	 = replace(rls_plan('SELECT id FROM rls_pt WHERE body @@> ''qwertyuiop'''), 'qwertyuiop', 'x') AS partitions_estimate_the_same_word_held_by_no_visible_row;
SELECT replace(rls_plan('SELECT id FROM rls_inh WHERE body @@> ''zebrazebra'''), 'zebrazebra', 'x')
	 = replace(rls_plan('SELECT id FROM rls_inh WHERE body @@> ''qwertyuiop'''), 'qwertyuiop', 'x') AS inheritance_children_the_same;
SELECT id FROM rls_pt WHERE body @@> 'needle' ORDER BY sift.score(ctid) DESC, id LIMIT 3;
SELECT id FROM rls_inh WHERE body @@> 'needle' ORDER BY sift.score(ctid) DESC, id LIMIT 3;
RESET ROLE;

DROP VIEW rls_v;
DROP FUNCTION rls_plan(text);
DROP TABLE rls_a, rls_b, rls_pt, rls_inh, rls_inh_c;
DROP OWNED BY sift_t_rls;
DROP ROLE sift_t_rls;
DROP EXTENSION pg_sift;
