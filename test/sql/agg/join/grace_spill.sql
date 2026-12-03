-- The partitions of a Sift Hash Join that spilled are joined at the first level when their build files fit the budget: four times the rows write four times the bytes, not more.
-- The spill check reads the join directly. The grouped query also checks the planner’s aggregate path against PostgreSQL.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '1MB';

CREATE FUNCTION gs_tables(n int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE format('CREATE TABLE gs_f%s WITH (autovacuum_enabled = off) AS SELECT g::bigint AS id, g * 64::bigint AS k, ((g %% 29500) / 100.0)::numeric(10,2) AS amount '
				   'FROM generate_series(1, %s) g', n, n);
	EXECUTE format('CREATE TABLE gs_d%s WITH (autovacuum_enabled = off) AS SELECT g * 64::bigint AS id, g %% 7 AS cls FROM generate_series(1, %s) g', n, n);
	EXECUTE format('CREATE INDEX ON gs_f%s USING sift_col (id, k, amount)', n);
	EXECUTE format('ANALYZE gs_f%s, gs_d%s', n, n);
END $$;
SELECT gs_tables(32768), gs_tables(131072);

-- the bytes the join of gs_f<n> and gs_d<n> spilled
CREATE FUNCTION gs_spilled(n int) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE p json;
BEGIN
	SET LOCAL sift.agg_force = on;
	EXECUTE format('EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) SELECT d.cls, f.amount FROM gs_f%s f JOIN gs_d%s d ON d.id = f.k', n, n) INTO p;
	RETURN (SELECT (m[1])::bigint FROM regexp_matches(p::text, '"Spill Bytes": (\d+)') m);
END $$;

SELECT s1 > 0 AS spilled, s4 <= s1 * 4.5 AS linear FROM (SELECT gs_spilled(32768) s1, gs_spilled(131072) s4) x;

SET sift.agg_force = on;
SELECT d.cls, count(*), sum(f.amount) FROM gs_f131072 f JOIN gs_d131072 d ON d.id = f.k GROUP BY d.cls ORDER BY 1;
SET sift.enable_agg = off;
SELECT d.cls, count(*), sum(f.amount) FROM gs_f131072 f JOIN gs_d131072 d ON d.id = f.k GROUP BY d.cls ORDER BY 1;
RESET sift.enable_agg;
RESET sift.agg_force;

-- Mirror the 2-point 32,768 vs 131,072 single-pass grace-spill linearity check and grouped EXCEPT ALL parity on sift_table (Format 2.0).
BEGIN;
SET LOCAL sift.test_create_format1 = off;
CREATE TABLE gst_f32768 USING sift_table WITH (autovacuum_enabled = off) AS
	SELECT g::bigint AS id, g * 64::bigint AS k, ((g % 29500) / 100.0)::numeric(10,2) AS amount
	FROM generate_series(1, 32768) g;
CREATE TABLE gst_f131072 USING sift_table WITH (autovacuum_enabled = off) AS
	SELECT g::bigint AS id, g * 64::bigint AS k, ((g % 29500) / 100.0)::numeric(10,2) AS amount
	-- 131,072 rows (4x 32,768) required to verify 4x grace-spill linearity on sift_table under 1MB work_mem
	FROM generate_series(1, 131072) g;
COMMIT;
ANALYZE gst_f32768, gst_f131072;

CREATE FUNCTION gst_spilled(n int) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE p json;
BEGIN
	SET LOCAL sift.agg_force = on;
	EXECUTE format('EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) SELECT d.cls, f.amount FROM gst_f%s f JOIN gs_d%s d ON d.id = f.k', n, n) INTO p;
	RETURN (SELECT (m[1])::bigint FROM regexp_matches(p::text, '"Spill Bytes": (\d+)') m);
END $$;

SELECT s1 > 0 AS tbl_spilled, s4 <= s1 * 4.5 AS tbl_linear
FROM (SELECT gst_spilled(32768) s1, gst_spilled(131072) s4) x;

CREATE FUNCTION gst_group_parity() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	a text[];
	b text[];
	diff bigint;
BEGIN
	SET LOCAL sift.agg_force = on;
	SET LOCAL sift.enable_agg = on;
	SELECT array_agg(r::text) INTO a
	FROM (SELECT d.cls, count(*), sum(f.amount) FROM gst_f131072 f JOIN gs_d131072 d ON d.id = f.k GROUP BY d.cls) r;
	SET LOCAL sift.enable_agg = off;
	SELECT array_agg(r::text) INTO b
	FROM (SELECT d.cls, count(*), sum(f.amount) FROM gst_f131072 f JOIN gs_d131072 d ON d.id = f.k GROUP BY d.cls) r;
	SELECT count(*) INTO diff FROM (
		(SELECT unnest(a) EXCEPT ALL SELECT unnest(b))
		UNION ALL
		(SELECT unnest(b) EXCEPT ALL SELECT unnest(a))
	) d;
	RETURN diff;
END $$;

SELECT gst_group_parity() = 0 AS tbl_group_except_all_clean;

DROP TABLE gs_f32768, gs_d32768, gs_f131072, gs_d131072, gst_f32768, gst_f131072;
DROP FUNCTION gs_tables(int), gs_spilled(int), gst_spilled(int), gst_group_parity();
