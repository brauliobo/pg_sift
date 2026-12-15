#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
node_init rc9mvcc 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
work_mem = '4MB'"
node_start rc9mvcc || bail "start rc9 mvcc server"
sql rc9mvcc 'CREATE EXTENSION pg_sift_test CASCADE; CREATE EXTENSION dblink;' || bail "install extensions"

out=$(sql rc9mvcc <<'SQL' 2>&1
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';

SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
  current_database(), current_user, current_setting('port'),
  split_part(current_setting('unix_socket_directories'), ',', 1))) \g /dev/null
SELECT dblink_exec('writer', 'SET sift.async_maintenance = off') \g /dev/null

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
  amount int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts USING sift_col (id, day, member, amount)
WITH (key_order = 'id', track_changes = 'id', preagg = 'off');

SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 512) \g /dev/null

INSERT INTO facts
SELECT i, DATE '2025-01-01' + ((i - 1) / 512) * 31 + ((i - 1) % 28),
       (i - 1) % 16, ((i - 1) % 50) + 1
FROM generate_series(1, 2048) i;

SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') \g /dev/null
SELECT sift._test_f2_compact('facts_base', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_base') p
JOIN sift.parts('facts_base') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
ANALYZE dim_pairs, facts;

CREATE INDEX facts_pa ON facts USING sift_preagg (member) INCLUDE (amount)
WITH (base = 'facts_base', measures = 'count(*), sum(amount)', granularity = 'part', refresh = 'manual');

CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
WITH (pairs = 'dim_pairs(member, owner_id)', measures = 'amount', refresh = 'manual');

-- First update + refresh so BATCH_CD is active
UPDATE facts SET amount = amount + 5 WHERE id = 10;
SELECT sift.maintain('facts_pa') \g /dev/null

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

CREATE FUNCTION public.pa_derived(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
  RETURN (jsonb_path_query_first(j, '$.**."Derived Index"') #>> '{}') = 'facts_pa'
     AND coalesce((jsonb_path_query_first(j, '$.**."Derived Coverage"."Direct Granules"') #>> '{}')::int, 0) > 0;
END $$;

CREATE FUNCTION public.scope_derived(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
  RETURN (jsonb_path_query_first(j, '$.**."Scope Source"') #>> '{}') = 'Stored summary';
END $$;

-- Hold an old REPEATABLE READ snapshot while writer performs repeated updates, deletes, and pair edits
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(*) FROM facts \g /dev/null
SELECT dblink_exec('writer', 'UPDATE facts SET amount = amount + 100 WHERE id IN (10, 11)') \g /dev/null
SELECT dblink_exec('writer', 'DELETE FROM facts WHERE id = 12') \g /dev/null
SELECT dblink_exec('writer', 'UPDATE dim_pairs SET owner_id = 2 WHERE member = 0') \g /dev/null

SELECT 'old_pa',
  public.except_all_parity('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member'),
  public.pa_derived('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member');
SELECT 'old_scope',
  public.except_all_parity('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id'),
  public.scope_derived('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id');
COMMIT;

-- New snapshot sees all committed changes while staying derived
SELECT 'new_pa',
  public.except_all_parity('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member'),
  public.pa_derived('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member');
SELECT 'new_scope',
  public.except_all_parity('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id'),
  public.scope_derived('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id');

SELECT dblink_disconnect('writer') \g /dev/null
SQL
) || { diag "$out"; bail "rc9 residual mvcc test failed"; }

check "old snapshot preagg parity and derived" grep -qx 'old_pa|t|t' <<<"$out"
check "old snapshot scope parity and derived" grep -qx 'old_scope|t|t' <<<"$out"
check "new snapshot preagg parity and derived" grep -qx 'new_pa|t|t' <<<"$out"
check "new snapshot scope parity and derived" grep -qx 'new_scope|t|t' <<<"$out"
