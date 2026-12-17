-- End-to-end OLAP (partitions and a long report): UNION ALL of two arms over the 64 partitions (one of them prunes every partition) with a LEFT JOIN LATERAL
-- LIMIT 1, and a twelve-CTE report over facts_part, facts and three dimensions. Default cost mode (sift.agg_force = off). Every query returns the same rows
-- with sift.enable_agg on and off; the plan checks are the ratchet of the OLAP planning phases (-- PHASE(Qn) EXPECT_PLAN: the plan that phase locks).
\ir test/common/sql/agg/e2e_suite_base.sql

CREATE TEMP TABLE cases (id text PRIMARY KEY, q text NOT NULL);
INSERT INTO cases VALUES
	('union_64_parts_lateral', $$SELECT u.arm, u.region_id, u.n, l.top_id, l.amount FROM (SELECT 'part' AS arm, region_id, count(*) AS n FROM facts_part WHERE occurred_at >= '2024-03-01' GROUP BY 2
		UNION ALL SELECT 'none', region_id, count(*) FROM facts_part WHERE id > 5000 GROUP BY 2) u
		LEFT JOIN LATERAL (SELECT f.id AS top_id, f.amount FROM facts f WHERE f.region_id = u.region_id ORDER BY f.amount DESC, f.id LIMIT 1) l ON true$$),
	('twelve_cte_64_parts', $$WITH
		p_month AS (SELECT date_trunc('month', occurred_at) AS m, region_id, sum(amount) AS s, count(*) AS n FROM facts_part GROUP BY 1, 2),
		p_scope AS (SELECT f.region_id, count(*) AS n FROM facts_part f JOIN scope_pairs p ON p.member_id = f.entity_id WHERE p.scope_key = 4 GROUP BY 1),
		f_month AS (SELECT date_trunc('month', occurred_at) AS m, region_id, sum(amount) AS s FROM facts GROUP BY 1, 2),
		f_cat AS (SELECT f.region_id, c.brand, sum(f.qty) AS q FROM facts f JOIN dim_categories c ON c.id = f.category_id GROUP BY 1, 2),
		f_top AS (SELECT region_id, max(q) AS q FROM f_cat GROUP BY 1),
		f_brand AS (SELECT c.region_id, min(c.brand) AS brand FROM f_cat c JOIN f_top t ON t.region_id = c.region_id AND t.q = c.q GROUP BY 1),
		acc AS (SELECT a.region_id, t.segment, count(*) AS accounts FROM dim_accounts a JOIN dim_tiers t ON t.id = a.tier_id GROUP BY 1, 2),
		acc_hi AS (SELECT region_id, sum(accounts) AS accounts FROM acc WHERE segment = 'hi' GROUP BY 1),
		both_arms AS (SELECT m, region_id, s, 'part' AS src FROM p_month UNION ALL SELECT m, region_id, s, 'full' FROM f_month),
		blend AS (SELECT region_id, src, sum(s) AS s FROM both_arms GROUP BY 1, 2),
		share AS (SELECT p.region_id, p.s AS part_s, f.s AS full_s FROM blend p JOIN blend f ON f.region_id = p.region_id AND f.src = 'full' WHERE p.src = 'part'),
		report AS (SELECT r.id AS region_id, r.continent, s.part_s, s.full_s, b.brand, h.accounts, ps.n AS scoped FROM dim_regions r
			LEFT JOIN share s ON s.region_id = r.id LEFT JOIN f_brand b ON b.region_id = r.id LEFT JOIN acc_hi h ON h.region_id = r.id
			LEFT JOIN p_scope ps ON ps.region_id = r.id)
		SELECT * FROM report$$);

-- 1. exact parity, every query
SELECT id, nrows(q) AS n, parity(q), parity(q, true) AS forced FROM cases ORDER BY id;

-- 2. plans
-- PHASE(Q0) EXPECT_PLAN: twelve_cte_64_parts explain_why reports each scoped arm of the report on its own
-- PHASE(Q1) EXPECT_PLAN: union_64_parts_lateral-twelve_cte_64_parts one statement-scoped PartSignature (three-part template costing, parts_none for the arm of union_64_parts_lateral that prunes every partition)
-- PHASE(Q2) EXPECT_PLAN: union_64_parts_lateral the lateral LIMIT 1 as a SIP join
SELECT id, pushed(q) FROM cases ORDER BY id;
SELECT sift_helpers.plan_text(q) ~ 'One-Time Filter: false' AS s29_none_pruned FROM cases WHERE id = 'union_64_parts_lateral';

-- 3. diagnostics
SELECT id, why(q) FROM cases ORDER BY id;
SELECT count(*) > 1 AS report_arms FROM sift.explain_why((SELECT q FROM cases WHERE id = 'twelve_cte_64_parts'));

DROP SCHEMA e2e_agg CASCADE;
RESET search_path;
DROP EXTENSION pg_sift_helpers;
