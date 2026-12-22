-- Ordered sift_proj scan with OFFSET and no LIMIT chooses Sift Projection Scan and matches sequential scan results for OFFSET 0, OFFSET 10, OFFSET > nrows, and parameterized OFFSET $1.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE po (
	id int NOT NULL,
	k int NOT NULL,
	v int NOT NULL
);

INSERT INTO po (id, k, v)
SELECT g, (g * 7919) % 1000, g % 50
FROM generate_series(1, 3000) g;

CREATE INDEX po_col ON po USING sift_col (id, k, v) WITH (key_order = 'id');
CREATE INDEX po_proj ON po USING sift_proj (k DESC, id DESC) INCLUDE (v) WITH (base = 'po_col', refresh = 'manual');
ANALYZE po;

CREATE FUNCTION po_check(label text, q text) RETURNS TABLE(name text, uses_proj bool, nrows int, parity bool) LANGUAGE plpgsql AS $$
DECLARE
	l text;
	seen bool := false;
	cnt int;
	diff_cnt int;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		seen := seen OR l ~ 'Sift Projection Scan';
	END LOOP;

	EXECUTE 'CREATE TEMP TABLE po_a ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_scan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE po_b ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_scan', 'on', true);

	SELECT count(*) INTO cnt FROM po_a;
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM po_a EXCEPT ALL SELECT * FROM po_b)
		UNION ALL
		(SELECT * FROM po_b EXCEPT ALL SELECT * FROM po_a)
	) d;
	DROP TABLE po_a, po_b;
	RETURN QUERY SELECT label, seen, cnt, diff_cnt = 0;
END $$;

-- unvacuumed heap (allvisfrac = 0): heap fetch cost must stay page-bounded so projection still beats Seq Scan + Sort
SELECT relallvisible = 0 AS heap_not_all_visible FROM pg_class WHERE oid = 'po'::regclass;
SELECT * FROM po_check('unvacuumed_offset_10', 'SELECT id, k, v FROM po ORDER BY k DESC, id DESC OFFSET 10');

VACUUM (ANALYZE) po;

SELECT * FROM po_check('offset_0', 'SELECT id, k, v FROM po ORDER BY k DESC, id DESC OFFSET 0');
SELECT * FROM po_check('offset_10', 'SELECT id, k, v FROM po ORDER BY k DESC, id DESC OFFSET 10');
SELECT * FROM po_check('offset_gt_nrows', 'SELECT id, k, v FROM po ORDER BY k DESC, id DESC OFFSET 5000');

-- parameterized OFFSET $1 without LIMIT (generic plan)
PREPARE po_off(int) AS SELECT id, k, v FROM po ORDER BY k DESC, id DESC OFFSET $1;
SET plan_cache_mode = force_generic_plan;
EXPLAIN (COSTS OFF, GENERIC_PLAN) SELECT id, k, v FROM po ORDER BY k DESC, id DESC OFFSET $1;

CREATE FUNCTION po_check_param(label text, off int) RETURNS TABLE(name text, nrows int, parity bool) LANGUAGE plpgsql AS $$
DECLARE
	cnt int;
	diff_cnt int;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	EXECUTE format('CREATE TEMP TABLE po_pa ON COMMIT DROP AS EXECUTE po_off(%s)', coalesce(off::text, 'NULL'));
	PERFORM set_config('sift.enable_scan', 'off', true);
	CREATE TEMP TABLE po_pb ON COMMIT DROP AS SELECT id, k, v FROM po ORDER BY k DESC, id DESC OFFSET off;
	PERFORM set_config('sift.enable_scan', 'on', true);

	SELECT count(*) INTO cnt FROM po_pa;
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM po_pa EXCEPT ALL SELECT * FROM po_pb)
		UNION ALL
		(SELECT * FROM po_pb EXCEPT ALL SELECT * FROM po_pa)
	) d;
	DROP TABLE po_pa, po_pb;
	RETURN QUERY SELECT label, cnt, diff_cnt = 0;
END $$;

SELECT * FROM po_check_param('param_0', 0);
SELECT * FROM po_check_param('param_10', 10);
SELECT * FROM po_check_param('param_5000', 5000);
SELECT * FROM po_check_param('param_null', NULL);
RESET plan_cache_mode;

DEALLOCATE po_off;
DROP FUNCTION po_check_param(text, int);
DROP FUNCTION po_check(text, text);
DROP TABLE po;
