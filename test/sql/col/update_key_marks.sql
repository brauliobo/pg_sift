-- A non-key UPDATE on an interleaved composite-key table must narrow granule
-- candidates with conservative key marks before building a full TID directory.
-- Duplicate keys spanning granules and truncated-prefix keys must remain exact.
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.backend_cache_kb = 32768;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET sift.enable_agg = on;

-- Case 1: interleaved composite key, point non-key UPDATE avoids TID directory.
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TABLE t_interleaved(id int PRIMARY KEY, k1 int, k2 int, gone int, v int);
INSERT INTO t_interleaved
SELECT i, i * 31 % 1024, i / 1024, NULL, i % 8
-- 262,144 rows create >16 granules with overlapping TID envelopes.
FROM generate_series(1, 262144) i;
CREATE INDEX t_interleaved_idx ON t_interleaved USING sift_col (id, k1, k2, gone, v)
	WITH (key_order = 'k1, k2');
ANALYZE t_interleaved;
DO $$
DECLARE
	before_bytes bigint;
	extra_bytes bigint;
	fast int[];
	expected int[];
	p json;
	q text := 'SELECT id FROM t_interleaved WHERE k1 = 557 AND gone IS NULL
		ORDER BY k2 DESC, id LIMIT 8 OFFSET 124';
BEGIN
	SELECT coalesce(sum(total_bytes), 0) INTO before_bytes
	FROM pg_backend_memory_contexts
	WHERE name = 'sift f2 tid directory';

	UPDATE t_interleaved SET gone = 7 WHERE id = 131123;
	IF NOT FOUND THEN RAISE EXCEPTION 'missing target'; END IF;

	SELECT coalesce(sum(total_bytes), 0) - before_bytes INTO extra_bytes
	FROM pg_backend_memory_contexts
	WHERE name = 'sift f2 tid directory';

	q := 'SELECT ARRAY(' || q || ')';
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO p;
	IF p::text NOT LIKE '%Sift Ordered Scan%' THEN
		RAISE EXCEPTION 'missing ordered path';
	END IF;
	EXECUTE q INTO fast;

	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE q INTO expected;

	IF fast IS DISTINCT FROM expected OR cardinality(expected) <> 8 OR 131123 = ANY(expected) THEN
		RAISE EXCEPTION 'page after update differs';
	END IF;
	IF extra_bytes > 0 THEN
		RAISE EXCEPTION 'one exact key update built a full TID directory (% bytes)', extra_bytes;
	END IF;
END $$;
SELECT 'interleaved_ok' AS result;
ROLLBACK;

-- Case 2: duplicate composite keys spanning multiple granules.
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TABLE t_dup(id int PRIMARY KEY, k1 int, k2 int, gone int, v int);
INSERT INTO t_dup
SELECT i, 1, 10, NULL, i % 16
FROM generate_series(1, 20000) i;
CREATE INDEX t_dup_idx ON t_dup USING sift_col (id, k1, k2, gone, v)
	WITH (key_order = 'k1, k2');
ANALYZE t_dup;
UPDATE t_dup SET gone = 3 WHERE id = 12345;
DO $$
DECLARE
	fast int;
	expected int;
BEGIN
	SELECT count(*) INTO fast FROM t_dup WHERE k1 = 1 AND k2 = 10 AND gone IS NULL;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	SELECT count(*) INTO expected FROM t_dup WHERE k1 = 1 AND k2 = 10 AND gone IS NULL;
	IF fast IS DISTINCT FROM expected OR expected <> 19999 THEN
		RAISE EXCEPTION 'duplicate key count mismatch: % vs %', fast, expected;
	END IF;
END $$;
SELECT 'dup_ok' AS result;
ROLLBACK;

-- Case 3: truncated-prefix key (long text suffix beyond key mark width).
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TABLE t_trunc(id int PRIMARY KEY, k1 int, k2 text, gone int, v int);
INSERT INTO t_trunc
SELECT i, i % 16, repeat('a', 64) || lpad((i % 256)::text, 4, '0'), NULL, i % 8
FROM generate_series(1, 16384) i;
CREATE INDEX t_trunc_idx ON t_trunc USING sift_col (id, k1, k2, gone, v)
	WITH (key_order = 'k1, k2');
ANALYZE t_trunc;
UPDATE t_trunc SET gone = 9 WHERE id = 8193;
DO $$
DECLARE
	fast int;
	expected int;
BEGIN
	SELECT count(*) INTO fast FROM t_trunc WHERE k1 = 1 AND gone IS NULL;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	SELECT count(*) INTO expected FROM t_trunc WHERE k1 = 1 AND gone IS NULL;
	IF fast IS DISTINCT FROM expected THEN
		RAISE EXCEPTION 'truncated prefix count mismatch: % vs %', fast, expected;
	END IF;
END $$;
SELECT 'trunc_ok' AS result;
ROLLBACK;
