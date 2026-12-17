#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then
	echo '1..0 # SKIP requires Format 2'
	exit 0
fi

plan 5
node_init res 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
statement_timeout = '15s'"
node_start res || bail "start server"

sql res <<'SQL' >/dev/null || bail "create fixture"
CREATE EXTENSION pg_sift;
CREATE TABLE facts (id int, grp int, sub int, amount int);
INSERT INTO facts SELECT i, i % 16, i % 64, i % 100 FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_col ON facts USING sift_col (id, grp, sub, amount)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'id');
CREATE INDEX facts_pa ON facts USING sift_preagg (grp, sub) INCLUDE (amount)
	WITH (granularity = 'granule', grouping_sets = '(grp), (grp, sub)');

CREATE FUNCTION public.explain_cov(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON) ' || q INTO j;
	RETURN jsonb_path_query_first(j::jsonb, '$.**."Sift"');
END $$;
SQL

# 1. Clean multi-cube preagg: planned == actual, cube ordinal >= 0, direct > 0, residual == 0, no fallback
out=$(sql res <<'SQL'
SET max_parallel_workers_per_gather = 0;
WITH s AS (SELECT public.explain_cov('SELECT grp, sum(amount) FROM facts GROUP BY grp') AS x)
SELECT
	x -> 'Derived Coverage' ->> 'Planned Source',
	x -> 'Derived Coverage' ->> 'Actual Source',
	(x -> 'Derived Coverage' ->> 'Cube')::int >= 0,
	(x -> 'Derived Coverage' ->> 'Direct Granules')::bigint > 0,
	COALESCE((x -> 'Derived Coverage' ->> 'Residual Granules')::bigint, 0) = 0,
	(x -> 'Derived Coverage') ? 'Fallback Reason'
FROM s;
SQL
) || bail "clean preagg coverage check"
check "clean multi-cube preagg reports planned/actual source, cube, direct granules, zero residual" test "$out" = 'facts_pa|facts_pa|t|t|t|f'

# 2. Second cube ordinal matches (grp, sub)
out=$(sql res <<'SQL'
SET max_parallel_workers_per_gather = 0;
WITH s1 AS (SELECT public.explain_cov('SELECT grp, sum(amount) FROM facts GROUP BY grp') -> 'Derived Coverage' AS c),
     s2 AS (SELECT public.explain_cov('SELECT grp, sub, sum(amount) FROM facts GROUP BY grp, sub') -> 'Derived Coverage' AS c)
SELECT
	(s1.c ->> 'Cube')::int <> (s2.c ->> 'Cube')::int,
	(s2.c ->> 'Actual Source') = 'facts_pa',
	(s2.c ->> 'Direct Granules')::bigint > 0
FROM s1, s2;
SQL
) || bail "second cube ordinal check"
check "different grouping sets report distinct cube ordinals" test "$out" = 't|t|t'

# 3. Uncommitted DELETE in READ COMMITTED triggers live correction (Corrected Granules > 0)
out=$(sql res <<'SQL'
SET max_parallel_workers_per_gather = 0;
BEGIN;
DELETE FROM facts WHERE id = 1;
WITH s AS (SELECT public.explain_cov('SELECT grp, sum(amount) FROM facts GROUP BY grp') -> 'Derived Coverage' AS c)
SELECT
	c ->> 'Planned Source',
	c ->> 'Actual Source',
	(c ->> 'Corrected Granules')::bigint > 0,
	(c ->> 'Direct Granules')::bigint > 0
FROM s;
ROLLBACK;
SQL
) || bail "pending delete live correction check"
check "uncommitted delete in READ COMMITTED triggers live correction with direct + corrected granules" test "$out" = 'facts_pa|facts_pa|t|t'

# 4. Verify answer parity during residual fallback against sift.enable_agg = off
out=$(sql res <<'SQL'
SET max_parallel_workers_per_gather = 0;
BEGIN;
DELETE FROM facts WHERE id <= 50;
CREATE TEMP TABLE t_on AS SELECT grp, count(*) AS c, sum(amount) AS s FROM facts GROUP BY grp;
SET LOCAL sift.enable_agg = off;
CREATE TEMP TABLE t_off AS SELECT grp, count(*) AS c, sum(amount) AS s FROM facts GROUP BY grp;
SELECT count(*) FROM (
	(SELECT * FROM t_on EXCEPT ALL SELECT * FROM t_off)
	UNION ALL
	(SELECT * FROM t_off EXCEPT ALL SELECT * FROM t_on)
) d;
ROLLBACK;
SQL
) || bail "residual fallback parity check"
check "residual fallback produces identical results to PostgreSQL aggregate" test "$out" = '0'

# 5. Full fallback to base under SERIALIZABLE (live correction disabled; pending_delete forces base scan)
out=$(sql res <<'SQL'
SET max_parallel_workers_per_gather = 0;
BEGIN ISOLATION LEVEL SERIALIZABLE;
DELETE FROM facts WHERE id % 1000 = 1;
WITH s AS (SELECT public.explain_cov('SELECT grp, sum(amount) FROM facts GROUP BY grp') -> 'Derived Coverage' AS c)
SELECT
	c ->> 'Planned Source',
	c ->> 'Actual Source',
	(c ->> 'Direct Granules')::bigint = 0,
	(c ->> 'Residual Granules')::bigint > 0,
	c ->> 'Fallback Reason'
FROM s;
ROLLBACK;
SQL
) || bail "full fallback to base check"
check "full execution fallback reports Planned Source=facts_pa, Actual Source=base, residual > 0, and typed slug" test "$out" = 'facts_pa|base|t|t|granule_not_visible'

node_stop res
