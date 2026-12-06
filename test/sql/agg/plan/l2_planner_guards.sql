-- Wave L-2 planner guards:
--   1. Large IN (1..N) constant list skipping in query walkers + vexpr_in_elems at_limit vs over_limit
--   2. union_partial_arms O(A^2) arm cap (at_limit vs over_limit)
--   3. filter_cnf() AND_EXPR PATH_CNF_CLAUSES enforcement (32 vs 33) + pattern_scalars dedup
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE l2p (
	id int PRIMARY KEY,
	k int NOT NULL,
	v int NOT NULL,
	doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO l2p
SELECT i,
	i % 100,
	i % 50,
	jsonb_build_object(
		'tags', jsonb_build_array('t' || (i % 5), 't' || (i % 7)),
		'items', jsonb_build_array(jsonb_build_object('n', i % 10, 'kind', 'k' || (i % 4)))
	)
FROM generate_series(1, 2000) i;

CREATE INDEX l2p_col ON l2p USING sift_col (id, k, v, doc)
	WITH (paths = 'doc.tags[] text, doc.items[]{n int4, kind text}');
VACUUM ANALYZE l2p;

-- 1a. vexpr_in_elems boundary (at_limit = 4 vs over_limit = 5), exact result parity
SET sift.test_limits = 'vexpr_in_elems=4';
SET sift.agg_force = on;
SELECT count(*) FROM l2p WHERE k IN (1, 2, 3, 4);
SELECT count(*) FROM l2p WHERE k IN (1, 2, 3, 4, 5);
SELECT sift_helpers.agg_check_outcome('SELECT count(*) FROM l2p WHERE k IN (1, 2, 3, 4)') AS in_at_limit;
SELECT sift_helpers.agg_check_outcome('SELECT count(*) FROM l2p WHERE k IN (1, 2, 3, 4, 5)') AS in_over_limit;
RESET sift.test_limits;

-- 1b. Large IN (1..N) constant list planning time scaling: 4N / N <= 5.0 with CTE/lateral walkers active
CREATE FUNCTION l2_plan_ms(n_elems int, reps int) RETURNS double precision LANGUAGE plpgsql AS $$
DECLARE
	lst text;
	q text;
	t0 timestamptz;
	best double precision := 1e9;
	cur double precision;
	k int;
	i int;
BEGIN
	SELECT string_agg(g::text, ',') INTO lst FROM generate_series(1, n_elems) g;
	q := format(
		'WITH c AS (SELECT id, k, v FROM l2p WHERE k IN (%s)) ' ||
		'SELECT count(*), sum(v) FROM c, LATERAL (SELECT 1 LIMIT 1) l',
		lst
	);
	EXECUTE 'EXPLAIN (COSTS OFF) ' || q;
	FOR k IN 1..3 LOOP
		t0 := clock_timestamp();
		FOR i IN 1..reps LOOP
			EXECUTE 'EXPLAIN (COSTS OFF) ' || q;
		END LOOP;
		cur := EXTRACT(EPOCH FROM (clock_timestamp() - t0)) * 1000.0;
		IF cur < best THEN
			best := cur;
		END IF;
	END LOOP;
	RETURN best;
END $$;

SELECT (t4 / GREATEST(t1, 1.0)) <= 5.0 AS large_in_plan_linear
FROM (SELECT l2_plan_ms(1000, 15) AS t1, l2_plan_ms(4000, 15) AS t4) s;

-- 2. union_partial_arms cap (at_limit = 4 rewrites vs over_limit = 5 falls back cleanly)
CREATE FUNCTION l2_union_q(arms int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	parts text[];
	i int;
BEGIN
	FOR i IN 1..arms LOOP
		parts := array_append(parts, format('SELECT %s::int AS tag, k, v FROM l2p WHERE v = %s', i, i % 50));
	END LOOP;
	RETURN format('SELECT k, count(*), sum(v) FROM (%s) u GROUP BY k', array_to_string(parts, ' UNION ALL '));
END $$;

CREATE FUNCTION l2_union_pushed(arms int) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	ln text;
	pushed bool := false;
BEGIN
	FOR ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || l2_union_q(arms) LOOP
		IF ln ~ 'Custom Scan \(Sift ' THEN
			pushed := true;
		END IF;
	END LOOP;
	RETURN pushed;
END $$;

SET sift.test_limits = 'union_partial_arms=4';
SELECT l2_union_pushed(4) AS arms_at_limit_pushed,
	   l2_union_pushed(5) AS arms_over_limit_normal;
SELECT sift_helpers.agg_check_outcome(l2_union_q(4)) AS arms_4_parity,
	   sift_helpers.agg_check_outcome(l2_union_q(5)) AS arms_5_parity;
RESET sift.test_limits;

-- 3a. filter_cnf() AND_EXPR PATH_CNF_CLAUSES enforcement: 32 AND clauses vs 33 AND clauses
CREATE FUNCTION l2_cnf_q(nclauses int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	conds text;
BEGIN
	SELECT string_agg(format('@.n != %s', 100 + g), ' && ') INTO conds FROM generate_series(1, nclauses) g;
	RETURN format('SELECT count(*) FROM l2p WHERE doc @? ''$.items[*] ? (%s)''', conds);
END $$;

SELECT sift_helpers.agg_check_outcome(l2_cnf_q(32)) AS cnf_32_outcome,
	   sift_helpers.agg_check_outcome(l2_cnf_q(33)) AS cnf_33_outcome;

-- 3b. pattern_scalars dedup: duplicate containment elements match exact same rows as distinct ones
SELECT sift_helpers.agg_check_outcome('SELECT count(*) FROM l2p WHERE doc -> ''tags'' @> ''["t1", "t1", "t2", "t2"]''') AS dedup_contains_parity;
SELECT count(*) FROM l2p WHERE doc -> 'tags' @> '["t1", "t1", "t2", "t2"]';

RESET sift.agg_force;
DROP FUNCTION l2_cnf_q(int), l2_union_pushed(int), l2_union_q(int), l2_plan_ms(int, int);
DROP TABLE l2p;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
