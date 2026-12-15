# Shared 65,536-row deterministic fixture for qual-first aggregate materialization
# and dict/element-domain nested member CI gates (exec_late_payload.sh, exec_nested_members.sh).

exec_late_setup_fixture() {
	local node=$1
	sql "$node" <<'SQL' >/dev/null || bail "exec_late fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;

CREATE TABLE dim_a (
	tenant_id int4 PRIMARY KEY,
	region int4 NOT NULL
);
INSERT INTO dim_a SELECT i, i % 4 FROM generate_series(0, 63) i;
VACUUM (FREEZE, ANALYZE) dim_a;

-- 65,536 rows = 32 granules of 2048 rows to exercise parallel morsels and multi-granule rejection.
CREATE TABLE facts (
	id int4 NOT NULL,
	category_id int4 NOT NULL,
	tenant_id int4 NOT NULL,
	flag_a int4 NOT NULL,
	amount int4 NOT NULL,
	value_num numeric(12,2) NOT NULL,
	label_a text NOT NULL,
	payload text NOT NULL,
	metrics jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (parallel_workers = 2, autovacuum_enabled = false);

INSERT INTO facts
SELECT
	i,
	i % 16,
	i % 64,
	CASE WHEN i % 16384 = 1 THEN 1 ELSE 0 END,
	(i * 17) % 1000,
	((i % 500) + 0.25)::numeric(12,2),
	'lbl_' || (i % 32),
	repeat(md5(i::text), 8),
	CASE
		WHEN i IN (100, 5000, 12000, 30000) THEN
			jsonb_build_object(
				repeat('z', 5000), 1,
				'k3', (i % 3) + 4
			)
		WHEN i = 200 THEN
			jsonb_build_object('k0', 1, 'k1', 2, 'k2', 3, 'bad', 'not_a_num')
		ELSE
			jsonb_build_object(
				'k0', (i % 10) + 1,
				'k1', (i % 7) + 2,
				'k2', (i % 5) + 3,
				'k3', (i % 3) + 4
			)
	END,
	jsonb_build_array('t' || (i % 8), 't' || ((i + 1) % 8))
FROM generate_series(1, 65536) i;

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_col ON facts
	USING sift_col (id, category_id, tenant_id, flag_a, amount, value_num, label_a, payload, metrics, items)
	WITH (key_order = 'id', paths = 'metrics.* float8, items[] text', preagg = 'off');

CREATE OR REPLACE FUNCTION public.exec_late_check_parity(q text, use_par bool DEFAULT false)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	d int;
BEGIN
	EXECUTE 'DROP TABLE IF EXISTS _sift_res, _pg_res';
	EXECUTE 'SET LOCAL sift.enable_agg = on';
	EXECUTE 'SET LOCAL enable_seqscan = off';
	EXECUTE 'SET LOCAL enable_bitmapscan = off';
	EXECUTE 'SET LOCAL jit = off';
	EXECUTE 'SET LOCAL sift.parallel_scan = ' || CASE WHEN use_par THEN 'on' ELSE 'off' END;
	EXECUTE 'SET LOCAL max_parallel_workers_per_gather = ' || CASE WHEN use_par THEN '2' ELSE '0' END;
	EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;

	EXECUTE 'SET LOCAL sift.enable_agg = off';
	EXECUTE 'SET LOCAL enable_seqscan = on';
	EXECUTE 'SET LOCAL max_parallel_workers_per_gather = 0';
	EXECUTE 'CREATE TEMP TABLE _pg_res ON COMMIT DROP AS ' || q;

	SELECT count(*) INTO d FROM (
		(SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res)
		UNION ALL
		(SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res)
	) x;
	RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;
SQL
}
