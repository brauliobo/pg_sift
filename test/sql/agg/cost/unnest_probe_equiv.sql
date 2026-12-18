-- Probe-equivalent cost of lateral jsonb unnest over indexed probes:
--   1. selective_flat_unnest: selective account subset + lateral jsonb_each where
--      clustered btree probes read far fewer rows than a columnar scan. Pricing each
--      lateral call and emitted pair at its measured cost, not PostgreSQL's 100-row
--      FunctionScan estimate per outer row, keeps native probes chosen.
--   2. selective_two_unnest: same over lateral jsonb_to_recordset, where Sift
--      Two-Level Aggregate wraps the unnest arm and supplies the real fanout.
--   3. broad_flat_control: wide group over a broad date range that stays on
--      Sift Aggregate with fewer buffer touches than native PG.
--   4. parallel_two_control: parallel two-level unnest that stays on Sift.
-- Every case verifies exact EXCEPT ALL parity both ways against native PG.
SET client_min_messages = warning;
SET jit = off;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE TABLE upc_accounts (
	id int PRIMARY KEY,
	zone text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO upc_accounts
SELECT i, 'z' || (i % 4)
FROM generate_series(1, 48) i;

CREATE TABLE upc_groups (
	group_id int NOT NULL,
	account_id int NOT NULL,
	PRIMARY KEY (group_id, account_id)
) WITH (autovacuum_enabled = false);
INSERT INTO upc_groups
SELECT 1, i FROM generate_series(1, 36) i
UNION ALL
SELECT 2, i FROM generate_series(1, 48) i WHERE i % 4 = 0;

CREATE TABLE upc_tags (
	origin int NOT NULL,
	code text NOT NULL,
	bucket text NOT NULL,
	PRIMARY KEY (origin, code)
) WITH (autovacuum_enabled = false);
INSERT INTO upc_tags
SELECT o, k, 'b_' || k
FROM generate_series(0, 5) o
CROSS JOIN unnest(ARRAY['m1', 'm2', 'm3']) k;

CREATE TABLE upc_records (
	id int PRIMARY KEY,
	account_id int NOT NULL,
	recorded_on date NOT NULL,
	origin int NOT NULL,
	scores jsonb NOT NULL,
	entries jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO upc_records
SELECT i,
	   1 + ((i - 1) % 48),
	   date '2024-01-01' + ((i * 37) % 730),
	   i % 6,
	   jsonb_build_object('m1', (i % 9) + 1, 'm2', (i % 7) + 1),
	   jsonb_build_array(
		 jsonb_build_object('code', 'm1', 'val', ((i % 9) + 1)::float8),
		 jsonb_build_object('code', 'm2', 'val', ((i % 7) + 1)::float8)
	   )
FROM generate_series(1, 48000) i;

CREATE INDEX upc_records_acct_date_idx ON upc_records (account_id, recorded_on);
CLUSTER upc_records USING upc_records_acct_date_idx;
ALTER TABLE upc_records ALTER COLUMN recorded_on SET STATISTICS 500;
VACUUM (FREEZE, ANALYZE) upc_accounts, upc_groups, upc_tags, upc_records;

CREATE INDEX upc_records_col ON upc_records
	USING sift_col (id, account_id, recorded_on, origin, scores, entries)
	WITH (key_order = 'id',
		  paths = 'scores.* float8, entries[]{code text, val float8}',
		  preagg = 'off');

CREATE FUNCTION upc_check(p_tag text, p_sql text, p_expect_native boolean, p_parallel int DEFAULT 0)
RETURNS TABLE (
	tag text,
	route text,
	parity_ok boolean,
	probes_ok boolean,
	work_ok boolean
) LANGUAGE plpgsql AS $$
DECLARE
	pg18 boolean := current_setting('server_version_num')::int >= 180000;
	j_on jsonb;
	j_off jsonb;
	p_on jsonb;
	p_off jsonb;
	g jsonb;
	v_native boolean;
	v_probes int;
	v_grans int;
	v_sift_touches int;
	v_pg_touches int;
	v_ab int;
	v_ba int;
	v_n int;
BEGIN
	PERFORM set_config('max_parallel_workers_per_gather', p_parallel::text, true);

	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE upc_pg_res AS ' || p_sql;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || p_sql INTO j_off;
	p_off := j_off->0->'Plan';
	SELECT coalesce(sum((x->>'Actual Loops')::int), 0) INTO v_probes
	FROM jsonb_path_query(p_off, 'strict $.** ? (@."Index Name"=="upc_records_acct_date_idx")') x;

	PERFORM set_config('sift.enable_col_scan', 'on', true);
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'CREATE TEMP TABLE upc_sift_res AS ' || p_sql;
	IF pg18 THEN
		EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON, SIFT) ' || p_sql INTO j_on;
	ELSE
		EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || p_sql INTO j_on;
	END IF;
	p_on := j_on->0->'Plan';

	SELECT count(*) INTO v_ab FROM (TABLE upc_sift_res EXCEPT ALL TABLE upc_pg_res) d;
	SELECT count(*) INTO v_ba FROM (TABLE upc_pg_res EXCEPT ALL TABLE upc_sift_res) d;
	SELECT count(*) INTO v_n FROM upc_sift_res;
	DROP TABLE upc_sift_res, upc_pg_res;

	v_native := NOT jsonb_path_exists(
		p_on,
		'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="upc_records_col")'
	);
	SELECT elem#>'{Sift,Granules}' INTO g
	FROM jsonb_path_query(p_on, 'strict $.** ? (exists(@."Custom Plan Provider"))') elem
	LIMIT 1;
	v_grans := coalesce((g->>'Scanned')::int, 0);
	v_sift_touches := coalesce((p_on->>'Shared Hit Blocks')::int, 0) +
					  coalesce((p_on->>'Shared Read Blocks')::int, 0);
	v_pg_touches := coalesce((p_off->>'Shared Hit Blocks')::int, 0) +
					coalesce((p_off->>'Shared Read Blocks')::int, 0);

	tag := p_tag;
	route := CASE WHEN v_native THEN 'native' ELSE 'sift' END;
	parity_ok := (v_n > 0 AND v_ab = 0 AND v_ba = 0);
	probes_ok := CASE WHEN p_expect_native THEN (v_probes >= 24) ELSE true END;
	work_ok := CASE
		WHEN p_expect_native THEN (v_native AND (NOT pg18 OR v_grans = 0))
		ELSE (NOT v_native AND v_sift_touches < v_pg_touches)
	END;
	RETURN NEXT;
END$$;

-- 1. Selective flat unnest (12 accounts, 2 x 61-day windows) -> native probes
SELECT * FROM upc_check('selective_flat_unnest', $q$
WITH chosen AS MATERIALIZED (
	SELECT a.id AS account_id
	FROM upc_accounts a
	JOIN upc_groups g ON g.account_id = a.id
	WHERE g.group_id = 2 AND a.zone = 'z0'
),
active AS (
	SELECT r.id, r.account_id, r.scores, 'p1'::text AS slot
	FROM upc_records r JOIN chosen c ON c.account_id = r.account_id
	WHERE r.recorded_on BETWEEN date '2025-06-01' AND date '2025-07-31'
	UNION ALL
	SELECT r.id, r.account_id, r.scores, 'p2'::text AS slot
	FROM upc_records r JOIN chosen c ON c.account_id = r.account_id
	WHERE r.recorded_on BETWEEN date '2024-06-01' AND date '2024-07-31'
)
SELECT a.slot,
	   s.key AS code,
	   round(avg((s.value)::float8)::numeric, 6) AS avg_val,
	   count(*) AS n_entries
FROM active a
CROSS JOIN LATERAL jsonb_each(a.scores) s(key, value)
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true);

-- 2. Selective two-level unnest (12 accounts, 2 x 30-day windows) -> native probes
SELECT * FROM upc_check('selective_two_unnest', $q$
WITH chosen AS MATERIALIZED (
	SELECT a.id AS account_id
	FROM upc_accounts a
	JOIN upc_groups g ON g.account_id = a.id
	WHERE g.group_id = 2 AND a.zone = 'z0'
),
active AS (
	SELECT r.id, r.account_id, r.entries, 'p1'::text AS slot
	FROM upc_records r JOIN chosen c ON c.account_id = r.account_id
	WHERE r.recorded_on BETWEEN date '2025-06-01' AND date '2025-06-30'
	UNION ALL
	SELECT r.id, r.account_id, r.entries, 'p2'::text AS slot
	FROM upc_records r JOIN chosen c ON c.account_id = r.account_id
	WHERE r.recorded_on BETWEEN date '2024-06-01' AND date '2024-06-30'
),
per_rec AS (
	SELECT a.id, a.account_id, a.slot, avg(e.val) AS v, count(*) AS cnt
	FROM active a
	CROSS JOIN LATERAL jsonb_to_recordset(a.entries) AS e(code text, val float8)
	WHERE e.val IS NOT NULL
	GROUP BY 1, 2, 3
)
SELECT slot,
	   round(avg(v)::numeric, 6) AS avg_v,
	   sum(cnt) AS total_entries,
	   count(DISTINCT id) AS n_recs
FROM per_rec
GROUP BY 1
ORDER BY 1
$q$, true);

-- 3. Broad flat control (36 accounts, 2 x 240-day windows) -> stays on Sift
SELECT * FROM upc_check('broad_flat_control', $q$
WITH chosen AS MATERIALIZED (
	SELECT g.account_id FROM upc_groups g WHERE g.group_id = 1
),
active AS (
	SELECT r.id, r.account_id, r.origin, r.scores, 'p1'::text AS slot
	FROM upc_records r JOIN chosen c ON c.account_id = r.account_id
	WHERE r.recorded_on BETWEEN date '2025-01-01' AND date '2025-08-31'
	UNION ALL
	SELECT r.id, r.account_id, r.origin, r.scores, 'p2'::text AS slot
	FROM upc_records r JOIN chosen c ON c.account_id = r.account_id
	WHERE r.recorded_on BETWEEN date '2024-01-01' AND date '2024-08-31'
)
SELECT a.slot,
	   coalesce(t.bucket, s.key) AS bucket,
	   round(avg((s.value)::float8)::numeric, 6) AS avg_val,
	   count(DISTINCT a.id) AS n_recs
FROM active a
CROSS JOIN LATERAL jsonb_each(a.scores) s(key, value)
LEFT JOIN upc_tags t ON t.origin = a.origin AND t.code = s.key
GROUP BY 1, 2
ORDER BY 1, 2
$q$, false);

-- 4. Parallel two-level control (36 accounts, 2 x 120-day windows) -> stays on Sift
SELECT * FROM upc_check('parallel_two_control', $q$
WITH chosen AS MATERIALIZED (
	SELECT g.account_id FROM upc_groups g WHERE g.group_id = 1
),
active AS (
	SELECT r.id, r.account_id, r.entries, 'p1'::text AS slot
	FROM upc_records r JOIN chosen c ON c.account_id = r.account_id
	WHERE r.recorded_on BETWEEN date '2025-01-01' AND date '2025-04-30'
	UNION ALL
	SELECT r.id, r.account_id, r.entries, 'p2'::text AS slot
	FROM upc_records r JOIN chosen c ON c.account_id = r.account_id
	WHERE r.recorded_on BETWEEN date '2024-01-01' AND date '2024-04-30'
),
per_rec AS (
	SELECT a.id, a.account_id, a.slot, avg(e.val) AS v, count(*) AS cnt
	FROM active a
	CROSS JOIN LATERAL jsonb_to_recordset(a.entries) AS e(code text, val float8)
	WHERE e.val IS NOT NULL
	GROUP BY 1, 2, 3
)
SELECT slot,
	   round(avg(v)::numeric, 6) AS avg_v,
	   sum(cnt) AS total_entries,
	   count(DISTINCT id) AS n_recs
FROM per_rec
GROUP BY 1
ORDER BY 1
$q$, false, 2);

DROP FUNCTION upc_check(text, text, boolean, int);
DROP TABLE upc_records, upc_tags, upc_groups, upc_accounts;
