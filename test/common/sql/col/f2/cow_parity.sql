CREATE FUNCTION pg_temp.cow_scan_check(OUT sift_scan bool, OUT row_diff bigint) LANGUAGE plpgsql AS $$
DECLARE
	line text;
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_indexonlyscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	sift_scan := false;
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) SELECT * FROM cow_rows WHERE v >= 0' LOOP
		sift_scan := sift_scan OR line LIKE '%Bitmap Index Scan on cow_idx%';
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE cow_sift ON COMMIT DROP AS SELECT * FROM cow_rows WHERE v >= 0';

	PERFORM set_config('enable_seqscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE cow_heap ON COMMIT DROP AS SELECT * FROM cow_rows WHERE v >= 0';

	SELECT count(*) INTO row_diff
	FROM ((TABLE cow_sift EXCEPT ALL TABLE cow_heap)
	      UNION ALL
	      (TABLE cow_heap EXCEPT ALL TABLE cow_sift)) d;
END $$;
