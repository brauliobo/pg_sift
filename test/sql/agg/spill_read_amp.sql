-- Bound grouped aggregation spill replay reads against writes across work_mem thresholds
-- (including the 256kB / 512kB region where sub-block chunks in a shared spill file caused 7.7x read amplification).
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET hash_mem_multiplier = 2;

CREATE TEMP TABLE packets (seq int PRIMARY KEY, bank int, pin int, volts int, memo text);
INSERT INTO packets
SELECT i, i % 8, i / 3, CASE WHEN i % 101 <> 0 THEN (i * 137) % 701 END, repeat(md5(i::text), 12)
FROM generate_series(1, 32768) i;
CREATE INDEX packet_col ON packets USING sift_col (seq, bank, pin, volts) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) packets;

BEGIN;
CREATE TEMP TABLE checks (
	label text,
	kib int,
	rows_out int,
	reads int,
	writes int,
	spill_bytes bigint,
	parts int,
	peak_bytes bigint,
	budget_bytes bigint,
	PRIMARY KEY (label, kib)
);

CREATE FUNCTION pg_temp.measure(label text, kib int, q text)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	p jsonb;
	s jsonb;
	io jsonb;
BEGIN
	PERFORM set_config('work_mem', kib || 'kB', true),
			set_config('sift.enable_scan', 'off', true),
			set_config('sift.enable_agg', 'off', true),
			set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) ' || q INTO j;
	p := j #> '{0,Plan}';
	IF jsonb_path_exists(p, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "packet_col")') THEN
		RAISE EXCEPTION 'Reference was accelerated for %/%', label, kib;
	END IF;
	EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

	PERFORM set_config('sift.enable_scan', 'on', true),
			set_config('sift.enable_agg', 'on', true),
			set_config('sift.enable_col_scan', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) ' || q INTO j;
	p := j #> '{0,Plan}';
	EXECUTE 'CREATE TEMP TABLE got AS ' || q;
	IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted))
		OR (SELECT count(*) FROM got) <> (p ->> 'Actual Rows')::numeric THEN
		RAISE EXCEPTION 'Parity mismatch for %/%', label, kib;
	END IF;
	s := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
	IF s IS NULL OR jsonb_path_exists(p, 'strict $.** ? (@."Relation Name" == "packets" && @."Actual Loops" > 0)') THEN
		RAISE EXCEPTION 'Missing active Sift Aggregate for %/%', label, kib;
	END IF;
	io := s #> '{Sift,I/O and Memory}';
	INSERT INTO checks
	SELECT label, kib,
		   (p ->> 'Actual Rows')::numeric::int,
		   (p ->> 'Temp Read Blocks')::int,
		   (p ->> 'Temp Written Blocks')::int,
		   coalesce((io ->> 'Spill Bytes')::bigint, 0),
		   coalesce((io ->> 'Spill Partitions')::int, 0),
		   (io ->> 'Peak Memory')::bigint,
		   (io ->> 'Memory Budget')::bigint;
	DROP TABLE got;
	DROP TABLE wanted;
END $$;

DO $$
DECLARE
	kb int;
BEGIN
	FOREACH kb IN ARRAY ARRAY[224, 256, 512, 2048] LOOP
		PERFORM pg_temp.measure('cluster', kb, 'SELECT pin, sum(volts) FROM packets GROUP BY pin');
	END LOOP;
	PERFORM pg_temp.measure('unique', 256, 'SELECT seq, sum(volts) FROM packets GROUP BY seq');
	PERFORM pg_temp.measure('unique', 4096, 'SELECT seq, sum(volts) FROM packets GROUP BY seq');
	PERFORM pg_temp.measure('small', 256, 'SELECT bank, sum(volts) FROM packets GROUP BY bank');
END $$;

SELECT label,
	   kib,
	   rows_out = CASE label WHEN 'cluster' THEN 10923 WHEN 'unique' THEN 32768 ELSE 8 END AS rows_ok,
	   CASE WHEN kib >= 2048 OR label = 'small'
			THEN reads = 0 AND writes = 0 AND spill_bytes = 0
			ELSE writes > 0 AND reads <= 2 * writes + 8 AND spill_bytes > 0
	   END AS io_bounded,
	   peak_bytes <= budget_bytes AS mem_bounded
FROM checks
ORDER BY label, kib;

ROLLBACK;

SELECT count(*) = 0 AS no_temp_files FROM pg_ls_tmpdir();

DROP TABLE packets;
RESET hash_mem_multiplier;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET sift.async_maintenance;
RESET client_min_messages;
