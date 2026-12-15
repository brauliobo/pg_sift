#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
node_init rc9sc 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
work_mem = '4MB'"
node_start rc9sc || bail "start rc9 scope server"
sql rc9sc 'CREATE EXTENSION pg_sift_test CASCADE' || bail "install testing functions"

out=$(sql rc9sc <<'SQL' 2>&1
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE dim_pairs (
  member int,
  owner_id int,
  PRIMARY KEY (member, owner_id)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_pairs SELECT m, 1 + (m % 4) FROM generate_series(0, 15) m;

CREATE TABLE facts (
  id int PRIMARY KEY,
  day date NOT NULL,
  member int NOT NULL,
  category int NOT NULL,
  amount int NOT NULL,
  excluded_at timestamp
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts USING sift_col
  (id, day, member, category, amount, excluded_at)
WITH (key_order = 'id', time_slice = '1 month', track_changes = 'ctid', preagg = 'off');

SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 512) \g /dev/null

INSERT INTO facts
SELECT i,
       DATE '2025-01-01' + ((i - 1) / 512) * 31 + ((i - 1) % 28),
       (i - 1) % 16,
       (i - 1) % 4,
       ((i - 1) % 100) + 1,
       NULL
FROM generate_series(1, 2048) i;

SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') \g /dev/null
SELECT sift._test_f2_compact('facts_base', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_base') p
JOIN sift.parts('facts_base') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
ANALYZE dim_pairs, facts;

CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
WITH (pairs = 'dim_pairs(member, owner_id)', dims = 'category', measures = 'amount', refresh = 'manual')
WHERE excluded_at IS NULL;

CREATE FUNCTION public.except_all_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  a text[];
  b text[];
  diffs bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO a;
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO b;
  SELECT count(*) INTO diffs FROM (
    (SELECT x FROM unnest(a) x EXCEPT ALL SELECT x FROM unnest(b) x)
    UNION ALL
    (SELECT x FROM unnest(b) x EXCEPT ALL SELECT x FROM unnest(a) x)
  ) d;
  RETURN cardinality(b) > 0 AND diffs = 0;
END $$;

CREATE FUNCTION public.scope_check(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
  RETURN concat_ws('|',
    public.except_all_parity(q),
    jsonb_path_query_first(j, '$.**."Scope Source"') #>> '{}',
    jsonb_path_query_first(j, '$.**."Scope Fallback"') #>> '{}');
END $$;

-- Update + reassign (fact member + pair owner) + delete within same lag interval
UPDATE facts SET amount = 5000, category = 3 WHERE id = 10;
UPDATE facts SET member = 1 WHERE id = 10;
DELETE FROM facts WHERE id = 10;

UPDATE facts SET amount = 9999 WHERE id = 11;
UPDATE facts SET amount = 1 WHERE id = 12;
UPDATE dim_pairs SET owner_id = 2 WHERE member = 0;
UPDATE dim_pairs SET owner_id = 1 WHERE member = 3;

-- Query with MIN/MAX + pair edit + col-delta + delete (previously risked outside_rows -> Join cliff)
SELECT 'scope_minmax', public.scope_check(
  $$SELECT p.owner_id, count(*), sum(f.amount), min(f.amount), max(f.amount)
    FROM facts f JOIN dim_pairs p ON p.member = f.member
    WHERE f.excluded_at IS NULL
    GROUP BY p.owner_id ORDER BY p.owner_id$$);

SELECT 'scope_cat', public.scope_check(
  $$SELECT category, count(*), sum(amount), min(amount), max(amount)
    FROM facts
    WHERE excluded_at IS NULL
      AND member IN (SELECT member FROM dim_pairs WHERE owner_id = 1)
      AND day >= DATE '2025-01-01' AND day < DATE '2025-02-01'
    GROUP BY category$$);
SQL
) || { diag "$out"; bail "rc9 residual scope test failed"; }

check "scope minmax + pair edit + update/reassign/delete stays Stored summary" \
	grep -qx 'scope_minmax|t|Stored summary' <<<"$out"
check "scope filtered category + minmax stays Stored summary" \
	grep -qx 'scope_cat|t|Stored summary' <<<"$out"
