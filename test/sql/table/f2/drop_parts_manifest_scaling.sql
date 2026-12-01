-- sift.drop_parts_before scales O(P) in manifest buffer hits and keeps TopTransactionContext memory bounded.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE PROCEDURE pg_temp.setup_dp(tbl text, nparts int) LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE format('CREATE TABLE %I (k bigint PRIMARY KEY, ts timestamptz NOT NULL, v int) USING sift_table WITH (autovacuum_enabled = false)', tbl);
	PERFORM sift._test_f2_split_many(tbl, 1, NULL, nparts - 1, 1000);
	FOR i IN 0..(nparts - 1) LOOP
		EXECUTE format('INSERT INTO %I VALUES (%s, timestamptz ''2030-01-01'', %s)', tbl, i * 1000 + 1, i);
	END LOOP;
	COMMIT;
END $$;

CREATE FUNCTION pg_temp.tx_mem() RETURNS bigint LANGUAGE sql AS $$
	SELECT coalesce(sum(total_bytes), 0)::bigint
	FROM pg_backend_memory_contexts
	WHERE name NOT LIKE 'sift cache%'
$$;

CALL pg_temp.setup_dp('dp32', 32);
VACUUM (FREEZE) dp32;
SELECT pg_stat_force_next_flush();
SELECT coalesce(heap_blks_hit + heap_blks_read, 0) AS b32_0
FROM pg_statio_user_tables WHERE relname = 'dp32' \gset
SELECT parts_dropped = 32 AS dropped_32
FROM sift.drop_parts_before('dp32', timestamptz '2030-01-02');
SELECT pg_stat_force_next_flush();
SELECT (heap_blks_hit + heap_blks_read) - :b32_0 AS blocks_32
FROM pg_statio_user_tables WHERE relname = 'dp32' \gset

CALL pg_temp.setup_dp('dp128', 128);
VACUUM (FREEZE) dp128;
SELECT pg_stat_force_next_flush();
SELECT coalesce(heap_blks_hit + heap_blks_read, 0) AS b128_0
FROM pg_statio_user_tables WHERE relname = 'dp128' \gset
SELECT d.parts_dropped = 128 AS dropped_128,
	a.bytes - b.bytes < 256 * 1024 AS mem_bounded
FROM (SELECT pg_temp.tx_mem() AS bytes) b,
	LATERAL sift.drop_parts_before('dp128', timestamptz '2030-01-02') d,
	LATERAL (SELECT pg_temp.tx_mem() AS bytes) a;
SELECT pg_stat_force_next_flush();
SELECT (heap_blks_hit + heap_blks_read) - :b128_0 AS blocks_128
FROM pg_statio_user_tables WHERE relname = 'dp128' \gset

SELECT :blocks_128 < 6 * :blocks_32 AS manifest_scaling_linear;

DROP TABLE dp32, dp128;
DROP EXTENSION pg_sift_test, pg_sift;
