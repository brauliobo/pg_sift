-- RC9 Build-Speed Lane C + Lane G efficiency gate:
-- ordered member runs (zero expanded membership spills on long runs) and
-- per-member/day cube folding before owner fan-out (K=1 / 4 / 16 fold invariance),
-- verified for exact EXCEPT ALL parity against native PostgreSQL and sift.check() = 0.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE dim_pairs (
	entity_id int NOT NULL,
	owner_id int NOT NULL,
	PRIMARY KEY (entity_id, owner_id)
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	cat int NOT NULL,
	metric int NOT NULL
) WITH (autovacuum_enabled = false);

-- 24 full granules (24 * 8192 = 196608 rows) ordered by (event_date, id) so each
-- granule mixes 4 entities in contiguous runs of 2048 rows (long runs, mixed granules).
INSERT INTO facts
SELECT i,
	   1 + ((i - 1) / 2048) % 4 AS entity_id,
	   timestamptz '2025-01-01' + (((i - 1) / 8192) * interval '1 day') + ((i % 24) * interval '1 hour'),
	   i % 5 AS cat,
	   (i * 17) % 1000 AS metric
FROM generate_series(1, 24 * 8192) i;
VACUUM ANALYZE facts;

-- Verify fan-out K=1, K=4, K=16:
-- 1) fanout_folds is invariant between K=4 and K=16 (each mixed granule folds once per member, not per owner)
-- 2) membership_spills = 0 across all K on long member runs
-- 3) exact EXCEPT ALL parity against native PG + sift.check() = 0
CREATE FUNCTION run_fanout_case(k int, OUT folds bigint, OUT spills bigint, OUT diff_rows bigint, OUT bad_checks bigint)
LANGUAGE plpgsql AS $$
DECLARE
	idx_name text := format('facts_k%s_idx', k);
BEGIN
	TRUNCATE dim_pairs;
	INSERT INTO dim_pairs
	SELECT e, o
	FROM generate_series(1, 4) e,
		 generate_series(1, k) o;
	ANALYZE dim_pairs;

	PERFORM sift._test_f2_scope_fanout_stats(true);
	EXECUTE format(
		'CREATE INDEX %I ON facts USING sift_col (id, entity_id, event_date, cat, metric) '
		'WITH (key_order = ''event_date, id'', '
		'scope = ''owner_id: entity_id -> dim_pairs(entity_id, owner_id)'')',
		idx_name);

	SELECT s.fanout_folds, s.membership_spills
	INTO folds, spills
	FROM sift._test_f2_scope_fanout_stats(false) s;

	SET LOCAL sift.agg_force = on;
	SELECT count(*) INTO diff_rows FROM (
		(
			SELECT p.owner_id, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
			FROM facts f
			JOIN dim_pairs p ON p.entity_id = f.entity_id
			WHERE p.owner_id <= LEAST(k, 4)
			GROUP BY 1
			EXCEPT ALL
			SELECT * FROM (
				WITH f AS MATERIALIZED (SELECT * FROM facts)
				SELECT p.owner_id, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
				FROM f
				JOIN dim_pairs p ON p.entity_id = f.entity_id
				WHERE p.owner_id <= LEAST(k, 4)
				GROUP BY 1
			) pg_ans
		)
		UNION ALL
		(
			SELECT * FROM (
				WITH f AS MATERIALIZED (SELECT * FROM facts)
				SELECT p.owner_id, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
				FROM f
				JOIN dim_pairs p ON p.entity_id = f.entity_id
				WHERE p.owner_id <= LEAST(k, 4)
				GROUP BY 1
			) pg_ans
			EXCEPT ALL
			SELECT p.owner_id, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
			FROM facts f
			JOIN dim_pairs p ON p.entity_id = f.entity_id
			WHERE p.owner_id <= LEAST(k, 4)
			GROUP BY 1
		)
	) d;

	EXECUTE format('SELECT count(*) FROM sift.check(%L)', idx_name) INTO bad_checks;
	EXECUTE format('DROP INDEX %I', idx_name);
END $$;

WITH res AS (
	SELECT k, r.folds, r.spills, r.diff_rows, r.bad_checks
	FROM unnest(ARRAY[1, 4, 16]) AS k,
		 LATERAL run_fanout_case(k) AS r
)
SELECT k,
	   (k > 1) = (folds > 0) AS folded_when_fanout,
	   spills = 0 AS zero_membership_spills,
	   diff_rows = 0 AS exact_parity,
	   bad_checks = 0 AS check_clean,
	   (k = 1 OR folds = (SELECT folds FROM res WHERE k = 4)) AS fold_invariant_across_k
FROM res
ORDER BY k;

DROP FUNCTION run_fanout_case(int);
DROP TABLE facts, dim_pairs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
