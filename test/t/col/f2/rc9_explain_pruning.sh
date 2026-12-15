#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then
	echo '1..0 # SKIP requires Format 2'
	exit 0
fi

plan 6
node_init prun 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
statement_timeout = '15s'"
node_start prun || bail "start server"

sql prun <<'SQL' >/dev/null || bail "create fixture"
CREATE EXTENSION pg_sift;
CREATE TABLE facts (id int, val int, bucket int, tag text, amount int) WITH (parallel_workers = 2);
INSERT INTO facts
SELECT i, i / 100, i % 4, 'k_' || md5(i::text), i % 100
FROM generate_series(1, 65536) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_col ON facts USING sift_col (id, val, bucket, tag, amount)
	WITH (key_order = 'id', skip_index = 'tag: bloom', preagg = 'off');

CREATE FUNCTION public.explain_granules(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON) ' || q INTO j;
	RETURN jsonb_path_query_first(j::jsonb, '$.**."Sift"');
END $$;

CREATE FUNCTION public.gran_balance_ok(s jsonb) RETURNS boolean LANGUAGE sql AS $$
	WITH g AS (SELECT s -> 'Granules' AS x)
	SELECT (x ->> 'Considered')::bigint =
		COALESCE((x ->> 'Scanned')::bigint, 0) +
		COALESCE((x ->> 'Answered From Stored Aggregates')::bigint, 0) +
		COALESCE((x ->> 'Pruned By Zone Map')::bigint, 0) +
		COALESCE((x ->> 'Pruned By Bloom Filter')::bigint, 0) +
		COALESCE((x ->> 'Pruned By Skip Index')::bigint, 0) +
		COALESCE((x ->> 'Pruned By Dictionary')::bigint, 0) +
		COALESCE((x ->> 'Pruned By Search')::bigint, 0) +
		COALESCE((x ->> 'Pruned By TID Range')::bigint, 0) +
		COALESCE((x ->> 'Pruned By Scope Router')::bigint, 0)
	FROM g;
$$;
SQL

out=$(sql prun <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
WITH s AS (SELECT public.explain_granules('SELECT count(*), sum(amount) FROM facts WHERE val BETWEEN 100 AND 120') AS x)
SELECT public.gran_balance_ok(x),
       (x -> 'Granules' ->> 'Considered')::bigint > 0,
       (x -> 'Granules' ->> 'Pruned By Zone Map')::bigint > 0
FROM s;
SQL
) || bail "zone prune check"
check "zone map pruning satisfies considered = scanned + stored + sum(pruning)" test "$out" = 't|t|t'

out=$(sql prun <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
WITH s AS (SELECT public.explain_granules('SELECT count(*) FROM facts WHERE tag = ''no_such_key_rc9''') AS x)
SELECT public.gran_balance_ok(x),
       (x -> 'Granules' ->> 'Pruned By Bloom Filter')::bigint > 0,
       (x -> 'Granules' ->> 'Pruned By Skip Index')::bigint = 0,
       (x -> 'Granules' ->> 'Pruned By Zone Map')::bigint = 0
FROM s;
SQL
) || bail "bloom prune check"
check "bloom filter pruning is attributed to Bloom Filter, not Skip Index or Zone Map" test "$out" = 't|t|t|t'

out=$(sql prun <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
WITH s AS (SELECT public.explain_granules('SELECT count(*) FROM facts WHERE bucket = 999') AS x)
SELECT public.gran_balance_ok(x),
       (x -> 'Granules' ->> 'Pruned By Zone Map')::bigint + (x -> 'Granules' ->> 'Pruned By Skip Index')::bigint > 0,
       (x -> 'Granules' ->> 'Scanned')::bigint = 0
FROM s;
SQL
) || bail "exact prune check"
check "exact predicate pruning satisfies granule balance with zero scanned" test "$out" = 't|t|t'

# Insert rows into L0 write buffer slab and verify slab is NOT attributed to Granules.Scanned
sql prun <<'SQL' >/dev/null || bail "insert l0 slab rows"
INSERT INTO facts SELECT 100000 + i, (100000 + i) / 100, i % 4, 'slab_' || i, i FROM generate_series(1, 32) i;
SQL

out=$(sql prun <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
WITH s AS (SELECT public.explain_granules('SELECT count(*) FROM facts WHERE id > 99999') AS x)
SELECT (NOT (x ? 'Granules') OR public.gran_balance_ok(x)),
       (x -> 'Storage Parts' ->> 'Write Buffer Slabs Read')::bigint > 0,
       COALESCE((x -> 'Granules' ->> 'Scanned')::bigint, 0) = 0
FROM s;
SQL
) || bail "slab accounting check"
check "L0 write-buffer slab is counted as slab, not Granules.Scanned" test "$out" = 't|t|t'

# Parallel execution merges all granule counters accurately
out=$(sql prun <<'SQL'
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
WITH s AS (SELECT public.explain_granules('SELECT bucket, count(*), sum(amount) FROM facts WHERE tag = ''no_such_key_rc9'' GROUP BY bucket') AS x)
SELECT public.gran_balance_ok(x),
       (x -> 'Granules' ->> 'Considered')::bigint > 0,
       (x -> 'Granules' ->> 'Pruned By Bloom Filter')::bigint > 0
FROM s;
SQL
) || bail "parallel bloom prune check"
check "parallel execution merges bloom and granule counters with exact balance" test "$out" = 't|t|t'

out=$(sql prun <<'SQL'
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
WITH s AS (SELECT public.explain_granules('SELECT bucket, count(*), sum(amount) FROM facts WHERE val BETWEEN 100 AND 200 GROUP BY bucket') AS x)
SELECT public.gran_balance_ok(x),
       (x -> 'Granules' ->> 'Pruned By Zone Map')::bigint > 0,
       (x -> 'Granules' ->> 'Scanned')::bigint > 0
FROM s;
SQL
) || bail "parallel zone prune check"
check "parallel execution merges zone pruning and scanned granules with exact balance" test "$out" = 't|t|t'

node_stop prun
