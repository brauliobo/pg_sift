-- Boundary and O(A^2*C) scaling caps in sift_agg_lateral_union (lateral_union_arms and lateral_union_distinct):
-- at_limit rewrites cleanly into a numbered sub-select; over_limit degrades to native PG plan with identical results.
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE lu_facts (id int PRIMARY KEY, a int, b int, c int, v int) WITH (autovacuum_enabled = false);
INSERT INTO lu_facts SELECT i, i % 7, (i * 3) % 11, (i * 5) % 13, i % 100 FROM generate_series(1, 500) i;
CREATE INDEX lu_facts_col ON lu_facts USING sift_col (id, a, b, c, v);
VACUUM (FREEZE, ANALYZE) lu_facts;

CREATE FUNCTION lu_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text := ''; l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		r := r || l || E'\n';
	END LOOP;
	RETURN r;
END $$;

CREATE FUNCTION lu_same(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE format('SELECT md5(coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''')) FROM (%s) t', q) INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT md5(coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''')) FROM (%s) t', q) INTO b;
	RESET sift.enable_agg;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

SET sift.agg_force = on;
SET sift.test_limits = 'lateral_union_arms=4, lateral_union_distinct=6';

-- 1. LATERAL UNION ALL arms: at_limit (4) rewrites with VALUES; over_limit (5) leaves Append / native plan
\set uall4 'SELECT u.x, count(*), sum(f.v) FROM lu_facts f JOIN LATERAL (SELECT f.a AS x UNION ALL SELECT f.b UNION ALL SELECT f.c UNION ALL SELECT f.a + f.b) u ON true GROUP BY 1'
\set uall5 'SELECT u.x, count(*), sum(f.v) FROM lu_facts f JOIN LATERAL (SELECT f.a AS x UNION ALL SELECT f.b UNION ALL SELECT f.c UNION ALL SELECT f.a + f.b UNION ALL SELECT f.b + f.c) u ON true GROUP BY 1'
SELECT lu_plan(:'uall4') LIKE '%Values Scan%' AS uall4_rewrote,
       lu_plan(:'uall5') NOT LIKE '%Values Scan%' AS uall5_degraded,
       lu_same(:'uall4') AS uall4_parity,
       lu_same(:'uall5') AS uall5_parity;

-- 2. LATERAL unnest(ARRAY[...]): at_limit (4) rewrites; over_limit (5) leaves Function Scan with parity
\set unn4 'SELECT u.x, count(*), sum(f.v) FROM lu_facts f CROSS JOIN LATERAL unnest(ARRAY[f.a, f.b, f.c, f.a + 1]) u(x) GROUP BY 1'
\set unn5 'SELECT u.x, count(*), sum(f.v) FROM lu_facts f CROSS JOIN LATERAL unnest(ARRAY[f.a, f.b, f.c, f.a + 1, f.b + 1]) u(x) GROUP BY 1'
SELECT lu_plan(:'unn4') LIKE '%Values Scan%' AS unn4_rewrote,
       lu_plan(:'unn5') NOT LIKE '%Values Scan%' AS unn5_degraded,
       lu_same(:'unn4') AS unn4_parity,
       lu_same(:'unn5') AS unn5_parity;

-- 3. Deduplicated LATERAL UNION O(A^2 * C) DistinctExpr cap (6):
--    3 arms, 2 columns => (3*2/2)*2 = 6 <= 6 (at_limit passes); 4 arms, 2 columns => (4*3/2)*2 = 12 > 6 (over_limit degrades cleanly).
\set ud_at 'SELECT u.x, u.y, count(*) FROM lu_facts f JOIN LATERAL (SELECT f.a AS x, f.b AS y UNION SELECT f.b, f.c UNION SELECT f.c, f.a) u ON true GROUP BY 1, 2'
\set ud_over 'SELECT u.x, u.y, count(*) FROM lu_facts f JOIN LATERAL (SELECT f.a AS x, f.b AS y UNION SELECT f.b, f.c UNION SELECT f.c, f.a UNION SELECT f.a + 1, f.b + 1) u ON true GROUP BY 1, 2'
SELECT lu_plan(:'ud_at') LIKE '%Values Scan%' AS ud_at_rewrote,
       lu_plan(:'ud_over') NOT LIKE '%Values Scan%' AS ud_over_degraded,
       lu_same(:'ud_at') AS ud_at_parity,
       lu_same(:'ud_over') AS ud_over_parity;

-- 4. Plan-work scaling ratio (4N vs N arms) stays bounded under DistinctExpr cap:
--    build 4-arm UNION vs 16-arm UNION where 16 arms (120 distinct pairs) exceeds cap 12 and degrades cleanly.
\set un4 'SELECT u.x, count(*) FROM lu_facts f JOIN LATERAL (SELECT f.a AS x UNION SELECT f.b UNION SELECT f.c UNION SELECT f.a + 1) u ON true GROUP BY 1'
\set un16 'SELECT u.x, count(*) FROM lu_facts f JOIN LATERAL (SELECT f.a AS x UNION SELECT f.b UNION SELECT f.c UNION SELECT f.a+1 UNION SELECT f.b+1 UNION SELECT f.c+1 UNION SELECT f.a+2 UNION SELECT f.b+2 UNION SELECT f.c+2 UNION SELECT f.a+3 UNION SELECT f.b+3 UNION SELECT f.c+3 UNION SELECT f.a+4 UNION SELECT f.b+4 UNION SELECT f.c+4 UNION SELECT f.a+5) u ON true GROUP BY 1'
SELECT length(lu_plan(:'un4')) AS len_4,
       length(lu_plan(:'un16')) <= 8 * length(lu_plan(:'un4')) AS plan_size_bounded,
       lu_same(:'un16') AS un16_parity;

RESET sift.test_limits;
RESET sift.agg_force;
DROP FUNCTION lu_plan(text), lu_same(text);
DROP TABLE lu_facts;
DROP EXTENSION pg_sift_test;
