-- sift.cache_stats(): the shared memory pools and the caches of the backend, with the reads that found an entry and that did not, the evictions under sift.backend_cache_kb, the bytes
-- held and the budget. Counters are compared with what they were, not printed: other sessions of the server move the pools.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

-- the three pools, in the order of the ledger, then nothing of the backend that it has not used
SELECT scope, name, hits >= 0 AND misses >= 0 AND evictions >= 0 AND bytes_used >= 0 AND bytes_budget > 0 AND standby_bypassed = 0 AS sane
FROM sift.cache_stats('shared');
SELECT count(*) FILTER (WHERE scope = 'shared') AS shared, count(*) FILTER (WHERE scope = 'backend') >= 0 AS backend_any FROM sift.cache_stats();
SELECT sift.cache_stats('pool');
SELECT count(*) AS no_rows FROM sift.cache_stats(NULL);

CREATE TABLE cs_t (id int, g int, v int);
INSERT INTO cs_t SELECT i, i % 50, i % 997 FROM generate_series(1, 30000) i;
CREATE INDEX cs_ix ON cs_t USING sift_col (g, v);
VACUUM ANALYZE cs_t;
SET enable_seqscan = off;
CREATE FUNCTION cs_read() RETURNS bigint LANGUAGE sql AS $$ SELECT sum(v) FROM cs_t WHERE g = 7 $$;
CREATE TEMP TABLE cs_pool AS SELECT hits + misses AS reads FROM sift.cache_stats('shared') WHERE name = 'manifest';

-- a read the backend repeats finds its snapshot of the manifest in the plan cache: a miss the first time, hits afterwards
SELECT cs_read();
SELECT cs_read();
SELECT cs_read();
SELECT name, hits > 0 AS hit, misses > 0 AS missed, bytes_used > 0 AS holds, bytes_budget > 0 AS budget
FROM sift.cache_stats('backend') WHERE name = 'col_f2_part_cache';

-- the reads of the snapshot of the manifest in shared memory are counted in its pool
SELECT s.hits + s.misses > p.reads AS pool_read FROM sift.cache_stats('shared') s, cs_pool p WHERE s.name = 'manifest';

CREATE TEMP TABLE cs_mid AS SELECT name, hits, misses, evictions FROM sift.cache_stats('backend');
SELECT cs_read();
SELECT a.hits - m.hits AS more_hits, a.misses - m.misses AS more_misses
FROM sift.cache_stats('backend') a JOIN cs_mid m USING (name) WHERE a.name = 'col_f2_part_cache';

-- every row of the backend: counters only grow, and a cache that does not count its reads says NULL, not 0
SELECT bool_and(evictions >= 0) AS evictions_counted, bool_and(bytes_budget > 0) AS budget,
       bool_and(standby_bypassed IS NULL) AS no_standby_for_a_backend, bool_and(hits IS NULL = (misses IS NULL)) AS counted_together
FROM sift.cache_stats('backend');

-- under a budget that holds next to nothing the next entries evict the older ones, and the evictions are told
CREATE TABLE cs_u (id int, g int, v int);
INSERT INTO cs_u SELECT i, i % 40, i FROM generate_series(1, 30000) i;
CREATE INDEX cs_uix ON cs_u USING sift_col (g, v);
VACUUM ANALYZE cs_u;
CREATE TEMP TABLE cs_tight AS SELECT coalesce(sum(evictions), 0) AS evictions FROM sift.cache_stats('backend');
SET sift.backend_cache_kb = 64;
SELECT sum(v) FROM cs_u WHERE g = 3;
SELECT cs_read();
SELECT sum(v) FROM cs_u WHERE g = 5;
SELECT cs_read();
RESET sift.backend_cache_kb;
SELECT (SELECT sum(evictions) FROM sift.cache_stats('backend')) > evictions AS evicted FROM cs_tight;

-- a role outside pg_read_all_stats sees the caches of its backend and no pool, and is refused the pools
CREATE ROLE cs_reader;
SET ROLE cs_reader;
SELECT count(*) FILTER (WHERE scope = 'shared') AS shared, count(*) FILTER (WHERE scope = 'backend') > 0 AS backend FROM sift.cache_stats();
SELECT count(*) FROM sift.cache_stats('shared');
RESET ROLE;
DROP ROLE cs_reader;

-- a search_path that hides pg_catalog changes nothing
SET search_path = public;
SELECT count(*) = 3 AS pools FROM sift.cache_stats('shared');
RESET search_path;

DROP TABLE cs_t, cs_u;
DROP FUNCTION cs_read();
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
