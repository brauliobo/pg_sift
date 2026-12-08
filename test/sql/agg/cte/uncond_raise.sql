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
	('unsafe: LEFT JOIN left-only gating ON',
	 $q$WITH v AS (SELECT * FROM (VALUES (1)) t(x)),
	         c AS (SELECT id, g, (doc ->> 'v')::int AS v FROM ev),
	         b1 AS (SELECT g, count(*) AS n FROM c GROUP BY g),
	         b2 AS (SELECT g, sum(v) AS sv FROM c GROUP BY g)
	    SELECT b1.g, b1.n, b2.sv FROM b1, v LEFT JOIN b2 ON v.x = 2 AND b2.g = v.x$q$),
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

-- 5. WindowAgg outer WHERE + 2/3-hop sibling VALUES CTE + targetlist generate_series over VALUES (F2)
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;
CREATE TABLE ev_win (id int PRIMARY KEY, a int NOT NULL, b text NOT NULL, d date NOT NULL, items jsonb NOT NULL)
	USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO ev_win
SELECT i, 1 + i % 4, 'b' || (i % 3), date '2025-01-01' + (i % 60),
       jsonb_build_array(jsonb_build_object('k', 'k' || (i % 2), 'v', (i % 7) + 1))
FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) ev_win;
SET seq_page_cost = 1000;

CREATE TABLE win_cases (label text PRIMARY KEY, q text NOT NULL);
INSERT INTO win_cases VALUES
	('pos: window lag + non-part WHERE + 2-hop month series',
	 $q$WITH periods AS (
	           SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-03-01', '[)'), interval '0 months'),
	                                 ('prev', daterange('2024-01-01', '2024-03-01', '[)'), interval '1 year')) p(p, rng, iv)
	         ),
	         all_dates AS (
	           SELECT p,
	                  generate_series(
	                    date_trunc('month', lower(rng)::date)::date + iv,
	                    date_trunc('month', (upper(rng) - '1 day'::interval)::date)::date + iv,
	                    '1 month'::interval
	                  )::date AS m
	           FROM periods
	         ),
	         c AS MATERIALIZED (
	           SELECT e.a, e.b, e.d, it.k, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	           WHERE e.d BETWEEN date '1900-01-01' AND date '2100-01-01'
	         ),
	         grouped AS (
	           SELECT a, b, date_trunc('month', d)::date AS m, sum(v)::bigint AS sv FROM c GROUP BY a, b, 3
	           UNION ALL
	           SELECT a, NULL::text, date_trunc('month', d)::date AS m, sum(v)::bigint AS sv FROM c GROUP BY a, 3
	         )
	    SELECT p, m, a, b, sv, prev_sv
	    FROM (
	      SELECT ad.p, ad.m, g.a, g.b, g.sv,
	             lag(g.sv) OVER (PARTITION BY g.a, g.b ORDER BY ad.p DESC, ad.m) AS prev_sv
	      FROM all_dates ad LEFT JOIN grouped g ON g.m = ad.m
	    ) w
	    WHERE w.p = 'cur'$q$),
	('pos: window jsonb_agg + non-part WHERE IS NULL',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         ),
	         trended AS (
	           SELECT a, b, sum(v)::bigint AS sv FROM c GROUP BY a, b
	           UNION ALL
	           SELECT a, NULL::text, sum(v)::bigint AS sv FROM c GROUP BY a
	         )
	    SELECT a, agg_sv
	    FROM (
	      SELECT a, b, jsonb_agg(sv) OVER (PARTITION BY a ORDER BY b NULLS FIRST ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS agg_sv
	      FROM trended
	    ) r
	    WHERE r.b IS NULL$q$),
	('pos: 3-hop sibling VALUES + int series',
	 $q$WITH v0 AS (SELECT * FROM (VALUES (1), (2)) t(x)),
	         p1 AS (SELECT x FROM v0),
	         p2 AS (SELECT generate_series(1, x) AS k FROM p1),
	         c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         )
	    SELECT p2.k, g.a, g.sv
	    FROM p2
	    LEFT JOIN (
	      SELECT 1 AS k, a, sum(v)::bigint AS sv FROM c GROUP BY a
	      UNION ALL
	      SELECT 2 AS k, NULL::int, sum(v)::bigint AS sv FROM c GROUP BY b
	    ) g ON g.k = p2.k$q$),
	('pos: inner lateral ON true propagates RT_UNCOND_W',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b, e.items
	           FROM ev_win e
	           WHERE (e.items -> 0 ->> 'v')::int > 0
	         )
	    SELECT it.k, count(c.a)::bigint AS n
	    FROM c INNER JOIN LATERAL (SELECT k, v FROM jsonb_to_recordset(c.items) AS x(k text, v int) WHERE v IS NOT NULL) it ON true
	    GROUP BY it.k
	    UNION ALL
	    SELECT NULL::text, count(c.a)::bigint
	    FROM c INNER JOIN LATERAL (SELECT k, v FROM jsonb_to_recordset(c.items) AS x(k text, v int) WHERE v IS NOT NULL) it ON true$q$),
	('pos: multi-wrapper over WindowAgg non-part WHERE',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         ),
	         trended AS (
	           SELECT a, b, sum(v)::bigint AS sv FROM c GROUP BY a, b
	           UNION ALL
	           SELECT a, NULL::text, sum(v)::bigint AS sv FROM c GROUP BY a
	         ),
	         win_q AS (
	           SELECT a, b, sv, jsonb_agg(sv) OVER (PARTITION BY a ORDER BY b NULLS FIRST ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS agg_sv
	           FROM trended
	         ),
	         rows_f AS (SELECT a, sv, agg_sv FROM win_q WHERE b IS NULL),
	         wrap1 AS (SELECT a, sv AS val, agg_sv FROM rows_f),
	         wrap2 AS (SELECT a, val, agg_sv FROM wrap1)
	    SELECT a, val, agg_sv FROM wrap2 WHERE val >= 5$q$),
	('pos: FULL JOIN USING k WHERE k IS NOT NULL',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         ),
	         b1 AS (SELECT a AS k, count(*)::bigint AS n FROM c GROUP BY a),
	         b2 AS (SELECT a AS k, sum(v)::bigint AS sv FROM c GROUP BY a)
	    SELECT k, b1.n, b2.sv
	    FROM b1 FULL JOIN b2 USING (k)
	    WHERE k IS NOT NULL$q$),
	('neg: FULL JOIN USING k WHERE b2.k IS NOT NULL',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         ),
	         b1 AS (SELECT a AS k, count(*)::bigint AS n FROM c GROUP BY a),
	         b2 AS (SELECT a AS k, sum(v)::bigint AS sv FROM c GROUP BY a)
	    SELECT k, b1.n, b2.sv
	    FROM b1 FULL JOIN b2 USING (k)
	    WHERE b2.k IS NOT NULL$q$),
	('neg: multi-wrapper over WindowAgg pushable WHERE',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         ),
	         trended AS (
	           SELECT a, b, sum(v)::bigint AS sv FROM c GROUP BY a, b
	           UNION ALL
	           SELECT a, NULL::text, sum(v)::bigint AS sv FROM c GROUP BY a
	         ),
	         win_q AS (
	           SELECT a, b, sv, jsonb_agg(sv) OVER (PARTITION BY a ORDER BY b NULLS FIRST ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS agg_sv
	           FROM trended
	         ),
	         rows_f AS (SELECT a, sv, agg_sv FROM win_q WHERE b IS NULL),
	         wrap1 AS (SELECT a, sv AS val, agg_sv FROM rows_f)
	    SELECT a, val, agg_sv FROM wrap1 WHERE a = 1$q$),
	('neg: window WHERE on PARTITION BY col',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b, e.d, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         ),
	         grouped AS (
	           SELECT a, b, date_trunc('month', d)::date AS m, sum(v)::bigint AS sv FROM c GROUP BY a, b, 3
	           UNION ALL
	           SELECT a, NULL::text, date_trunc('month', d)::date AS m, sum(v)::bigint AS sv FROM c GROUP BY a, 3
	         )
	    SELECT a, b, m, sv, prev_sv
	    FROM (
	      SELECT a, b, m, sv, lag(sv) OVER (PARTITION BY a, b ORDER BY m DESC) AS prev_sv
	      FROM grouped
	    ) w
	    WHERE w.a = 1$q$),
	('neg: window WHERE on PARTITION BY over where_raises',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b
	           FROM ev_win e
	           WHERE CASE WHEN e.id = 99999 THEN 1 / (e.a - 2) ELSE 1 END <> 0
	         ),
	         w AS (
	           SELECT a, count(*) OVER (PARTITION BY a) AS cnt
	           FROM c
	         )
	    SELECT a, cnt FROM w WHERE w.a = 1$q$),
	('neg: window Run Condition row_number() <= 1',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         ),
	         g AS (
	           SELECT a, sum(v)::bigint AS sv FROM c GROUP BY a
	           UNION ALL
	           SELECT a, count(*)::bigint FROM c GROUP BY a
	         ),
	         w AS (
	           SELECT a, sv, row_number() OVER (ORDER BY a, sv) AS rn
	           FROM g
	         )
	    SELECT a, sv, rn FROM w WHERE rn <= 1$q$),
	('neg: window WHERE false',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.a, e.b, e.d, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         ),
	         grouped AS (
	           SELECT a, b, date_trunc('month', d)::date AS m, sum(v)::bigint AS sv FROM c GROUP BY a, b, 3
	           UNION ALL
	           SELECT a, NULL::text, date_trunc('month', d)::date AS m, sum(v)::bigint AS sv FROM c GROUP BY a, 3
	         )
	    SELECT a, b, m, sv, prev_sv
	    FROM (
	      SELECT a, b, m, sv, lag(sv) OVER (PARTITION BY a, b ORDER BY m DESC) AS prev_sv
	      FROM grouped
	    ) w
	    WHERE false$q$),
	('neg: empty int generate_series(5, 1)',
	 $q$WITH periods AS (SELECT * FROM (VALUES (5, 1)) p(lo, hi)),
	         all_dates AS (SELECT generate_series(lo, hi) AS k FROM periods),
	         c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         )
	    SELECT ad.k, g.sv
	    FROM all_dates ad
	    LEFT JOIN (
	      SELECT 1 AS k, sum(v)::bigint AS sv FROM c GROUP BY a
	      UNION ALL
	      SELECT 2 AS k, sum(v)::bigint AS sv FROM c GROUP BY b
	    ) g ON g.k = ad.k$q$),
	('neg: empty date generate_series',
	 $q$WITH periods AS (SELECT * FROM (VALUES (date '2025-05-01', date '2025-01-01')) p(lo, hi)),
	         all_dates AS (SELECT generate_series(lo::timestamp, hi::timestamp, '1 month'::interval)::date AS m FROM periods),
	         c AS MATERIALIZED (
	           SELECT e.a, e.b, e.d, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         )
	    SELECT ad.m, g.sv
	    FROM all_dates ad
	    LEFT JOIN (
	      SELECT date_trunc('month', d)::date AS m, sum(v)::bigint AS sv FROM c GROUP BY a, 1
	      UNION ALL
	      SELECT date_trunc('month', d)::date AS m, sum(v)::bigint AS sv FROM c GROUP BY b, 1
	    ) g ON g.m = ad.m$q$),
	('neg: empty unnest',
	 $q$WITH periods AS (SELECT * FROM (VALUES (ARRAY[]::int[])) p(arr)),
	         all_dates AS (SELECT unnest(arr) AS k FROM periods),
	         c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         )
	    SELECT ad.k, g.sv
	    FROM all_dates ad
	    LEFT JOIN (
	      SELECT 1 AS k, sum(v)::bigint AS sv FROM c GROUP BY a
	      UNION ALL
	      SELECT 2 AS k, sum(v)::bigint AS sv FROM c GROUP BY b
	    ) g ON g.k = ad.k$q$),
	('neg: zero step generate_series',
	 $q$WITH periods AS (SELECT * FROM (VALUES (1, 3, 0)) p(lo, hi, st)),
	         all_dates AS (SELECT generate_series(lo, hi, st) AS k FROM periods),
	         c AS MATERIALIZED (
	           SELECT e.a, e.b, it.v
	           FROM ev_win e CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	         )
	    SELECT ad.k, g.sv
	    FROM all_dates ad
	    LEFT JOIN (
	      SELECT 1 AS k, sum(v)::bigint AS sv FROM c GROUP BY a
	      UNION ALL
	      SELECT 2 AS k, sum(v)::bigint AS sv FROM c GROUP BY b
	    ) g ON g.k = ad.k$q$),
	('neg: inner lateral ON true EC-contradictory WHERE',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.id, e.a, e.items FROM ev_win e
	           WHERE CASE WHEN e.id = 99999 THEN 1 / (e.a - 2) ELSE 1 END <> 0
	         )
	    SELECT it.k, count(c.a)::bigint AS n
	    FROM c INNER JOIN LATERAL (
	      SELECT k, v FROM jsonb_to_recordset(c.items) AS x(k text, v int) WHERE v = 1 AND v = 2
	    ) it ON true GROUP BY it.k
	    UNION ALL
	    SELECT NULL::text, count(c.a)::bigint FROM c WHERE c.a = 1$q$),
	('neg: window EC-contradictory WHERE',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.id, e.a, e.b, it.v FROM ev_win e
	           CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	           WHERE CASE WHEN e.id = 99999 THEN 1 / (e.a - 2) ELSE 1 END <> 0
	         ),
	         trended AS (
	           SELECT a, b, sum(v)::bigint AS sv FROM c GROUP BY a, b
	           UNION ALL
	           SELECT a, NULL::text, sum(v)::bigint AS sv FROM c GROUP BY a
	         )
	    SELECT a, agg_sv
	    FROM (
	      SELECT a, b, jsonb_agg(sv) OVER (PARTITION BY a ORDER BY b NULLS FIRST ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS agg_sv
	      FROM trended
	    ) r
	    WHERE r.b = 'b0' AND r.b = 'b1'
	    UNION ALL
	    SELECT a, NULL::jsonb FROM c WHERE c.a = 1$q$),
	('neg: multi-wrapper window cross-level EC-contradictory WHERE',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.id, e.a, e.b, it.v FROM ev_win e
	           CROSS JOIN LATERAL jsonb_to_recordset(e.items) AS it(k text, v int)
	           WHERE CASE WHEN e.id = 99999 THEN 1 / (e.a - 2) ELSE 1 END <> 0
	         ),
	         trended AS (
	           SELECT a, b, sum(v)::bigint AS sv FROM c GROUP BY a, b
	           UNION ALL
	           SELECT a, NULL::text, sum(v)::bigint AS sv FROM c GROUP BY a
	         ),
	         win_q AS (
	           SELECT a, b, sv, jsonb_agg(sv) OVER (PARTITION BY a ORDER BY b NULLS FIRST ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS agg_sv
	           FROM trended
	         ),
	         wrap1 AS (SELECT a, b, sv, agg_sv FROM win_q WHERE b = 'b0')
	    SELECT a, agg_sv FROM wrap1 WHERE b = 'b1'
	    UNION ALL
	    SELECT a, NULL::jsonb FROM c WHERE c.a = 1$q$),
	('neg: unfolded CASE WHEN false lateral arg',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.id, e.a, CASE WHEN false THEN e.items ELSE NULL::jsonb END AS items
	           FROM ev_win e
	           WHERE CASE WHEN e.id = 99999 THEN 1 / (e.a - 2) ELSE 1 END <> 0
	         )
	    SELECT it.k, count(c.a)::bigint AS n
	    FROM c INNER JOIN LATERAL jsonb_to_recordset(c.items) AS it(k text, v int) ON true
	    GROUP BY it.k
	    UNION ALL
	    SELECT NULL::text, count(c.a)::bigint FROM c WHERE c.a = 1$q$);

SELECT label, p.cte_scans, p.agg_scans >= 2 AS used_sift,
       outcome(q, false) = outcome(q, true) AS same_ok
FROM win_cases, LATERAL plan_counts(q) p
WHERE label <> 'neg: zero step generate_series'
ORDER BY label COLLATE "C";

SELECT label, shared_copy(q) AS shared_copy,
       outcome(q, false) = outcome(q, true) AS same_ok
FROM win_cases
WHERE label = 'neg: zero step generate_series';

INSERT INTO ev_win VALUES (99999, 2, 'b0', '2025-01-15', '123'::jsonb);
SELECT label, shared_copy(q) AS shared_copy,
       outcome(q, false) = outcome(q, true) AS same_err,
       left(outcome(q, true), 5) AS sqlstate
FROM win_cases
ORDER BY label COLLATE "C";
DELETE FROM ev_win WHERE id = 99999;

-- An unbounded calendar key can overflow independently of a malformed recordset.
INSERT INTO ev_win VALUES (99999, 2, 'b0', '400000-01-01', '123'::jsonb);
SELECT shared_copy(unbounded.q), outcome(unbounded.q, false) = outcome(unbounded.q, true) AS same_err,
       left(outcome(unbounded.q, true), 5) AS sqlstate
FROM win_cases, LATERAL (SELECT replace(q, $$WHERE e.d BETWEEN date '1900-01-01' AND date '2100-01-01'$$, '') AS q) unbounded
WHERE label = 'pos: window lag + non-part WHERE + 2-hop month series' \g (format=unaligned)
DELETE FROM ev_win WHERE id = 99999;

-- 6. Fix 2b (multi-table EXISTS sharing same SRF) + Micro-Fix D (materialized CTE Scan barrier)
CREATE TABLE ev_win_dim (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO ev_win_dim VALUES (1, 'ka'), (2, 'kb'), (3, 'ka'), (4, 'kb');
CREATE TABLE ev_win_maps (kind text NOT NULL, k text NOT NULL, m text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO ev_win_maps VALUES ('ka', 'k0', 'k0'), ('kb', 'k1', 'k1');
ANALYZE ev_win_dim, ev_win_maps;

CREATE FUNCTION cte_scan_count(q text, cname text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text; n int := 0;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ ('CTE Scan on ' || cname || '\M') THEN n := n + 1; END IF;
	END LOOP;
	RETURN n;
END $$;

CREATE TABLE cte_fix_cases (label text PRIMARY KEY, cname text NOT NULL, q text NOT NULL);
INSERT INTO cte_fix_cases VALUES
	('fix2b pos: multi-table EXISTS same SRF', 'base_facts',
	 $q$WITH base_facts AS (
	           SELECT e.id, e.a, e.b, e.items, dim.kind
	           FROM ev_win e
	           INNER JOIN ev_win_dim dim ON dim.id = e.a
	           WHERE EXISTS (
	             SELECT 1
	             FROM LATERAL (
	               SELECT it.k, it.v
	               FROM jsonb_to_recordset(e.items) AS it(k text, v int)
	               WHERE it.v IS NOT NULL
	             ) o
	             LEFT JOIN LATERAL (
	               SELECT m.m FROM ev_win_maps m
	               WHERE m.kind = dim.kind AND m.k = o.k
	               LIMIT 1
	             ) rm ON true
	             WHERE COALESCE(rm.m, o.k) = 'k0'
	           )
	         ),
	         mapped_rows AS MATERIALIZED (
	           SELECT bf.a, o.v
	           FROM base_facts bf
	           INNER JOIN LATERAL (
	             SELECT it.k, it.v
	             FROM jsonb_to_recordset(bf.items) AS it(k text, v int)
	             WHERE it.v IS NOT NULL
	           ) o ON true
	           WHERE o.k = 'k0'
	         )
	    SELECT a, sum(v)::bigint AS sv FROM mapped_rows GROUP BY a
	    UNION ALL
	    SELECT bf.a, sum(o.v)::bigint FROM base_facts bf
	    INNER JOIN LATERAL (
	      SELECT it.k, it.v
	      FROM jsonb_to_recordset(bf.items) AS it(k text, v int)
	      WHERE it.v IS NOT NULL
	    ) o ON true
	    GROUP BY bf.a$q$),
	('fix2b neg: extra raising expr in EXISTS', 'base_facts',
	 $q$WITH base_facts AS (
	           SELECT e.id, e.a, e.b, e.items, dim.kind
	           FROM ev_win e
	           INNER JOIN ev_win_dim dim ON dim.id = e.a
	           WHERE EXISTS (
	             SELECT 1
	             FROM LATERAL (
	               SELECT it.k, it.v
	               FROM jsonb_to_recordset(e.items) AS it(k text, v int)
	               WHERE it.v IS NOT NULL
	             ) o
	             LEFT JOIN LATERAL (
	               SELECT m.m FROM ev_win_maps m
	               WHERE m.kind = dim.kind AND m.k = o.k
	               LIMIT 1
	             ) rm ON true
	             WHERE (1 / o.v) > 0 AND COALESCE(rm.m, o.k) = 'k0'
	           )
	         )
	    SELECT bf.a, sum(o.v)::bigint FROM base_facts bf
	    INNER JOIN LATERAL (
	      SELECT it.k, it.v FROM jsonb_to_recordset(bf.items) AS it(k text, v int) WHERE it.v IS NOT NULL
	    ) o ON true
	    GROUP BY bf.a
	    UNION ALL
	    SELECT bf.a, count(*)::bigint FROM base_facts bf
	    INNER JOIN LATERAL (
	      SELECT it.k, it.v FROM jsonb_to_recordset(bf.items) AS it(k text, v int) WHERE it.v IS NOT NULL
	    ) o ON true
	    GROUP BY bf.a$q$),
	('fix2b neg: mismatched SRF coltype in EXISTS', 'base_facts',
	 $q$WITH base_facts AS (
	           SELECT e.id, e.a, e.b, e.items, dim.kind
	           FROM ev_win e
	           INNER JOIN ev_win_dim dim ON dim.id = e.a
	           WHERE EXISTS (
	             SELECT 1
	             FROM LATERAL (
	               SELECT it.k, it.v
	               FROM jsonb_to_recordset(e.items) AS it(k text, v text)
	               WHERE it.v IS NOT NULL
	             ) o
	             LEFT JOIN LATERAL (
	               SELECT m.m FROM ev_win_maps m
	               WHERE m.kind = dim.kind AND m.k = o.k
	               LIMIT 1
	             ) rm ON true
	             WHERE COALESCE(rm.m, o.k) = 'k0'
	           )
	         )
	    SELECT bf.a, sum(o.v)::bigint FROM base_facts bf
	    INNER JOIN LATERAL (
	      SELECT it.k, it.v FROM jsonb_to_recordset(bf.items) AS it(k text, v int) WHERE it.v IS NOT NULL
	    ) o ON true
	    GROUP BY bf.a
	    UNION ALL
	    SELECT bf.a, count(*)::bigint FROM base_facts bf
	    INNER JOIN LATERAL (
	      SELECT it.k, it.v FROM jsonb_to_recordset(bf.items) AS it(k text, v int) WHERE it.v IS NOT NULL
	    ) o ON true
	    GROUP BY bf.a$q$),
	('fix2b neg: cross-level it.k = k0 + o.k = k1', 'base_facts',
	 $q$WITH base_facts AS (SELECT e.id, e.a, e.b, e.items, dim.kind FROM ev_win e INNER JOIN ev_win_dim dim ON dim.id = e.a
	      WHERE EXISTS (SELECT 1 FROM LATERAL (SELECT it.k, it.v FROM jsonb_to_recordset(e.items) AS it(k text, v int) WHERE it.k = 'k0') o WHERE o.k = 'k1'))
	    SELECT bf.a, sum(o.v)::bigint FROM base_facts bf INNER JOIN LATERAL (SELECT it.k, it.v FROM jsonb_to_recordset(bf.items) AS it(k text, v int) WHERE it.v IS NOT NULL) o ON true GROUP BY bf.a
	    UNION ALL SELECT bf.a, count(*)::bigint FROM base_facts bf INNER JOIN LATERAL (SELECT it.k, it.v FROM jsonb_to_recordset(bf.items) AS it(k text, v int) WHERE it.v IS NOT NULL) o ON true GROUP BY bf.a$q$),
	('microd pos: mat CTE barrier outer WHERE', 'inner_cte',
	 $q$WITH inner_cte AS MATERIALIZED (
	           SELECT e.id, e.a, e.b, e.items
	           FROM ev_win e
	           WHERE (e.items -> 0 ->> 'v')::int > 0
	         ),
	         shared_rows AS (
	           SELECT i.id, i.a, i.b, sum(it.v)::bigint AS sv
	           FROM inner_cte i
	           CROSS JOIN LATERAL jsonb_to_recordset(i.items) AS it(k text, v int)
	           GROUP BY i.id, i.a, i.b
	         ),
	         peer_agg AS MATERIALIZED (
	           SELECT s.a, count(*) AS peers FROM shared_rows s WHERE s.b = 'b1' GROUP BY s.a
	         )
	    SELECT s.id, s.a, s.sv, p.peers
	    FROM shared_rows s LEFT JOIN peer_agg p ON p.a = s.a
	    WHERE s.b = 'b0' AND s.a IS NOT NULL$q$),
	('microd neg: outer LIMIT 1', 'inner_cte',
	 $q$WITH inner_cte AS MATERIALIZED (
	           SELECT e.id, e.a, e.b, e.items
	           FROM ev_win e
	           WHERE (e.items -> 0 ->> 'v')::int > 0
	         ),
	         shared_rows AS (
	           SELECT i.id, i.a, i.b, sum(it.v)::bigint AS sv
	           FROM inner_cte i
	           CROSS JOIN LATERAL jsonb_to_recordset(i.items) AS it(k text, v int)
	           GROUP BY i.id, i.a, i.b
	         ),
	         peer_agg AS MATERIALIZED (
	           SELECT s.a, count(*) AS peers FROM shared_rows s WHERE s.b = 'b1' GROUP BY s.a
	         )
	    SELECT s.id, s.a, s.sv, p.peers
	    FROM shared_rows s LEFT JOIN peer_agg p ON p.a = s.a
	    WHERE s.b = 'b0'
	    ORDER BY s.id LIMIT 1$q$),
	('microd neg: outer WHERE false', 'inner_cte',
	 $q$WITH inner_cte AS MATERIALIZED (
	           SELECT e.id, e.a, e.b, e.items
	           FROM ev_win e
	           WHERE (e.items -> 0 ->> 'v')::int > 0
	         ),
	         shared_rows AS (
	           SELECT i.id, i.a, i.b, sum(it.v)::bigint AS sv
	           FROM inner_cte i
	           CROSS JOIN LATERAL jsonb_to_recordset(i.items) AS it(k text, v int)
	           GROUP BY i.id, i.a, i.b
	         ),
	         peer_agg AS MATERIALIZED (
	           SELECT s.a, count(*) AS peers FROM shared_rows s WHERE s.b = 'b1' GROUP BY s.a
	         )
	    SELECT s.id, s.a, s.sv, p.peers
	    FROM shared_rows s LEFT JOIN peer_agg p ON p.a = s.a
	    WHERE false$q$),
	('microd neg: outer raising WHERE div0', 'inner_cte',
	 $q$WITH inner_cte AS MATERIALIZED (
	           SELECT e.id, e.a, e.b, e.items
	           FROM ev_win e
	           WHERE (e.items -> 0 ->> 'v')::int > 0
	         ),
	         shared_rows AS (
	           SELECT i.id, i.a, i.b, sum(it.v)::bigint AS sv
	           FROM inner_cte i
	           CROSS JOIN LATERAL jsonb_to_recordset(i.items) AS it(k text, v int)
	           GROUP BY i.id, i.a, i.b
	         ),
	         peer_agg AS MATERIALIZED (
	           SELECT s.a, count(*) AS peers FROM shared_rows s WHERE s.b = 'b1' GROUP BY s.a
	         )
	    SELECT s.id, s.a, s.sv, p.peers
	    FROM shared_rows s LEFT JOIN peer_agg p ON p.a = s.a
	    WHERE 1 / (s.a - 2) > 0$q$),
	('microd neg: outer EC-contradictory WHERE', 'inner_cte',
	 $q$WITH inner_cte AS MATERIALIZED (
	           SELECT e.id, e.a, e.b, e.items
	           FROM ev_win e
	           WHERE (e.items -> 0 ->> 'v')::int > 0
	         ),
	         shared_rows AS MATERIALIZED (
	           SELECT i.id, i.a, i.b, sum(it.v)::bigint AS sv
	           FROM inner_cte i
	           CROSS JOIN LATERAL jsonb_to_recordset(i.items) AS it(k text, v int)
	           GROUP BY i.id, i.a, i.b
	         )
	    SELECT sum(s.sv) AS s, NULL::bigint AS p
	    FROM shared_rows s
	    WHERE s.b = 'b0' AND s.b = 'b1'
	    UNION ALL
	    SELECT count(*), NULL::bigint FROM inner_cte WHERE id < 0$q$);

SELECT label, cte_scan_count(q, cname) AS target_cte_scans,
       p.agg_scans >= 1 AS used_sift,
       outcome(q, false) = outcome(q, true) AS same_ok
FROM cte_fix_cases, LATERAL plan_counts(q) p
WHERE label <> 'microd neg: outer raising WHERE div0'
ORDER BY label COLLATE "C";

SELECT label, cte_scan_count(q, cname) AS target_cte_scans,
       outcome(q, false) = outcome(q, true) AS same_ok
FROM cte_fix_cases
WHERE label = 'microd neg: outer raising WHERE div0';

INSERT INTO ev_win VALUES (99999, 2, 'b2', '2025-01-15', '[{"k":"k0","v":"bad"}]'::jsonb);
SELECT label, cte_scan_count(q, cname) AS target_cte_scans,
       outcome(q, false) = outcome(q, true) AS same_err,
       left(outcome(q, true), 5) AS sqlstate
FROM cte_fix_cases
ORDER BY label COLLATE "C";
DELETE FROM ev_win WHERE id = 99999;

DROP TABLE cte_fix_cases, ev_win_maps, ev_win_dim;
DROP FUNCTION cte_scan_count(text, text);

-- 7. SQL-language SRF rejection in lateral_func_ok and LEFT JOIN RHS error parity (22012)
CREATE FUNCTION pg_temp.empty_sql_srf(j jsonb) RETURNS TABLE(k text, v int) LANGUAGE sql IMMUTABLE AS $$
  SELECT 'x'::text, 1 WHERE false;
$$;
CREATE FUNCTION pg_temp.null_sql_srf(j jsonb) RETURNS TABLE(k text, v int) LANGUAGE sql IMMUTABLE AS $$
  SELECT NULL::text, NULL::int;
$$;
INSERT INTO ev_win VALUES (99999, 2, 'b0', '2025-01-15', '123'::jsonb);
SELECT label, shared_copy(q) AS shared_copy,
       outcome(q, false) = outcome(q, true) AS same_err,
       left(outcome(q, true), 5) AS sqlstate
FROM (VALUES
	('sql empty_srf in inner lateral',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.id, e.a, e.items FROM ev_win e
	           WHERE CASE WHEN e.id = 99999 THEN 1 / (e.a - 2) ELSE 1 END <> 0
	         )
	    SELECT it.k, count(c.a)::bigint AS n
	    FROM c INNER JOIN LATERAL pg_temp.empty_sql_srf(c.items) it ON true GROUP BY it.k
	    UNION ALL SELECT NULL::text, count(c.a)::bigint FROM c WHERE c.a = 1$q$),
	('sql null_srf IS NOT NULL in inner lateral',
	 $q$WITH c AS MATERIALIZED (
	           SELECT e.id, e.a, e.items FROM ev_win e
	           WHERE CASE WHEN e.id = 99999 THEN 1 / (e.a - 2) ELSE 1 END <> 0
	         )
	    SELECT it.k, count(c.a)::bigint AS n
	    FROM c INNER JOIN LATERAL (SELECT k, v FROM pg_temp.null_sql_srf(c.items) WHERE v IS NOT NULL) it ON true GROUP BY it.k
	    UNION ALL SELECT NULL::text, count(c.a)::bigint FROM c WHERE c.a = 1$q$)
) v(label, q) ORDER BY label;
DELETE FROM ev_win WHERE id = 99999;

CREATE TABLE facts_lj (id int PRIMARY KEY, grp int NOT NULL, k1 int NOT NULL, denom int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts_lj SELECT i, i % 5, i % 10, CASE WHEN i = 45000 THEN 0 ELSE 1 END FROM generate_series(1, 50000) i;
CREATE INDEX facts_lj_col ON facts_lj USING sift_col (id, grp, k1, denom);
VACUUM (FREEZE, ANALYZE) facts_lj;

SELECT label,
       outcome(q, false) AS pg_out,
       outcome(q, true) AS sift_out,
       outcome(q, false) = outcome(q, true) AS same_err
FROM (VALUES
	('left join 1-row values into GROUP BY id',
	 $q$WITH v(k) AS (VALUES (1)),
	         p AS (SELECT k FROM (SELECT k FROM v) s),
	         bad AS (SELECT id, grp, (1 / denom) AS y FROM facts_lj)
	    SELECT 'a' AS tag, sum(sub.s)::bigint AS c
	    FROM p LEFT JOIN (SELECT id, sum(y) AS s FROM bad GROUP BY id) sub ON p.k = sub.id
	    UNION ALL SELECT 'b', count(*) FROM bad WHERE id <= 40000
	    UNION ALL SELECT 'c', sum(grp) FROM bad WHERE id <= 40000$q$),
	('left join 1-row values prunes UNION ALL arm',
	 $q$WITH p2(k) AS (VALUES (1)),
	         bad AS (SELECT id, grp, (1 / denom) AS y FROM facts_lj)
	    SELECT p2.k, g.tag, g.sv FROM p2
	    LEFT JOIN (
	      SELECT 1 AS k, 'a' AS tag, count(*) AS sv FROM bad WHERE id <= 40000
	      UNION ALL
	      SELECT 2 AS k, 'b' AS tag, sum(y) AS sv FROM bad
	    ) g ON g.k = p2.k$q$),
	('left join 2-row values index scan skips raising WHERE',
	 $q$WITH p(k) AS (VALUES (1), (2)),
	         bad AS (SELECT id, grp, k1 FROM facts_lj WHERE 1 / denom = 1)
	    SELECT 'a' AS tag, count(*) AS c FROM p LEFT JOIN bad ON p.k = bad.id
	    UNION ALL SELECT 'b', count(*) FROM bad WHERE id <= 40000
	    UNION ALL SELECT 'c', sum(k1) FROM bad WHERE id <= 40000$q$),
	('left join 2-row NULL values into GROUP BY id',
	 $q$WITH p(k) AS (VALUES (NULL::int), (NULL::int)),
	         bad AS (SELECT id, grp, (1 / denom) AS y FROM facts_lj)
	    SELECT 'a' AS tag, sum(sub.s)::bigint AS c
	    FROM p LEFT JOIN (SELECT id, sum(y) AS s FROM bad GROUP BY id) sub ON p.k = sub.id
	    UNION ALL SELECT 'b', count(*) FROM bad WHERE id <= 40000
	    UNION ALL SELECT 'c', sum(grp) FROM bad WHERE id <= 40000$q$),
	('left join 2-row duplicate values into GROUP BY id',
	 $q$WITH p(k) AS (VALUES (1), (1)),
	         bad AS (SELECT id, grp, (1 / denom) AS y FROM facts_lj)
	    SELECT 'a' AS tag, sum(sub.s)::bigint AS c
	    FROM p LEFT JOIN (SELECT id, sum(y) AS s FROM bad GROUP BY id) sub ON p.k = sub.id
	    UNION ALL SELECT 'b', count(*) FROM bad WHERE id <= 40000
	    UNION ALL SELECT 'c', sum(grp) FROM bad WHERE id <= 40000$q$),
	('left join 2-row values with 1-row generate_series',
	 $q$WITH v(lo, hi) AS (VALUES (1, 1), (5, 1)), p AS (SELECT generate_series(lo, hi) AS k FROM v), bad AS (SELECT id, grp, (1 / denom) AS y FROM facts_lj)
	    SELECT p.k, g.tag, g.sv FROM p LEFT JOIN (SELECT 1 AS k, 'a' AS tag, count(*) AS sv FROM bad WHERE id <= 40000 GROUP BY grp UNION ALL SELECT 2, 'b', sum(y) FROM bad GROUP BY grp) g ON g.k = p.k$q$),
	('left join 2-row values with 1-row FROM generate_series',
	 $q$WITH v(lo, hi) AS (VALUES (1, 1), (5, 1)), p AS (SELECT gs AS k FROM v, generate_series(lo, hi) gs), bad AS (SELECT id, grp, (1 / denom) AS y FROM facts_lj)
	    SELECT p.k, g.tag, g.sv FROM p LEFT JOIN (SELECT 1 AS k, 'a' AS tag, count(*) AS sv FROM bad WHERE id <= 40000 GROUP BY grp UNION ALL SELECT 2, 'b', sum(y) FROM bad GROUP BY grp) g ON g.k = p.k$q$)
) v(label, q)
ORDER BY label;

CREATE TABLE facts_lj_t2 (LIKE facts_lj) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts_lj_t2 SELECT * FROM facts_lj;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'on', false); END IF; END $$;
CREATE TABLE facts_lj_t1 (LIKE facts_lj) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts_lj_t1 SELECT * FROM facts_lj;
CREATE TABLE facts_lj_c1 (LIKE facts_lj) WITH (autovacuum_enabled = false);
INSERT INTO facts_lj_c1 SELECT * FROM facts_lj;
CREATE INDEX facts_lj_c1_col ON facts_lj_c1 USING sift_col (id, grp, k1, denom);
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
VACUUM (FREEZE, ANALYZE) facts_lj_t2, facts_lj_t1, facts_lj_c1;

SELECT t || ': ' || v.label AS label, outcome(format(v.q, t), false) AS pg_out, outcome(format(v.q, t), true) AS sift_out, outcome(format(v.q, t), false) = outcome(format(v.q, t), true) AS same_err
FROM unnest(ARRAY['facts_lj', 'facts_lj_c1', 'facts_lj_t2', 'facts_lj_t1']) t, (VALUES
	('const join key on multi-row spine LEFT JOIN',
	 $q$WITH v(a) AS (VALUES (1), (2)), p AS (SELECT 1 AS k, a FROM v), bad AS (SELECT id, grp, (1 / denom) AS y FROM %I)
	    SELECT p.k, g.tag, g.sv FROM p LEFT JOIN (SELECT 1 AS k, 'a' AS tag, count(*) AS sv FROM bad WHERE id <= 40000 GROUP BY grp UNION ALL SELECT 2, 'b', sum(y) FROM bad GROUP BY grp) g ON g.k = p.k$q$),
	('2-hop CTE NULL::jsonb lhs_col_nonconst',
	 $q$WITH c0 AS (SELECT e.id, e.grp, e.denom, NULL::jsonb AS items FROM %I e), c1 AS MATERIALIZED (SELECT c0.id, c0.grp, c0.items FROM c0 WHERE 1 / c0.denom = 1)
	    SELECT it.k, count(c1.grp)::bigint FROM c1 INNER JOIN LATERAL jsonb_to_recordset(c1.items) AS it(k text, v int) ON true GROUP BY it.k UNION ALL SELECT NULL::text, count(c1.grp)::bigint FROM c1 WHERE c1.id <= 40000$q$),
	('subquery NULL::jsonb lhs_col_nonconst',
	 $q$WITH c1 AS MATERIALIZED (SELECT s.id, s.grp, s.items FROM (SELECT e.id, e.grp, e.denom, NULL::jsonb AS items FROM %I e) s WHERE 1 / s.denom = 1)
	    SELECT it.k, count(c1.grp)::bigint FROM c1 INNER JOIN LATERAL jsonb_to_recordset(c1.items) AS it(k text, v int) ON true GROUP BY it.k UNION ALL SELECT NULL::text, count(c1.grp)::bigint FROM c1 WHERE c1.id <= 40000$q$)
) v(label, q)
ORDER BY t COLLATE "C", v.label COLLATE "C";

DROP TABLE facts_lj_t2, facts_lj_t1, facts_lj_c1, facts_lj;

RESET seq_page_cost;
DROP TABLE win_cases, ev_win;
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		EXECUTE 'RESET sift.test_create_format1';
	END IF;
END $$;

-- 7. CTE scope stack resolution in srf_arg_checked_for():
--    (a) inner CHECK-constrained CTE shadowing an outer unchecked CTE must NOT suppress 22023;
--    (b) 2-hop CTE chain (t -> c -> m) over CHECK-constrained table safely inlines.
CREATE TABLE chk_arr (id int PRIMARY KEY, doc jsonb NOT NULL, CONSTRAINT chk_arr_is_arr CHECK (jsonb_typeof(doc) = 'array')) WITH (autovacuum_enabled = false);
INSERT INTO chk_arr SELECT i, '[1, 2]'::jsonb FROM generate_series(1, 500) i;
CREATE INDEX chk_arr_col ON chk_arr USING sift_col (id, doc);
CREATE TABLE unchk_arr (id int PRIMARY KEY, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO unchk_arr SELECT i, '[1, 2]'::jsonb FROM generate_series(1, 500) i;
INSERT INTO unchk_arr VALUES (99999, '"bad"'::jsonb);
CREATE INDEX unchk_arr_col ON unchk_arr USING sift_col (id, doc);
VACUUM (FREEZE, ANALYZE) chk_arr, unchk_arr;

SELECT label,
       shared_copy(q) AS has_cte,
       outcome(q, false) = outcome(q, true) AS same_outcome,
       left(outcome(q, true), 5) AS outcome_prefix
FROM (VALUES
	('shadowed_outer_unchecked_raises',
	 $q$WITH t AS (SELECT id, doc FROM unchk_arr),
	         d AS (SELECT id, doc FROM t),
	         c AS MATERIALIZED (
	           WITH t AS (SELECT id, doc FROM chk_arr)
	           SELECT d.id, elem FROM d CROSS JOIN LATERAL jsonb_array_elements(d.doc) AS elem
	         )
	    SELECT count(*) FROM c WHERE false
	    UNION ALL
	    SELECT count(*) FROM c$q$),
	('two_hop_checked_chain_inlines',
	 $q$WITH t AS (SELECT id, doc FROM chk_arr),
	         d AS (SELECT id, doc FROM t),
	         c AS MATERIALIZED (
	           SELECT d.id, elem FROM d CROSS JOIN LATERAL jsonb_array_elements(d.doc) AS elem
	         )
	    SELECT count(*) FROM c WHERE false
	    UNION ALL
	    SELECT count(*) FROM c$q$)
) v(label, q) ORDER BY label;

DROP TABLE chk_arr, unchk_arr;

DROP TABLE cte_cases, empty_dim, ev, ev_dim;
DROP FUNCTION mk_nested(int), mk_fanout(int), outcome(text, bool), plan_counts(text), shared_copy(text);
DROP EXTENSION pg_sift_helpers;
