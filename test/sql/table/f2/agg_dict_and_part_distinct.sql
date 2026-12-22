-- sift_table aggregates use SVEC_DICT32 dictionary codes for GROUP BY / COUNT(DISTINCT)
-- and answer clean whole-part COUNT(DISTINCT text) from part dictionaries with 0 granules scanned.
-- Parity against PostgreSQL seqscan must remain exact across NULLs, wide blobs, dirty inserts,
-- deletes, column deltas, and residual WHERE predicates.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE FUNCTION pg_temp.scanned_granules(stmt text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || stmt INTO j;
	RETURN COALESCE((j->0->'Plan'->'Sift'->'Granules'->>'Scanned')::int, 0);
END $$;

CREATE FUNCTION pg_temp.check_scalar_parity(stmt text) RETURNS TABLE(val bigint, parity_ok bool) LANGUAGE plpgsql AS $$
DECLARE
	a bigint;
	b bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE stmt INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE stmt INTO b;
	RETURN QUERY SELECT a, (a IS NOT DISTINCT FROM b);
END $$;

CREATE FUNCTION pg_temp.check_group_parity(stmt text) RETURNS TABLE(ngroups bigint, parity_ok bool) LANGUAGE plpgsql AS $$
DECLARE
	diffs bigint;
	cnt bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || stmt;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE _pg_res ON COMMIT DROP AS ' || stmt;
	SELECT
		(SELECT count(*) FROM (SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res) x) +
		(SELECT count(*) FROM (SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res) y),
		(SELECT count(*) FROM _sift_res)
	INTO diffs, cnt;
	DROP TABLE _sift_res, _pg_res;
	RETURN QUERY SELECT cnt, (diffs = 0);
END $$;

CREATE TABLE dict_tbl (
	id  int NOT NULL,
	tag text,
	grp text,
	val int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

-- 1. Clean sealed table with NULLs: COUNT(DISTINCT tag) scans 0 granules from part dictionaries
INSERT INTO dict_tbl (id, tag, grp, val)
SELECT g,
       CASE WHEN g % 17 = 0 THEN NULL ELSE repeat('k', 40) || '_' || (g % 30)::text END,
       'g_' || (g % 12)::text,
       g % 7
FROM generate_series(1, 25000) g;
VACUUM (FREEZE, ANALYZE) dict_tbl;

SELECT pg_temp.scanned_granules('SELECT count(DISTINCT tag) FROM dict_tbl') AS clean_dist_granules;
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM dict_tbl');
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT grp) FROM dict_tbl');

-- 2. GROUP BY text and filtered COUNT(DISTINCT text) use SVEC_DICT32 dictionary codes
SELECT * FROM sift._test_exec_dict_stats(true) \g /dev/null
SELECT * FROM pg_temp.check_group_parity('SELECT tag, count(*) AS c, sum(val) AS s FROM dict_tbl GROUP BY tag');
SELECT group_batches > 0 AS used_group_dict_codes FROM sift._test_exec_dict_stats(false);

SELECT * FROM sift._test_exec_dict_stats(true) \g /dev/null
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM dict_tbl WHERE val >= 3');
SELECT dist_batches > 0 AS used_dist_dict_codes FROM sift._test_exec_dict_stats(false);

-- 3. Residual WHERE (vqual) must NOT take the part-dictionary shortcut
SELECT pg_temp.scanned_granules('SELECT count(DISTINCT tag) FROM dict_tbl WHERE length(tag) > 43') > 0 AS vqual_scans_granules;
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM dict_tbl WHERE length(tag) > 43');

-- 4. Dirty / uncommitted inserts in an open transaction: falls back safely for the new part
BEGIN;
INSERT INTO dict_tbl (id, tag, grp, val)
SELECT 100000 + g, 'uncommitted_' || (g % 5)::text, 'g_new', 1
FROM generate_series(1, 50) g;
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM dict_tbl');
SELECT * FROM pg_temp.check_group_parity('SELECT grp, count(DISTINCT tag) AS nd FROM dict_tbl GROUP BY grp');
ROLLBACK;

-- After ROLLBACK, the sealed part still uses part dicts (0 granules), while the aborted L0 part is scanned (1 granule)
SELECT pg_temp.scanned_granules('SELECT count(DISTINCT tag) FROM dict_tbl') AS post_rollback_granules;
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM dict_tbl');

-- 5. Pending deletes (before VACUUM) and deletion vectors (after VACUUM): exact parity
DELETE FROM dict_tbl WHERE tag = repeat('k', 40) || '_0' OR tag = repeat('k', 40) || '_1';
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM dict_tbl');
SELECT * FROM pg_temp.check_group_parity('SELECT tag, count(*) AS c FROM dict_tbl GROUP BY tag');

VACUUM ANALYZE dict_tbl;
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM dict_tbl');

-- 6. Column delta (UPDATE of tag column): falls back safely from part-dict and codes_view
UPDATE dict_tbl SET tag = 'patched_val' WHERE id IN (2, 3, 4);
UPDATE dict_tbl SET tag = NULL WHERE id = 5;
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM dict_tbl');
SELECT * FROM pg_temp.check_group_parity('SELECT tag, count(*) AS c FROM dict_tbl GROUP BY tag');

-- 7. Wide blob (>4 KB text -> SIFT_COLTAG_WIDE_BLOB in SEC_VARIANT_EXC): exact parity
CREATE TABLE wide_dict_tbl (
	id  int NOT NULL,
	tag text
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO wide_dict_tbl (id, tag)
SELECT g,
       CASE WHEN g = 100 THEN repeat('w', 5000) || '_a'
            WHEN g = 200 THEN repeat('w', 5000) || '_b'
            WHEN g % 10 = 0 THEN NULL
            ELSE 'short_' || (g % 8)::text
       END
FROM generate_series(1, 1000) g;
VACUUM (FREEZE, ANALYZE) wide_dict_tbl;
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM wide_dict_tbl');
SELECT * FROM pg_temp.check_group_parity('SELECT tag, count(*) AS c FROM wide_dict_tbl GROUP BY tag');

-- 8. All-NULL text column: exact parity
CREATE TABLE null_dict_tbl (
	id  int NOT NULL,
	tag text
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO null_dict_tbl SELECT g, NULL FROM generate_series(1, 500) g;
VACUUM (FREEZE, ANALYZE) null_dict_tbl;
SELECT * FROM pg_temp.check_scalar_parity('SELECT count(DISTINCT tag) FROM null_dict_tbl');

DROP TABLE dict_tbl, wide_dict_tbl, null_dict_tbl;
DROP EXTENSION pg_sift_test, pg_sift;
