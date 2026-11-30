CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET sift.test_limits = 'f2_granule_rows=1024';
SET sift.agg_force = on;
SET work_mem = '64MB';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE fact (id bigserial, item_id int, ts date, deleted_at timestamptz, val int, meta jsonb);
CREATE TABLE grp (item_id int NOT NULL, grp_id int NOT NULL, deleted_at timestamptz);
CREATE UNIQUE INDEX grp_active ON grp (grp_id, item_id) WHERE deleted_at IS NULL;
INSERT INTO grp
SELECT item_id, CASE WHEN item_id <= 9 OR item_id = 40 THEN 1 ELSE 2 END, NULL
FROM generate_series(1, 40) item_id;
INSERT INTO fact
SELECT id, 1 + (id - 1) / 1500,
	CASE WHEN id % 997 <> 0 THEN date '2024-01-01' + ((id - 1) * 731 / 60000) END,
	CASE WHEN id % 100 = 0 THEN timestamptz '2025-12-31 00:00:00+00' END,
	id % 17, jsonb_build_object('score', (id % 5 + 1)::float8)
FROM generate_series(1, 60000) id; -- 59 granules over 24 months exercise the one-month read ratio.
CREATE INDEX fact_col ON fact USING sift_col (id, item_id, ts, deleted_at, val, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.* float8',
	scope = 'grp_id: item_id -> grp(item_id, grp_id) using grp_active');
VACUUM (FREEZE, ANALYZE) fact;
ANALYZE grp;

CREATE FUNCTION pg_temp.measure(window_qual text, OUT same boolean, OUT kept bigint, OUT buffers bigint, OUT strides bigint)
LANGUAGE plpgsql AS $$
DECLARE
	query text := 'SELECT count(*), avg((f.meta -> ''score'')::float8) FROM fact f
		JOIN grp g ON f.item_id = g.item_id
		WHERE g.grp_id = 1 AND g.deleted_at IS NULL AND f.deleted_at IS NULL' || window_qual;
	plan jsonb;
	fast record;
	plain record;
BEGIN
	PERFORM sift._test_f2_scan_counters(true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF, SUMMARY OFF) ' || query INTO plan;
	strides := (sift._test_f2_scan_counters(true))[13];
	SELECT (node ->> 'Scope Granules Kept')::bigint,
		(node ->> 'Shared Hit Blocks')::bigint + (node ->> 'Shared Read Blocks')::bigint
	INTO kept, buffers
	FROM jsonb_path_query(plan, 'lax $.** ? (@."Custom Plan Provider" == "Sift Scope Scan")') node
	LIMIT 1;
	EXECUTE query INTO fast;
	SET LOCAL sift.enable_agg = off;
	EXECUTE query INTO plain;
	SET LOCAL sift.enable_agg = on;
	same := fast IS NOT DISTINCT FROM plain;
END $$;

\pset format unaligned
WITH
	all_time AS MATERIALIZED (SELECT * FROM pg_temp.measure('')),
	bounded AS MATERIALIZED (SELECT * FROM pg_temp.measure(' AND f.ts >= date ''2025-12-01'' AND f.ts < date ''2026-01-01''')),
	open_ended AS MATERIALIZED (SELECT * FROM pg_temp.measure(' AND f.ts >= date ''2025-12-01'''))
SELECT all_time.same AS all_time_parity, bounded.same AS bounded_parity, open_ended.same AS open_ended_parity,
	coalesce(bounded.kept * 4 < all_time.kept, false) AS bounded_granule_pass,
	coalesce(bounded.buffers * 100 < all_time.buffers * 35, false) AS bounded_buffer_pass,
	coalesce(open_ended.kept * 4 < all_time.kept, false) AS open_ended_granule_pass
FROM all_time, bounded, open_ended;

SELECT same AS stride_parity, coalesce(kept > 0 AND strides > 0, false) AS stride_pass
FROM pg_temp.measure(' AND f.ts >= date ''2025-12-25'' AND f.ts < date ''2025-12-27''');

SELECT same AS upper_only_parity, coalesce(kept > 0, false) AS upper_only_routed
FROM pg_temp.measure(' AND f.ts < date ''2024-01-18''');
SELECT same AS nullable_parity
FROM pg_temp.measure(' AND (f.ts IS NULL OR f.ts >= date ''2025-12-01'')');
\pset format aligned

DROP TABLE fact, grp;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
RESET sift.test_limits;
RESET sift.agg_force;
RESET work_mem;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
