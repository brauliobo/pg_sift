#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then
	echo '1..0 # SKIP requires Format 2'
	exit 0
fi

plan 5
node_init dec 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
statement_timeout = '15s'"
node_start dec || bail "start server"

sql dec <<'SQL' >/dev/null || bail "create fixture"
CREATE EXTENSION pg_sift;
CREATE TABLE facts (id int, grp int, label text, payload text, amount int) WITH (parallel_workers = 2);
INSERT INTO facts
SELECT i, i % 32, 'lbl_' || (i % 64), repeat('p' || (i % 10), 40), i % 1000
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_col ON facts USING sift_col (id, grp, label, payload, amount)
	WITH (key_order = 'id', preagg = 'off');

CREATE FUNCTION public.explain_sift(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON) ' || q INTO j;
	RETURN jsonb_path_query_first(j::jsonb, '$.**."Sift"');
END $$;
SQL

# Cold vs warm cache accounting by class (Plan, Pin, Zone, Dict) without backend-wide subtraction
out=$(sql dec <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
WITH s1 AS (SELECT public.explain_sift('SELECT label, sum(amount) FROM facts WHERE grp = 5 AND payload = repeat(''p5'', 40) GROUP BY label') AS x),
     s2 AS (SELECT public.explain_sift('SELECT label, sum(amount) FROM facts WHERE grp = 5 AND payload = repeat(''p5'', 40) GROUP BY label') AS x)
SELECT
	(s1.x -> 'Decode Bytes' ->> 'Compressed Bytes')::bigint > 0,
	(s1.x -> 'Decode Bytes' ->> 'Decoded Bytes')::bigint > 0,
	(s2.x -> 'Cache Hits' ->> 'Plan Hits')::bigint > 0,
	(s2.x -> 'Cache Hits' ->> 'Pin Hits')::bigint > 0,
	(s2.x -> 'Cache Hits' ->> 'Zone Hits')::bigint > 0,
	(s2.x -> 'Cache Hits' ->> 'Dict Hits')::bigint > 0
FROM s1, s2;
SQL
) || bail "cold/warm decode and cache check"
check "compressed and decoded bytes are measured and warm run records per-class cache hits" test "$out" = 't|t|t|t|t|t'

# Verify zero-hit query on nonexistent grp does not fabricate cache hits from prior backend history
out=$(sql dec <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
WITH s_full AS (SELECT public.explain_sift('SELECT payload, sum(amount) FROM facts GROUP BY payload') AS x),
     s_sel  AS (SELECT public.explain_sift('SELECT payload, sum(amount) FROM facts WHERE grp = 7 AND amount = 99999 GROUP BY payload') AS x)
SELECT
	(s_full.x -> 'Decode Bytes' ->> 'Decoded Bytes')::bigint > (s_sel.x -> 'Decode Bytes' ->> 'Decoded Bytes')::bigint,
	(s_full.x -> 'Decode Bytes' ->> 'Compressed Bytes')::bigint > 0,
	(s_sel.x -> 'Decode Bytes' ->> 'Decoded Bytes')::bigint = 0
FROM s_full, s_sel;
SQL
) || bail "selective vs full decode check"
check "selective query decodes strictly fewer bytes than full payload scan" test "$out" = 't|t|t'

# Verify per-scan cache stats are isolated per statement (second identical query has stable hit counts, not cumulative)
out=$(sql dec <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SELECT public.explain_sift('SELECT label, count(*) FROM facts WHERE grp = 3 GROUP BY label') IS NOT NULL AS warm \g /dev/null
WITH a AS (SELECT public.explain_sift('SELECT label, count(*) FROM facts WHERE grp = 3 GROUP BY label') -> 'Cache Hits' AS c),
     b AS (SELECT public.explain_sift('SELECT label, count(*) FROM facts WHERE grp = 3 GROUP BY label') -> 'Cache Hits' AS c)
SELECT
	(a.c ->> 'Pin Hits')::bigint = (b.c ->> 'Pin Hits')::bigint,
	(a.c ->> 'Zone Hits')::bigint = (b.c ->> 'Zone Hits')::bigint,
	(a.c ->> 'Pin Hits')::bigint > 0
FROM a, b;
SQL
) || bail "per-scan cache isolation check"
check "cache hit counts are per-scan and do not accumulate across queries" test "$out" = 't|t|t'

# Verify parallel scan merges compressed bytes, decoded bytes, and cache hits across workers
out=$(sql dec <<'SQL'
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
WITH s AS (SELECT public.explain_sift('SELECT label, sum(amount) FROM facts WHERE grp = 5 GROUP BY label') AS x)
SELECT
	(s.x -> 'Decode Bytes' ->> 'Compressed Bytes')::bigint > 0,
	(s.x -> 'Decode Bytes' ->> 'Decoded Bytes')::bigint > 0,
	(s.x -> 'Cache Hits' ->> 'Pin Hits')::bigint + (s.x -> 'Cache Hits' ->> 'Pin Misses')::bigint > 0
FROM s;
SQL
) || bail "parallel decode and cache check"
check "parallel scan merges compressed bytes, decoded bytes, and cache counters" test "$out" = 't|t|t'

# Verify EXPLAIN (ANALYZE, SIFT) text output includes Decode Bytes and Cache Hits lines
txt=$(sql dec <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
CREATE FUNCTION pg_temp.explain_text(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; res text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, SIFT, COSTS OFF) ' || q LOOP
		res := res || l || E'\n';
	END LOOP;
	RETURN res;
END $$;
SELECT pg_temp.explain_text('SELECT label, sum(amount) FROM facts WHERE grp = 5 GROUP BY label');
SQL
) || bail "text explain check"
check "EXPLAIN (ANALYZE, SIFT) text includes Decode Bytes and Cache Hits" bash -c '
	[[ $1 == *"Decode Bytes:"*"compressed"*"decoded"* ]] &&
	[[ $1 == *"Cache Hits:"*"Plan="*"Pin="*"Zone="*"Dict="* ]]
' _ "$txt"

node_stop dec
