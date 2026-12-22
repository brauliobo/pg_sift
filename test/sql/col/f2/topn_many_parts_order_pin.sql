-- Many-part F2 Sift Top-N:
-- 1. expand_partition() orders candidate parts by in-memory lead/time bounds
--    before paging into the tournament, so ORDER BY d DESC LIMIT 10 on a
--    time_slice index scans <= 2 granules instead of one per 16-part page.
-- 2. f2agg_part_open() / f2agg_zones() reuse the backend part pin/zone cache
--    (sift_f2_pin_open / sift_f2_pin_zones), so warm repeated ORDER BY id DESC
--    LIMIT 10 reuses cached headers and zones instead of hitting 1+ shared
--    buffer per part.
\set ON_ERROR_STOP on
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE topn_many_parts (
	id int NOT NULL,
	d date NOT NULL,
	ent_id int NOT NULL,
	kind smallint NOT NULL,
	val int NOT NULL,
	t1 text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO topn_many_parts
SELECT g,
	   date '2023-01-01' + ((g - 1) / 300),
	   (g % 50) + 1,
	   (g % 5)::smallint,
	   g % 1000,
	   'v_' || g || '_' || md5(g::text)
FROM generate_series(1, 36000) g;

CREATE INDEX topn_many_parts_idx
ON topn_many_parts USING sift_col (d, id, ent_id, kind, val, t1)
WITH (time_slice = '1 day');
VACUUM (FREEZE, ANALYZE) topn_many_parts;

SELECT count(*) = 0 AS index_clean
FROM sift.check('topn_many_parts_idx', true);

-- Parity check for DESC and ASC time_slice Top-N plus secondary-key Top-N.
CREATE FUNCTION pg_temp.topn_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt int;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _ref_res ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);

	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _ref_res)
		UNION ALL
		(SELECT * FROM _ref_res EXCEPT ALL SELECT * FROM _sift_res)
	) d;
	DROP TABLE _sift_res, _ref_res;
	RETURN diff_cnt = 0;
END $$;

SELECT pg_temp.topn_parity('SELECT id, d, val FROM topn_many_parts ORDER BY d DESC, id DESC LIMIT 10') AS parity_d_desc,
	   pg_temp.topn_parity('SELECT id, d, val FROM topn_many_parts ORDER BY d ASC, id ASC LIMIT 10') AS parity_d_asc,
	   pg_temp.topn_parity('SELECT id, d, val FROM topn_many_parts ORDER BY id DESC LIMIT 10') AS parity_id_desc;

-- Deterministic work-counter checks on warm executions.
DO $$
DECLARE
	plan_d  text := '';
	plan_id text := '';
	rec record;
	d_scanned int;
	id_hits int;
	nparts int;
BEGIN
	SELECT count(*) INTO nparts FROM sift.parts('topn_many_parts_idx');
	IF nparts < 80 THEN
		RAISE EXCEPTION 'expected >= 80 parts, got %', nparts;
	END IF;

	-- Warm up caches with one run of each query.
	PERFORM count(*) FROM (SELECT id, d, val FROM topn_many_parts ORDER BY d DESC LIMIT 10) t;
	PERFORM count(*) FROM (SELECT id, d, val FROM topn_many_parts ORDER BY id DESC LIMIT 10) t;

	FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT id, d, val FROM topn_many_parts ORDER BY d DESC LIMIT 10' LOOP
		plan_d := plan_d || rec."QUERY PLAN" || E'\n';
	END LOOP;

	FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT id, d, val FROM topn_many_parts ORDER BY id DESC LIMIT 10' LOOP
		plan_id := plan_id || rec."QUERY PLAN" || E'\n';
	END LOOP;

	IF plan_d !~ 'Custom Scan \(Sift Top-N\)' OR plan_id !~ 'Custom Scan \(Sift Top-N\)' THEN
		RAISE EXCEPTION 'expected Sift Top-N for both queries';
	END IF;

	d_scanned := COALESCE((regexp_match(plan_d, 'Granules Scanned: ([0-9]+)'))[1]::int, -1);
	id_hits   := COALESCE((regexp_match(plan_id, 'Buffers: shared hit=([0-9]+)'))[1]::int, -1);

	IF d_scanned <= 0 OR d_scanned > 2 THEN
		RAISE EXCEPTION 'ORDER BY d DESC over-scanned: scanned=% granules (nparts=%, target <= 2)', d_scanned, nparts;
	END IF;

	IF id_hits <= 0 OR id_hits > 40 THEN
		RAISE EXCEPTION 'warm ORDER BY id DESC bypassed pin/zone cache: shared_hit=% (nparts=%, target <= 40)', id_hits, nparts;
	END IF;
END $$;

DROP TABLE topn_many_parts;
