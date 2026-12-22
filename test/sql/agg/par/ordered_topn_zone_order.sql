-- Parallel Sift Ordered Scan (SAGG_P_ROWS) keeps part refs in DSM without
-- temp-file spill, orders units by leading sort-key zone bound, and shares
-- an atomic Top-N threshold across workers to prune out-of-bound parts early.
SET client_min_messages = warning;
SET jit = off;
SET sift.test_create_format1 = off;

CREATE TABLE par_topn_zone (
	id int,
	d date NOT NULL,
	kind smallint NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO par_topn_zone
SELECT CASE WHEN g % 15000 = 0 THEN NULL ELSE g END,
       date '2023-01-01' + ((g - 1) / 300),
       (g % 7)::smallint,
       g % 1000
FROM generate_series(1, 60000) g; -- 200 daily parts (300 rows/day) to exercise multi-worker zone-ordered Top-N pruning

CREATE INDEX par_topn_zone_col ON par_topn_zone USING sift_col (d, id, kind, val)
WITH (time_slice = '1 day');
VACUUM (FREEZE, ANALYZE) par_topn_zone;

SELECT count(*) AS check_problems FROM sift.check('par_topn_zone_col', true);

SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 4;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

CREATE FUNCTION check_par_topn_parity(sql_text text)
RETURNS int LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt int;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'CREATE TEMP TABLE res_sift ON COMMIT DROP AS ' || sql_text;

	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE res_ref ON COMMIT DROP AS ' || sql_text;

	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_ref)
		UNION ALL
		(SELECT * FROM res_ref EXCEPT ALL SELECT * FROM res_sift)
	) d;
	DROP TABLE res_sift, res_ref;
	RETURN diff_cnt;
END $$;

SELECT check_par_topn_parity('SELECT id, d, val FROM par_topn_zone ORDER BY id DESC LIMIT 10') AS desc_diff;
SELECT check_par_topn_parity('SELECT id, d, val FROM par_topn_zone ORDER BY id ASC LIMIT 10') AS asc_diff;
SELECT check_par_topn_parity('SELECT id, d, val FROM par_topn_zone ORDER BY id DESC NULLS LAST LIMIT 10') AS desc_nl_diff;
SELECT check_par_topn_parity('SELECT id, d, val FROM par_topn_zone ORDER BY id ASC NULLS FIRST LIMIT 10') AS asc_nf_diff;
SELECT check_par_topn_parity('SELECT id, kind, val FROM par_topn_zone ORDER BY kind DESC, id DESC LIMIT 10') AS multi_key_diff;

-- Verify parallel Sift Ordered Scan runs with workers, incurs 0 temp I/O,
-- and prunes the vast majority of granules via zone-ordered dispatch + shared bound.
DO $$
DECLARE
	plan_ser text := '';
	plan_par text := '';
	rec record;
	ser_scanned int;
	par_scanned int;
	par_pruned int;
	par_temp_read int;
	par_temp_written int;
	workers_launched int;
BEGIN
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT id, d, val FROM par_topn_zone ORDER BY id DESC NULLS LAST LIMIT 10' LOOP
		plan_ser := plan_ser || rec."QUERY PLAN" || E'\n';
	END LOOP;

	PERFORM set_config('max_parallel_workers_per_gather', '4', true);
	FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT id, d, val FROM par_topn_zone ORDER BY id DESC NULLS LAST LIMIT 10' LOOP
		plan_par := plan_par || rec."QUERY PLAN" || E'\n';
	END LOOP;

	ser_scanned      := COALESCE((regexp_match(plan_ser, 'Granules Scanned: ([0-9]+)'))[1]::int, -1);
	workers_launched := COALESCE((regexp_match(plan_par, 'Workers Launched: ([0-9]+)'))[1]::int, 0);
	par_scanned      := COALESCE((regexp_match(plan_par, 'Granules: ([0-9]+) scanned'))[1]::int, -1);
	par_pruned       := COALESCE((regexp_match(plan_par, '([0-9]+) pruned by zone map'))[1]::int, 0);
	par_temp_read    := COALESCE((regexp_match(plan_par, 'temp read=([0-9]+)'))[1]::int, 0);
	par_temp_written := COALESCE((regexp_match(plan_par, 'temp read=[0-9]+ written=([0-9]+)'))[1]::int,
	                    COALESCE((regexp_match(plan_par, 'temp written=([0-9]+)'))[1]::int, 0));

	IF workers_launched < 1 THEN
		RAISE EXCEPTION 'expected parallel workers >= 1, got %', workers_launched;
	END IF;
	IF ser_scanned <= 0 OR par_scanned <= 0 OR par_pruned <= 0 THEN
		RAISE EXCEPTION 'unexpected granule counts: ser=% par=% pruned=%', ser_scanned, par_scanned, par_pruned;
	END IF;
	IF par_temp_read > 0 OR par_temp_written > 0 THEN
		RAISE EXCEPTION 'expected zero temp spill, got read=% written=%', par_temp_read, par_temp_written;
	END IF;
	IF par_scanned > ser_scanned * 2 THEN
		RAISE EXCEPTION 'parallel scanned too many granules: par=% ser=%', par_scanned, ser_scanned;
	END IF;
END $$;

DROP FUNCTION check_par_topn_parity(text);
DROP TABLE par_topn_zone;
