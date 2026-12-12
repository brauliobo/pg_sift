CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.grouped_min_df = 64;
SET sift.test_rank_mode = 0;

CREATE TABLE cb (k int, t text, pad text);
ALTER TABLE cb ALTER pad SET STORAGE PLAIN;
INSERT INTO cb
SELECT g, CASE g % 4 WHEN 0 THEN 'alpha' WHEN 1 THEN 'alpine' ELSE 'beta' END, repeat('x', 4100)
FROM generate_series(1, 17000) g;
CREATE INDEX cb_idx ON cb USING sift (t) WITH (positions = off);
SELECT term, get_byte(blob, 0) = 2 AND get_byte(blob, 8) >= 64 AS grouped
FROM unnest(ARRAY['alpha', 'alpine']) term, LATERAL sift._test_term_blob('cb_idx', term);

CREATE FUNCTION cb_rank(q text) RETURNS TABLE (k int, score real) LANGUAGE sql AS $$
  SELECT cb.k, sift.score(ctid) FROM cb WHERE t @@> q ORDER BY sift.score(ctid) DESC LIMIT 20
$$;
CREATE TEMP TABLE cb_first AS SELECT * FROM cb_rank('al* OR alpine');
CREATE TEMP TABLE cb_second AS SELECT * FROM cb_rank('al* OR alpine');
SELECT count(*) = 20 AND min(score) > 0 AS scored,
       NOT EXISTS (TABLE cb_first EXCEPT ALL TABLE cb_second) AND
       NOT EXISTS (TABLE cb_second EXCEPT ALL TABLE cb_first) AS same
FROM cb_first;

DROP TABLE cb_first, cb_second;
DROP FUNCTION cb_rank(text);

SET work_mem = '4MB';
SET sift.test_limits = 'blob_keep_min=512';
SET sift.backend_cache_kb = 0;
SET sift.async_maintenance = off;
SET jit = off;

CREATE FUNCTION cb_compare() RETURNS boolean LANGUAGE sql AS $$
  WITH top_ten AS (
    SELECT k, sift.score(ctid) AS score FROM cb WHERE k > 1 AND t @@> 'alpha' ORDER BY score DESC, k LIMIT 10
  ), exhaustive AS (
    SELECT k, sift.score(ctid) AS score FROM cb WHERE k > 1 AND t @@> 'alpha' ORDER BY score DESC, k OFFSET 0
  )
  SELECT count(*) = 10 AND min(score) > 0 AND min(score) = max(score)
    AND array_agg((k, score)) = (SELECT array_agg((k, score)) FROM (TABLE exhaustive LIMIT 10) ref)
  FROM top_ten
$$;

CREATE TEMP TABLE cb_work (groups int, decoded int, windows int, bytes bigint, peak bigint, resident int);
CREATE PROCEDURE cb_check(n int) LANGUAGE plpgsql AS $$
DECLARE
  b record;
  stats jsonb;
  plan jsonb;
  g int := n / 256;
BEGIN
  SELECT * INTO STRICT b FROM sift._test_term_blob('cb_idx', 'alpha');
  IF pg_relation_size('cb') <> n * 8192 OR (SELECT count(*) FROM sift.segments('cb_idx') WHERE kind = 'immutable') <> 1
     OR b.df <> n - 1 OR b.flags & 3 <> 0 OR get_byte(b.blob, 0) <> 2
     OR substring(b.blob FROM 9 FOR 4) <> set_byte(decode('00000000', 'hex'), 0, g) THEN
    RAISE EXCEPTION 'expected % pages in % grouped posting groups', n, n / 256;
  END IF;
  PERFORM set_config('sift.test_rank_mode', '0', false);
  PERFORM sift._test_read_stats(true);
  EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, WAL, TIMING OFF, FORMAT JSON)
    SELECT k FROM cb WHERE k > 1 AND t @@> 'alpha' ORDER BY sift.score(ctid) DESC, k LIMIT 10$q$ INTO plan;
  SELECT jsonb_object_agg(key, value) INTO stats FROM sift._test_read_stats();
  IF NOT (plan->0->'Plan' @> '{"Actual Rows":10, "Temp Read Blocks":0, "Temp Written Blocks":0, "WAL Bytes":0}'
          AND plan @? '$.** ? (@."Custom Plan Provider" == "Sift BM25 Search" && @."Actual Rows" > 0)'
          AND stats @> '{"cursors":1, "rank_streams":1, "blobs":0, "blob_hits":0, "blob_bytes":0}')
     OR (stats->>'stream_groups')::int IS DISTINCT FROM g THEN
    RAISE EXCEPTION 'unexpected ranking at % pages: % %', n, stats, plan;
  END IF;
  INSERT INTO cb_work VALUES (g, (stats->>'metadata_groups')::int, (stats->>'metadata_windows')::int,
    (stats->>'metadata_bytes')::bigint, (stats->>'stream_cursor_bytes')::bigint, (stats->>'resident_groups')::int);
  FOR m IN 0..2 LOOP
    PERFORM set_config('sift.test_rank_mode', m::text, false);
    IF cb_compare() IS NOT TRUE THEN
      RAISE EXCEPTION 'incorrect top ten at % pages in mode %', n, m;
    END IF;
  END LOOP;
END $$;

-- At df 8192 the writer compares codec sizes and selects LIST. Leave the first page out of the index.
SELECT 'DROP INDEX cb_idx', 'TRUNCATE cb',
       format('INSERT INTO cb SELECT i, rpad(repeat(''alpha '', 2 + i %% 4), 30), repeat(''x'', 4100)
               FROM generate_series(1, %s) i', n),
       'VACUUM (FREEZE, ANALYZE) cb',
       'CREATE INDEX cb_idx ON cb USING sift (t) WITH (positions = off) WHERE k > 1',
       format('CALL cb_check(%s)', n)
FROM unnest(ARRAY[512, 2048, 8192]) n \gexec

SELECT groups FROM cb_work
WHERE (resident BETWEEN 1 AND 16 AND peak BETWEEN 1 AND 131072
       AND decoded BETWEEN groups AND 2 * groups + 16 AND windows BETWEEN 1 AND 2 * ceil(groups / 8.0) + 2
       AND bytes BETWEEN 1 AND 2 * (20 + 40 * groups) + 16 * 40) IS NOT TRUE \g (format=unaligned)
SELECT a.groups FROM cb_work a JOIN cb_work b ON b.groups = 4 * a.groups
WHERE b.decoded > 5 * a.decoded OR b.windows > 5 * a.windows OR b.bytes > 5 * a.bytes \g (format=unaligned)

ALTER TABLE cb SET (parallel_workers = 2);
SET sift.parallel_scan = on;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
SET parallel_leader_participation = off;
SET max_parallel_workers_per_gather = 2;
DO $$
DECLARE
  plan jsonb;
BEGIN
  EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, WAL, TIMING OFF, FORMAT JSON)
    CREATE TEMP TABLE cb_parallel AS
    SELECT k, sift.score(ctid) AS score FROM cb WHERE k > 1 AND t @@> 'alpha' ORDER BY score DESC, k LIMIT 10$q$ INTO plan;
  IF NOT (plan->0->'Plan' @> '{"Actual Rows":10, "Temp Read Blocks":0, "Temp Written Blocks":0}'
          AND plan @? '$.** ? (@."Workers Launched" == 2)' AND
          plan @? '$.** ? (@."Custom Plan Provider" == "Sift BM25 Search" && @."Parallel Aware" == true && @."Actual Rows" > 0)') THEN
    RAISE EXCEPTION 'missing parallel ranking: %', plan;
  END IF;
END $$;
SET max_parallel_workers_per_gather = 0;
SELECT array_agg((k, score) ORDER BY ctid) = (SELECT array_agg((k, score)) FROM (
  SELECT * FROM (SELECT k, sift.score(ctid) AS score FROM cb WHERE k > 1 AND t @@> 'alpha'
                 ORDER BY score DESC, k OFFSET 0) all_rows LIMIT 10
) ref) AS parallel_top FROM cb_parallel \g (format=unaligned)
DROP TABLE cb_parallel;
DELETE FROM cb WHERE k % 7 = 0 OR (k - 1) / 256 = 15 OR ((k - 1) / 256 % 3 = 1 AND k % 256 > 3);
SELECT cb_compare() AS after_delete \g (format=unaligned)
REINDEX INDEX cb_idx;
SELECT cb_compare() AS after_reindex \g (format=unaligned)
RESET sift.backend_cache_kb;
SELECT cb_compare() AS cold, cb_compare() AS warm \g (format=unaligned)
RESET sift.test_limits;
DROP TABLE cb_work;
DROP PROCEDURE cb_check(int);
DROP FUNCTION cb_compare();
DROP TABLE cb;
DROP EXTENSION pg_sift_test;
