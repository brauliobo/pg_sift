-- SOTA S13-S17 (joins and sideways information passing): a role-playing snowflake, a LEFT JOIN with an inner-joined right side, compound equi, range and
-- IS NOT DISTINCT FROM keys with NULLs, nullable NOT IN and IN (HAVING), and a cyclic eight-table join over three sift_col indexes. Default cost mode
-- (sift.agg_force = off). Every query returns the same rows with sift.enable_agg on and off; the plan checks are the ratchet of the SOTA planning phases.
\ir test/common/sql/agg/sota_base.sql

CREATE TEMP TABLE cases (id text PRIMARY KEY, q text NOT NULL);
INSERT INTO cases VALUES
	('S13', $$SELECT r1.continent AS c1, r2.continent AS c2, t.segment, count(*) AS n, sum(f.amount) AS s FROM facts f JOIN dim_accounts a ON a.id = f.entity_id
		JOIN dim_tiers t ON t.id = a.tier_id JOIN dim_regions r1 ON r1.id = a.region_id JOIN dim_regions r2 ON r2.id = f.region_id
		JOIN dim_categories c ON c.id = f.category_id WHERE c.brand IN ('brand1', 'brand2') AND r1.continent <> r2.continent GROUP BY 1, 2, 3$$),
	('S14', $$SELECT c.brand, t.segment, count(*) AS n, sum(f.qty) AS q FROM facts f LEFT JOIN (dim_accounts a JOIN dim_tiers t ON t.id = a.tier_id AND t.segment = 'hi')
		ON a.id = f.entity_id LEFT JOIN dim_categories c ON c.id = f.category_id AND c.brand <> 'brand0' GROUP BY 1, 2$$),
	('S15a', $$SELECT f.city, m.norm_label, count(*) AS n, sum(f.qty) AS q FROM facts f LEFT JOIN tag_mappings m
		ON m.code IS NOT DISTINCT FROM f.city AND m.dim_id = f.region_id GROUP BY 1, 2$$),
	('S15b', $$SELECT p.prod_id, count(*) AS n, sum(f.amount) AS s FROM facts f JOIN dim_periods p
		ON p.prod_id = f.prod_id AND f.occurred_at BETWEEN p.valid_from AND p.valid_to - interval '1 day' WHERE f.qty > 4 GROUP BY 1$$),
	('S16a', $$SELECT c.brand, f.channel, count(DISTINCT f.entity_id) AS accounts FROM facts f JOIN dim_categories c ON c.id = f.category_id
		WHERE f.city NOT IN (SELECT m.code FROM tag_mappings m WHERE m.dim_id = 1 AND m.code IS NOT NULL) AND c.name <> 'cat7' GROUP BY 1, 2$$),
	('S16b', $$SELECT f.entity_id, count(*) AS n, sum(f.qty) AS q FROM facts f
		WHERE f.entity_id IN (SELECT entity_id FROM facts GROUP BY entity_id HAVING sum(qty) > 105) GROUP BY 1$$),
	('S17', $$SELECT t.segment, r.continent, count(*) AS n, min(f.amount) AS lo, max(b.id) AS hi FROM facts f JOIN dim_accounts a ON a.id = f.entity_id
		JOIN bridge_links b ON b.entity_id = f.entity_id JOIN dim_accounts a2 ON a2.id = b.target_id AND a2.region_id = f.region_id
		JOIN dim_tiers t ON t.id = a.tier_id JOIN dim_regions r ON r.id = a2.region_id JOIN dim_categories c ON c.id = f.category_id
		JOIN scope_pairs p ON p.member_id = a.id AND p.scope_key = 4 WHERE c.brand = 'brand4' GROUP BY 1, 2$$);

-- 1. exact parity, every query
SELECT id, nrows(q) AS n, parity(q), parity(q, true) AS forced FROM cases ORDER BY id;

-- 2. plans
-- PHASE(Q1) EXPECT_PLAN: S17 try_facts() cuts the dominated join orders
-- PHASE(Q2) EXPECT_PLAN: S13-S17 one SiftJoinGraph each (multi-hop SIP for S13, IS NOT DISTINCT FROM keys for S15a, equi + range for S15b)
SELECT id, pushed(q) FROM cases ORDER BY id;

-- 3. diagnostics
SELECT id, why(q) FROM cases ORDER BY id;

DROP SCHEMA sota CASCADE;
RESET search_path;
DROP EXTENSION pg_sift_helpers;
