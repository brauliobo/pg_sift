-- Batch 17A streaming build & tranche regressions (C1, H5, H6a, T3-6, T3-18b).
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

-- C1: Multi-granule string-key streaming build must preserve SEC_KEY_MARKS (no dangling prev_km UAF).
-- Use few grp values with many ascending text keys per grp so granules share grp and compare label text.
CREATE TABLE c1_strkey (id int, grp int, label text COLLATE "C", pad text) WITH (autovacuum_enabled = false);
INSERT INTO c1_strkey
SELECT i,
       (i * 773) % 4 + 1,
       'k_' || lpad(((i * 997) % 100000)::text, 6, '0') || '_' || lpad(i::text, 5, '0'),
       repeat(md5(i::text), 8)
FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) c1_strkey;

SET sift.test_limits = 'f2_granule_rows=32';
SET maintenance_work_mem = '512kB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX c1_strkey_idx ON c1_strkey USING sift_col (grp, label, id, pad)
	WITH (key_order = 'grp, label');

SELECT partitions >= 2 AS c1_partitioned,
       stage_chunks_encoded > 0 AS c1_staged
FROM sift._test_build_stats();
SELECT count(*) = 0 AS c1_check_clean FROM sift.check('c1_strkey_idx', true);

-- Verify SEC_KEY_MARKS survived multi-granule string-key streaming: a point lookup on (grp, label)
-- must prune almost all granules via key marks instead of scanning all ~45 granules of grp = 1.
DO $$
DECLARE
	target_label text;
	counters bigint[];
BEGIN
	SELECT label INTO target_label FROM c1_strkey WHERE grp = 1 ORDER BY label OFFSET 750 LIMIT 1;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = on;
	PERFORM sift._test_f2_scan_counters(true);
	IF sift_helpers.f2_same(format('SELECT id FROM c1_strkey WHERE grp = 1 AND label = %L', target_label), false, false) <> 'same' THEN
		RAISE EXCEPTION 'C1: point lookup on (grp, label) differs from heap';
	END IF;
	counters := sift._test_f2_scan_counters(true);
	-- counters[4] = granules read; with ~45 granules in grp=1, intact SEC_KEY_MARKS reads <= 2 granules.
	IF counters[4] > 2 THEN
		RAISE EXCEPTION 'C1: key marks lost on string-key streaming build (granules_read=% > 2)', counters[4];
	END IF;
END $$;
SELECT 'ok' AS c1_key_marks_pruned;

-- Also verify range parity on the string key column.
SELECT sift_helpers.f2_same('SELECT grp, count(*), min(label), max(label) FROM c1_strkey WHERE grp = 2 AND label BETWEEN ''k_020000'' AND ''k_040000'' GROUP BY 1') AS c1_range_parity;
DROP TABLE c1_strkey;
RESET sift.test_limits;

-- H5 + T3-18b: Repeated parallel ranged builds reuse one global SIFT_STAGE_DSA_TRANCHE and
-- collect worker slices via part_idx index with exact row/check parity.
CREATE TABLE h5_par_facts (id int, grp int, pad text) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO h5_par_facts
SELECT i, (i * 773) % 200 + 1, repeat(md5(i::text), 6)
FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) h5_par_facts;

SET sift.test_limits = 'f2_granule_rows=1024,par_range_granules=1';
SET maintenance_work_mem = '512kB';
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
DO $$
DECLARE
	k int;
	st record;
BEGIN
	FOR k IN 1..6 LOOP
		EXECUTE format('CREATE INDEX h5_idx_%s ON h5_par_facts USING sift_col (grp, id, pad) WITH (key_order = ''grp, id'')', k);
		SELECT * INTO st FROM sift._test_build_stats();
		IF st.workers_launched <= 0 OR st.partitions < 2 THEN
			RAISE EXCEPTION 'H5: build % did not run parallel ranged (workers=%, parts=%)', k, st.workers_launched, st.partitions;
		END IF;
		IF (SELECT count(*) FROM sift.check(format('h5_idx_%s', k)::regclass, true)) <> 0 THEN
			RAISE EXCEPTION 'H5: build % failed sift.check', k;
		END IF;
		EXECUTE format('DROP INDEX h5_idx_%s', k);
	END LOOP;
END $$;
SELECT 'ok' AS h5_repeated_par_builds_ok;
DROP TABLE h5_par_facts;
RESET sift.test_limits;

-- H6a + T3-6: Unfrozen multi-xact streaming build (> 512 KiB streamed per part, writing SEC_VERS via SiftPartBuf).
CREATE TABLE h6a_unfrozen (id int, grp int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO h6a_unfrozen
SELECT i, (i * 773) % 50 + 1,
       md5(i::text) || md5((i * 3)::text) || md5((i * 7)::text) || md5((i * 11)::text) || md5((i * 13)::text) || md5((i * 17)::text)
FROM generate_series(1, 4000) i;
INSERT INTO h6a_unfrozen
SELECT i, (i * 773) % 50 + 1,
       md5(i::text) || md5((i * 5)::text) || md5((i * 11)::text) || md5((i * 19)::text) || md5((i * 23)::text) || md5((i * 29)::text)
FROM generate_series(4001, 8000) i;
ANALYZE h6a_unfrozen;

SET maintenance_work_mem = '512kB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX h6a_unfrozen_idx ON h6a_unfrozen USING sift_col (grp, id, pad) WITH (key_order = 'grp, id');

SELECT partitions >= 2 AS h6a_partitioned,
       stage_chunks_encoded > 0 AS h6a_staged
FROM sift._test_build_stats();
SELECT count(*) = 0 AS h6a_check_clean FROM sift.check('h6a_unfrozen_idx', true);
SELECT sift_helpers.f2_same('SELECT grp, count(*), sum(id::bigint) FROM h6a_unfrozen GROUP BY 1 ORDER BY 1') AS h6a_parity;
DROP TABLE h6a_unfrozen;

RESET maintenance_work_mem;
RESET min_parallel_table_scan_size;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
RESET jit;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
