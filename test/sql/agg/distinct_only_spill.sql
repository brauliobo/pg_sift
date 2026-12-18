-- Bound temporary spill volume for grouped COUNT(DISTINCT)-only queries at low work_mem
-- and verify zero-count group preservation (all-NULL and FILTER-excluded groups) across spills.
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET hash_mem_multiplier = 2;

CREATE TEMP TABLE facts (
	id int PRIMARY KEY,
	category_id int NOT NULL,
	dim_a_id int
);
INSERT INTO facts
SELECT i,
	   i % 5000,
	   CASE WHEN i % 5000 < 50 THEN NULL ELSE i END
FROM generate_series(1, 40000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, category_id, dim_a_id) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) facts;

BEGIN;
CREATE TEMP TABLE checks (
	label text PRIMARY KEY,
	parity_ok boolean,
	used_sift boolean,
	spilled boolean,
	temp_written_ok boolean,
	spill_bytes_ok boolean
);

CREATE FUNCTION pg_temp.check_query(label text, q text, max_temp_blocks int, max_spill_bytes bigint)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	p jsonb;
	s jsonb;
	io jsonb;
	tw int;
	sb bigint;
	parity boolean;
BEGIN
	PERFORM set_config('work_mem', '64kB', true),
			set_config('sift.enable_scan', 'off', true),
			set_config('sift.enable_agg', 'off', true),
			set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

	PERFORM set_config('sift.enable_scan', 'on', true),
			set_config('sift.enable_agg', 'on', true),
			set_config('sift.enable_col_scan', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) ' || q INTO j;
	p := j #> '{0,Plan}';
	EXECUTE 'CREATE TEMP TABLE got AS ' || q;
	parity := NOT EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted));

	s := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate" || @."Custom Plan Provider" == "Sift Aggregate")');
	io := s #> '{Sift,I/O and Memory}';
	tw := coalesce((p ->> 'Temp Written Blocks')::int, 0);
	sb := coalesce((io ->> 'Spill Bytes')::bigint, 0);

	INSERT INTO checks
	VALUES (
		label,
		parity,
		s IS NOT NULL,
		tw > 0 AND sb > 0,
		tw <= max_temp_blocks,
		sb <= max_spill_bytes
	);

	DROP TABLE got;
	DROP TABLE wanted;
END $$;

SELECT pg_temp.check_query(
	'two_level_distinct_only',
	'SELECT sum(c) FROM (SELECT category_id, count(DISTINCT dim_a_id) c FROM facts GROUP BY 1) s',
	450,
	40000 * 64
);
SELECT pg_temp.check_query(
	'grouped_null_zero_groups',
	'SELECT category_id, count(DISTINCT dim_a_id) c FROM facts GROUP BY 1',
	450,
	40000 * 64
);
SELECT pg_temp.check_query(
	'grouped_filter_zero_groups',
	'SELECT category_id, count(DISTINCT dim_a_id) FILTER (WHERE category_id >= 100 AND dim_a_id % 3 = 0) c FROM facts GROUP BY 1',
	450,
	40000 * 64
);

SELECT label, parity_ok, used_sift, spilled, temp_written_ok, spill_bytes_ok
FROM checks
ORDER BY label;

ROLLBACK;

SELECT count(*) = 0 AS no_temp_files FROM pg_ls_tmpdir();

DROP TABLE facts;
RESET hash_mem_multiplier;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET sift.async_maintenance;
RESET client_min_messages;
