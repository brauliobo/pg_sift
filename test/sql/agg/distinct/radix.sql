SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

-- The last 512 rows put two different masks on each of 256 keys in bucket zero.
SET jit = off;
SET sift.async_maintenance = off;
SET work_mem = '4MB';
SET hash_mem_multiplier = 1;
SET sift.agg_force = on;
SET sift.test_limits = 'dist_fused_radix=512,dist_pair_radix=512,dist_final_scratch=128,dist_bucket_bytes=1048576';

CREATE FUNCTION du_bucket(bigint, int) RETURNS int AS '$libdir/pg_sift', 'sift_test_du_bucket' LANGUAGE C STRICT;
CREATE FUNCTION du_stats(
	OUT fused bigint, OUT converted bigint, OUT finished bigint, OUT accepted bigint,
	OUT buckets bigint, OUT largest bigint, OUT retained bigint, OUT allocated bigint, OUT used bigint,
	OUT peak bigint, OUT visits bigint, OUT probes bigint, OUT comparisons bigint, OUT sort_bound bigint,
	OUT sorted bigint, OUT emitted bigint)
AS '$libdir/pg_sift', 'sift_test_du_stats' LANGUAGE C;

CREATE TABLE radix (id int, n int, g int, f int, v bigint, skew bigint) WITH (autovacuum_enabled = false);
WITH hot AS MATERIALIZED (
	SELECT array_agg(v) AS vals FROM (
		SELECT -i::bigint * 1000003 AS v FROM generate_series(1, 32768) i
		WHERE du_bucket(-i::bigint * 1000003, 0) = 0 LIMIT 256
	) s
)
INSERT INTO radix
SELECT i, n, 1, (i + i / 256) % 8,
       CASE WHEN i <> 1024 THEN (i % 1024 - 512)::bigint * 1000003 END,
       CASE WHEN i >= n - 512 THEN vals[1 + i % 256]
            WHEN i <> 1024 THEN (i % 768)::bigint * 1000003 END
FROM hot, (VALUES (2048), (8192), (32768)) sizes(n), LATERAL generate_series(0, n - 1) i;
CREATE INDEX radix_col ON radix USING sift_col (n, id, g, f, v, skew) WITH (key_order='n,id');
VACUUM (FREEZE, ANALYZE) radix;

DO $$
DECLARE q text; p jsonb; s record; ok boolean; rows_ int; col text; arms int; prev_visits bigint; prev_probes bigint;
BEGIN
	FOR col, arms IN VALUES ('v', 8), ('skew', 8), ('skew', 1) LOOP
		prev_visits := NULL;
		prev_probes := NULL;
		FOREACH rows_ IN ARRAY ARRAY[2048, 8192, 32768] LOOP
			q := format('SELECT g, count(DISTINCT %1$I) AS total %2$s FROM radix WHERE n = %3$s GROUP BY g',
			            col, CASE WHEN arms = 1 THEN '' ELSE format('
				, count(DISTINCT %1$I) FILTER (WHERE f = 0) AS f0
				, count(DISTINCT %1$I) FILTER (WHERE f = 1) AS f1
				, count(DISTINCT %1$I) FILTER (WHERE f IN (1, 2)) AS f12
				, count(DISTINCT %1$I) FILTER (WHERE f >= 3) AS f3p
				, count(DISTINCT %1$I) FILTER (WHERE f < 4) AS f03
				, count(DISTINCT %1$I) FILTER (WHERE f <> 5) AS nf5
				, count(DISTINCT %1$I) FILTER (WHERE f = 7) AS f7', col) END, rows_);
			PERFORM du_stats();
			EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, TIMING OFF, FORMAT JSON) ' || q INTO p;
			p := p->0->'Plan';
			SELECT * INTO s FROM du_stats();
			EXECUTE 'CREATE TEMP TABLE got_res ON COMMIT DROP AS ' || q;
			SET LOCAL sift.enable_agg = off;
			SET LOCAL sift.enable_col_scan = off;
			SET LOCAL sift.enable_scan = off;
			EXECUTE 'WITH want AS MATERIALIZED (' || q || ')
				SELECT NOT EXISTS ((TABLE got_res EXCEPT ALL TABLE want)
					UNION ALL (TABLE want EXCEPT ALL TABLE got_res))' INTO ok;
			RESET sift.enable_scan;
			RESET sift.enable_col_scan;
			RESET sift.enable_agg;
			DROP TABLE got_res;
			IF (ok AND p->>'Custom Plan Provider' = 'Sift Aggregate' AND (p->>'Actual Loops')::int = 1
				AND (p->>'Actual Rows')::numeric = 1 AND NOT (p->>'Parallel Aware')::boolean AND (p->>'Temp Written Blocks')::int = 0
				AND (p#>>'{Sift,I/O and Memory,Spill Count}')::int = 0
				AND (p->>'Temp Read Blocks')::int = 0 AND (p->>'WAL Bytes')::bigint = 0
				AND s.fused = (arms = 8)::int AND s.converted = 1 AND s.finished = 1
				AND s.accepted = rows_ - 1 AND s.emitted = 1024 AND s.buckets = 64
				AND s.peak BETWEEN 1 AND 1048576 AND s.used BETWEEN 1 AND 128 AND s.allocated = 0
				AND s.visits BETWEEN s.accepted AND 4 * rows_ + 2048
				AND s.probes BETWEEN 1 AND 16 * s.visits
				AND CASE WHEN col = 'skew' THEN s.largest > s.retained AND s.retained > 0
					AND s.largest >= 512 AND s.sorted = 1 AND s.comparisons BETWEEN 1 AND s.sort_bound
					ELSE s.sorted = 0 END) IS NOT TRUE THEN
				RAISE EXCEPTION 'radix % rows, % arms, %: %, %', rows_, arms, col, s, p;
			END IF;
			IF s.visits > 5 * prev_visits OR (col = 'v' AND s.probes > 5 * prev_probes) THEN
				RAISE EXCEPTION 'distinct work grew from % visits, % probes to %', prev_visits, prev_probes, s;
			END IF;
			prev_visits := s.visits;
			prev_probes := s.probes;
		END LOOP;
	END LOOP;
END $$;

DROP FUNCTION du_stats(), du_bucket(bigint, int);
DROP TABLE radix;
RESET sift.test_limits;
RESET sift.agg_force;
RESET hash_mem_multiplier;
RESET work_mem;
RESET sift.async_maintenance;
RESET jit;
