# Shared node, multi-partition schema/data setup, and parity/plan check functions
# for Format 2 residual lineage and MVCC TAP tests.

residual_fixture_init_node() {
	local node=$1 extra_ext=${2:-} start_msg=${3:-"start residual server"} ext_msg=${4:-"install testing functions"}
	node_init "$node" 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
work_mem = '4MB'"
	node_start "$node" || bail "$start_msg"
	sql "$node" "CREATE EXTENSION pg_sift_test CASCADE;${extra_ext:+ $extra_ext}" || bail "$ext_msg"
}

residual_fixture_preamble_sql() {
	cat <<'SQL'
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';
SQL
}

residual_fixture_schema_sql() {
	cat <<'SQL'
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
SQL
}

residual_fixture_check_funcs_sql() {
	cat <<'SQL'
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

CREATE FUNCTION public.scope_derived(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
  RETURN (jsonb_path_query_first(j, '$.**."Scope Source"') #>> '{}') = 'Stored summary';
END $$;
SQL
}
