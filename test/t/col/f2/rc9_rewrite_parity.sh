#!/usr/bin/env bash
# RC9 Pillar 2: Zero-Hint Complex SQL Matching (CTE lineage, per-arm UNION ALL cube
# selection, batched LATERAL, EXISTS membership canonicalization, conditional FILTER
# streams, and ROLLUP/GROUPING SETS) with exact bidirectional EXCEPT ALL parity.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init rp 2 "autovacuum = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0"
node_start rp || bail "start failed"

sql rp "CREATE EXTENSION pg_sift" \
	"CREATE TABLE dim_pairs (member_id int NOT NULL, scope_key int NOT NULL, tier text NOT NULL, PRIMARY KEY (member_id, scope_key))" \
	"INSERT INTO dim_pairs SELECT m, 1 + (m * 13 + j * 5) % 8, CASE WHEN m % 2 = 0 THEN 't_even' ELSE 't_odd' END FROM generate_series(1, 120) m, generate_series(0, 1) j GROUP BY 1, 2, 3" \
	"CREATE TABLE facts (id int PRIMARY KEY, member_id int NOT NULL, grp int NOT NULL, cat_id int NOT NULL, flag int NOT NULL, amount int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + (i * 29) % 120, i % 6, i % 4, i % 3, (i % 40) + 1, CASE WHEN i % 31 = 0 THEN timestamptz '2025-04-01 00:00:00Z' END FROM generate_series(1, 3000) i" \
	"CREATE TABLE other_facts (id int PRIMARY KEY, member_id int NOT NULL, grp int NOT NULL, cat_id int NOT NULL, flag int NOT NULL, amount int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false)" \
	"INSERT INTO other_facts SELECT i, 1 + (i * 19) % 120, i % 6, i % 4, (i + 1) % 3, (i % 30) + 5, CASE WHEN i % 29 = 0 THEN timestamptz '2025-04-01 00:00:00Z' END FROM generate_series(1, 1500) i" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, member_id, grp, cat_id, flag, amount, deleted_at)" \
	"CREATE INDEX facts_preagg ON facts USING sift_preagg (grp, cat_id) WITH (base = 'facts_col', measures = 'count(*), sum(amount)') WHERE deleted_at IS NULL" \
	"CREATE INDEX other_facts_col ON other_facts USING sift_col (id, member_id, grp, cat_id, flag, amount, deleted_at)" \
	"CREATE INDEX other_facts_preagg ON other_facts USING sift_preagg (grp, cat_id) WITH (base = 'other_facts_col', measures = 'count(*), sum(amount)') WHERE deleted_at IS NULL" \
	"VACUUM (FREEZE, ANALYZE) facts, other_facts" \
	"ANALYZE dim_pairs" \
	"CREATE FUNCTION rp_parity(q text) RETURNS int LANGUAGE plpgsql AS \$\$
	DECLARE d int;
	BEGIN
		SET LOCAL sift.enable_agg = on;
		EXECUTE 'CREATE TEMP TABLE _rp_on ON COMMIT DROP AS ' || q;
		SET LOCAL sift.enable_agg = off;
		EXECUTE 'CREATE TEMP TABLE _rp_off ON COMMIT DROP AS ' || q;
		SELECT count(*) INTO d FROM ((SELECT * FROM _rp_on EXCEPT ALL SELECT * FROM _rp_off) UNION ALL (SELECT * FROM _rp_off EXCEPT ALL SELECT * FROM _rp_on)) x;
		DROP TABLE _rp_on, _rp_off;
		RETURN d;
	END \$\$" >/dev/null || bail "setup failed"

# 1. CTE lineage with restated IN and EXISTS predicates
check "CTE lineage restated IN predicate parity" \
	test "$(sql rp "SELECT rp_parity(\$\$
		WITH active_members AS (SELECT member_id FROM dim_pairs WHERE scope_key = 3),
		     scoped_members AS (SELECT d.member_id, d.tier FROM dim_pairs d JOIN active_members a ON a.member_id = d.member_id WHERE d.scope_key = 3)
		SELECT f.grp, count(*), sum(f.amount)
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.member_id IN (SELECT s.member_id FROM scoped_members s WHERE s.member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 3))
		GROUP BY 1
	\$\$)")" == 0

check "CTE lineage restated EXISTS predicate parity" \
	test "$(sql rp "SELECT rp_parity(\$\$
		WITH active_members AS (SELECT member_id, scope_key FROM dim_pairs WHERE scope_key = 2)
		SELECT f.grp, count(*), sum(f.amount)
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND EXISTS (SELECT 1 FROM active_members a WHERE a.member_id = f.member_id AND a.scope_key = 2)
		GROUP BY 1
	\$\$)")" == 0

# 2. Per-arm UNION ALL cube selection + conditional FILTER streams
check "per-arm UNION ALL with conditional FILTER streams parity" \
	test "$(sql rp "SELECT rp_parity(\$\$
		SELECT arm, grp, cat_id,
		       count(*) AS total_n,
		       count(*) FILTER (WHERE flag = 0) AS f0_n,
		       sum(amount) FILTER (WHERE flag IN (1, 2)) AS f12_sum,
		       avg(amount) AS avg_amt
		FROM (
			SELECT 'a'::text AS arm, grp, cat_id, flag, amount FROM facts WHERE deleted_at IS NULL
			UNION ALL
			SELECT 'b'::text AS arm, grp, cat_id, flag, amount FROM other_facts WHERE deleted_at IS NULL
		) u
		GROUP BY 1, 2, 3
	\$\$)")" == 0

# 3. UNION ALL composed with EXISTS membership inside arms + FILTER
check "UNION ALL composed with EXISTS and FILTER parity" \
	test "$(sql rp "SELECT rp_parity(\$\$
		SELECT grp,
		       count(*) AS n,
		       sum(amount) FILTER (WHERE flag = 1) AS s1
		FROM (
			SELECT f.grp, f.flag, f.amount, f.member_id FROM facts f WHERE f.deleted_at IS NULL
			UNION ALL
			SELECT o.grp, o.flag, o.amount, o.member_id FROM other_facts o WHERE o.deleted_at IS NULL
		) u
		WHERE EXISTS (SELECT 1 FROM dim_pairs p WHERE p.member_id = u.member_id AND p.scope_key = 4)
		GROUP BY 1
	\$\$)")" == 0

# 4. Batched LATERAL (VALUES buckets + LEFT JOIN LATERAL) with aggregation
check "batched LATERAL with VALUES buckets parity" \
	test "$(sql rp "SELECT rp_parity(\$\$
		WITH buckets(bname, lo, hi) AS (
			VALUES ('low', 1, 15), ('mid', 16, 30), ('high', 31, 50)
		)
		SELECT b.bname, f.grp, count(*), sum(f.amount)
		FROM buckets b
		CROSS JOIN LATERAL (
			SELECT grp, amount FROM facts
			WHERE deleted_at IS NULL AND amount BETWEEN b.lo AND b.hi
		) f
		GROUP BY 1, 2
	\$\$)")" == 0

# 5. Conditional FILTER (WHERE EXISTS (...)) canonicalization
check "FILTER (WHERE EXISTS) canonicalization parity" \
	test "$(sql rp "SELECT rp_parity(\$\$
		SELECT f.grp,
		       count(*) AS all_n,
		       count(*) FILTER (WHERE EXISTS (SELECT 1 FROM dim_pairs p WHERE p.member_id = f.member_id AND p.scope_key = 1)) AS s1_n,
		       sum(f.amount) FILTER (WHERE f.flag = 0 AND EXISTS (SELECT 1 FROM dim_pairs p WHERE p.member_id = f.member_id AND p.tier = 't_even')) AS even_sum
		FROM facts f
		WHERE f.deleted_at IS NULL
		GROUP BY 1
	\$\$)")" == 0

# 6. ROLLUP + CTE + EXISTS + FILTER composition
check "ROLLUP with CTE, EXISTS, and FILTER parity" \
	test "$(sql rp "SELECT rp_parity(\$\$
		WITH scoped AS (
			SELECT f.grp, f.cat_id, f.flag, f.amount
			FROM facts f
			WHERE f.deleted_at IS NULL
			  AND EXISTS (SELECT 1 FROM dim_pairs p WHERE p.member_id = f.member_id AND p.scope_key IN (1, 3, 5))
		)
		SELECT grp, cat_id, GROUPING(grp, cat_id) AS gmask,
		       count(*) AS n,
		       sum(amount) FILTER (WHERE flag <> 2) AS sum_nz
		FROM scoped
		GROUP BY ROLLUP (grp, cat_id)
	\$\$)")" == 0

# 7. Shared multi-referenced CTE with UNION ALL + ROLLUP
check "multi-referenced CTE + UNION ALL + ROLLUP parity" \
	test "$(sql rp "SELECT rp_parity(\$\$
		WITH base AS (
			SELECT grp, cat_id, flag, amount
			FROM facts
			WHERE deleted_at IS NULL AND amount >= 10
		)
		SELECT 'part1'::text AS src, grp, cat_id, count(*) AS n, sum(amount) AS s
		FROM base WHERE flag = 0 GROUP BY ROLLUP (grp, cat_id)
		UNION ALL
		SELECT 'part2'::text AS src, grp, cat_id, count(*) AS n, sum(amount) AS s
		FROM base WHERE flag = 1 GROUP BY ROLLUP (grp, cat_id)
	\$\$)")" == 0

node_stop rp
finish
