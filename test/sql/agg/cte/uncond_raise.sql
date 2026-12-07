-- Wave G4 CTE inlining safety & fanout limits:
-- 1) Union of unconditional readers (e.g. b1 FULL OUTER JOIN b2 where only b2 evaluates a raising expression)
--    inlines cleanly while conditional/filtered/LIMIT-0/empty-outer readers stay materialized.
-- 2) Single-level sibling fanout scales past 8 (up to CTE_MAX_COPIES = 32) without scope_key_cte bypassing it,
--    while nested chains remain bounded by CTE_MAX_NESTED_COPIES = 8.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION shared_copy(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; n int := 0;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		n := n + (l ~ 'CTE Scan on c\M')::int;
	END LOOP;
	RETURN n > 0;
END $$;

CREATE FUNCTION plan_counts(q text) RETURNS TABLE (cte_scans int, agg_scans int, arms_shared int) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	cte_scans := 0; agg_scans := 0;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		cte_scans := cte_scans + (l ~ 'CTE Scan on (c|d)\M')::int;
		agg_scans := agg_scans + (l ~ 'Custom Scan \(Sift Aggregate\)')::int;
	END LOOP;
	arms_shared := sift_helpers.agg_arms_in_one_pass(q);
	RETURN NEXT;
END $$;

CREATE FUNCTION outcome(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	EXECUTE format('SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (%s) x', q) INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN SQLSTATE || ' ' || SQLERRM;
END $$;

CREATE TABLE ev (id int PRIMARY KEY, g int NOT NULL, kind text NOT NULL, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO ev SELECT i, i % 10, (ARRAY['a','b','c'])[1 + i % 3], jsonb_build_object('v', (i % 50)::text) FROM generate_series(1, 20000) i;
CREATE INDEX ev_col ON ev USING sift_col (id, g, kind, doc) WITH (paths = 'doc.v int');
CREATE TABLE ev_dim (g int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO ev_dim SELECT i FROM generate_series(0, 9) i;
CREATE INDEX ev_dim_col ON ev_dim USING sift_col (g);
VACUUM (FREEZE, ANALYZE) ev, ev_dim;

CREATE TABLE empty_dim (g int PRIMARY KEY) WITH (autovacuum_enabled = false);
ANALYZE empty_dim;

CREATE TABLE cte_cases (label text PRIMARY KEY, q text NOT NULL);
INSERT INTO cte_cases VALUES
	('safe: FOJ 1 unconditional raising branch',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT coalesce(b1.g, b2.g) AS g, b1.n, b2.sv FROM b1 FULL OUTER JOIN b2 USING (g)$q$),
	('safe: UNION ALL 1 unconditional raising branch',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev)
	    SELECT g, count(*) AS x FROM c GROUP BY g UNION ALL SELECT g, sum(v) FROM c GROUP BY g$q$),
	('unsafe: LEFT JOIN nullable raising branch',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT b1.g, b1.n, b2.sv FROM b1 LEFT JOIN b2 ON b1.g = b2.g AND b1.n < 0$q$),
	('unsafe: INNER JOIN with empty outer',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT b1.g, b2.sv FROM empty_dim d JOIN b1 USING (g) JOIN b2 USING (g)$q$),
	('unsafe: EXISTS conditional reader',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g)
	    SELECT b1.g, b1.n FROM b1 WHERE b1.g < 0 AND EXISTS (SELECT 1 FROM c WHERE c.g = b1.g AND (SELECT count(*) FROM (SELECT sum(v) FROM c) t) > 0)$q$),
	('unsafe: LIMIT 0 outer',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT b1.g, b2.sv FROM b1 FULL OUTER JOIN b2 USING (g) LIMIT 0$q$),
	('unsafe: CASE scalar sublink',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g)
	    SELECT b1.g, CASE WHEN b1.g < 0 THEN (SELECT sum(v) FROM c) ELSE 0 END FROM b1$q$),
	('unsafe: reader with WHERE reads raising col',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, sum(v) AS sv FROM c WHERE g = 1 GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT coalesce(b1.g, b2.g) AS g, b1.sv, b2.sv FROM b1 FULL OUTER JOIN b2 USING (g)$q$),
	('unsafe: FOJ unused raising col',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT b1.g, b1.n FROM b1 FULL OUTER JOIN b2 USING (g)$q$),
	('unsafe: FOJ USING col only',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT g, b1.n FROM b1 FULL OUTER JOIN b2 USING (g)$q$),
	('safe: FOJ alias reads raising col',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT j.g, j.n, j.sv FROM (b1 FULL OUTER JOIN b2 USING (g)) AS j$q$),
	('unsafe: raising Aggref reader',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v, CASE WHEN id = 99999 THEN NULL ELSE id::text END AS nk FROM ev)
	    SELECT g, jsonb_object_agg(nk, id)::text AS x FROM c GROUP BY g
	    UNION ALL SELECT g, sum(v)::text FROM c GROUP BY g$q$),
	('unsafe: enclosing level div0 above reader',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g ORDER BY count(*) DESC LIMIT 1),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT g, (1 / (n - n))::bigint AS x FROM b1 UNION ALL SELECT g, sv FROM b2$q$),
	('unsafe: outer WHERE div0 above FOJ',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT b1.g, b1.n FROM b1 FULL OUTER JOIN b2 USING (g) WHERE 1 / (b1.n - b1.n) > 0$q$),
	('unsafe: sibling union branch div0',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g LIMIT 1),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT g, n::bigint AS x FROM b1
	    UNION ALL SELECT g, (1 / (id - id))::bigint FROM ev
	    UNION ALL SELECT g, sv FROM b2$q$),
	('unsafe: FOJ own_raises when all_covered',
	 $q$WITH c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(1 / (id - id)) + sum(v) AS sv FROM c GROUP BY g)
	    SELECT coalesce(b1.g, b2.g) AS g, b1.sv, b2.sv FROM b1 FULL OUTER JOIN b2 USING (g)$q$);

-- Clean data: check inlining behavior and result parity
SELECT label, shared_copy(q) AS shared_copy, outcome(q, false) = outcome(q, true) AS same_ok
FROM cte_cases ORDER BY label COLLATE "C";

-- Inject a raising row and verify SQLSTATE / error parity on BOTH safe (inlined) and unsafe (materialized) cases
INSERT INTO ev VALUES (99999, 1, 'a', '{"v": "not_an_int"}');
SELECT label, shared_copy(q) AS shared_copy, outcome(q, false) = outcome(q, true) AS same_err, left(outcome(q, true), 45) AS err_prefix
FROM cte_cases ORDER BY label COLLATE "C";
DELETE FROM ev WHERE id = 99999;

-- 2. Single-level fanout (10 sibling readers) fuses in 1 scan; 33 stays materialized; nested chain > 8 stays materialized
CREATE FUNCTION mk_fanout(n int) RETURNS text LANGUAGE sql AS $$
	SELECT format($q$WITH c AS (SELECT id, g, kind FROM ev WHERE id > 0) %s$q$,
		string_agg(format('SELECT %s AS arm, g, %s::bigint AS v FROM c GROUP BY g', i,
		                  (ARRAY['count(*)', 'sum(id)', 'min(id)', 'max(id)'])[1 + (i - 1) % 4]), ' UNION ALL ' ORDER BY i))
	FROM generate_series(1, n) i
$$;

SELECT n, p.*, outcome(mk_fanout(n), false) = outcome(mk_fanout(n), true) AS parity
FROM unnest(ARRAY[10, 33]) n, plan_counts(mk_fanout(n)) p;

-- Nested CTE chain: c (2 readers: d and r0) + cd (1 reader: d) -> d (copies=2; 4 readers: 4*2 = 8 <= 8 -> inline; 5 readers: 5*2 = 10 > 8 -> d stays materialized)
CREATE FUNCTION mk_nested(outer_n int) RETURNS text LANGUAGE sql AS $$
	SELECT format($q$WITH c AS (SELECT id, g, kind FROM ev WHERE id > 0),
	                     cd AS (SELECT g FROM ev_dim),
	                     d AS (SELECT c.id, c.g, c.kind FROM c JOIN cd USING (g) WHERE c.kind <> 'c'),
	                     r0 AS (SELECT g, count(*) AS v FROM c GROUP BY g),
	                     %s
	                 SELECT r0.g, r0.v AS v0, %s FROM r0 %s$q$,
		string_agg(format('r%s AS (SELECT g, %s AS v FROM d GROUP BY g)', i,
		                  (ARRAY['count(*)', 'sum(id)', 'min(id)', 'max(id)'])[1 + (i - 1) % 4]), ', ' ORDER BY i),
		string_agg(format('r%s.v AS v%s', i, i), ', ' ORDER BY i),
		string_agg(format('JOIN r%s USING (g)', i), ' ' ORDER BY i))
	FROM generate_series(1, outer_n) i
$$;

SELECT outer_n, p.cte_scans > 0 AS d_mat, p.agg_scans, p.arms_shared, outcome(mk_nested(outer_n), false) = outcome(mk_nested(outer_n), true) AS parity
FROM unnest(ARRAY[4, 5]) outer_n, plan_counts(mk_nested(outer_n)) p;

-- 3. JSONB SRF in CTE FROM + CTE WHERE d::timestamp alongside JOIN periods d <@ p.r
CREATE TABLE ev_srf (id int PRIMARY KEY, g int NOT NULL, d date NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO ev_srf SELECT i, 1 + i % 3, date '2024-01-01' + (i % 10), jsonb_build_object('k', i) FROM generate_series(1, 500) i;
INSERT INTO ev_srf VALUES (99999, 1, '5874897-12-31', '[1, 2]');
CREATE INDEX ev_srf_col ON ev_srf USING sift_col (id, g, d, doc);
VACUUM (FREEZE, ANALYZE) ev_srf;

SELECT label, shared_copy(q) AS shared_copy, outcome(q, false) = outcome(q, true) AS parity, left(outcome(q, true), 5) AS sqlstate
FROM (VALUES
	('srf from filtered',
	 $q$WITH c AS (SELECT e.g, k FROM ev_srf e CROSS JOIN LATERAL jsonb_object_keys(e.doc) AS k)
	    SELECT g, count(*) FROM c WHERE g = 1 GROUP BY 1 UNION ALL SELECT g, count(*) FROM c GROUP BY 1$q$),
	('where ts cast beside range join',
	 $q$WITH p AS MATERIALIZED (SELECT * FROM (VALUES (daterange('2020-01-01', '2030-01-01', '[]'))) t(r)),
	         c AS (SELECT e.g, e.d FROM ev_srf e JOIN p ON e.d <@ p.r WHERE e.d::timestamp >= '2020-01-01'::timestamp)
	    SELECT g, count(*) FROM c GROUP BY 1 UNION ALL SELECT g, max(d)::text::int FROM c GROUP BY 1$q$),
	('srf left join right-only ON filter',
	 $q$WITH p AS (SELECT * FROM (VALUES (1)) v(id)),
	         c AS (SELECT e.g, k FROM ev_srf e CROSS JOIN LATERAL jsonb_object_keys(e.doc) AS k)
	    SELECT p.id, count(*) FROM p LEFT JOIN c ON c.g = 999 GROUP BY 1
	    UNION ALL SELECT id, count(*) FROM p LEFT JOIN c ON c.g = p.id GROUP BY 1$q$)
) v(label, q) ORDER BY label;
DROP TABLE ev_srf;

-- 4. Bounded CaseExpr + period interval in shared CTE (F2): safe CASE inlines + fuses; overflowing arm keeps 22008 parity
CREATE TABLE ev_case (id int PRIMARY KEY, g int NOT NULL, event_date date NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO ev_case SELECT i, 1 + i % 3, date '2024-06-01' + (i % 400) FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) ev_case;
SET seq_page_cost = 1000;

SELECT 'case_expr_bounded' AS label, p.cte_scans, p.agg_scans >= 3 AS fused_aggs,
       outcome(q, false) = outcome(q, true) AS parity,
       left(outcome(q, true), 5) AS outcome_prefix
FROM (VALUES
	($q$WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'), interval '1 day'),
	                                           ('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '7 days')) p(k, r, iv)),
	         c AS (SELECT e.g, ((CASE WHEN e.event_date >= date '2025-01-01' THEN date '2025-01-01' ELSE date '2024-01-01' END) + p.iv)::date AS shifted
	               FROM ev_case e JOIN periods p ON e.event_date <@ p.r)
	    SELECT 1 AS arm, g, shifted, count(*) FROM c WHERE g = 1 GROUP BY 2, 3
	    UNION ALL SELECT 2, g, shifted, count(*) FROM c WHERE g = 2 GROUP BY 2, 3
	    UNION ALL SELECT 3, g, shifted, count(*) FROM c GROUP BY 2, 3$q$)
) v(q), LATERAL plan_counts(q) p;

SELECT 'case_expr_294276_ovf' AS label, shared_copy(q) AS shared_copy,
       outcome(q, false) = outcome(q, true) AS parity,
       left(outcome(q, true), 5) AS outcome_prefix
FROM (VALUES
	($q$WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'), interval '7 days'),
	                                           ('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 day')) p(k, r, iv)),
	         c AS (SELECT e.g, ((CASE WHEN e.event_date >= date '2025-01-01' THEN date '294276-12-31' ELSE date '2024-01-01' END) + p.iv)::date AS shifted
	               FROM ev_case e JOIN periods p ON e.event_date <@ p.r)
	    SELECT 1 AS arm, g, count(*) FROM c GROUP BY 2
	    UNION ALL SELECT 2, g, count(shifted) FROM c WHERE g = 999 GROUP BY 2$q$)
) v(q);
RESET seq_page_cost;
DROP TABLE ev_case;

DROP TABLE cte_cases, empty_dim, ev, ev_dim;
DROP FUNCTION mk_nested(int), mk_fanout(int), outcome(text, bool), plan_counts(text), shared_copy(text);
DROP EXTENSION pg_sift_helpers;
