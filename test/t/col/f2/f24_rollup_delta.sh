#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
node_init f24delta 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '8MB'
work_mem = '8MB'"
node_start f24delta || bail "start f24_rollup_delta server"
sql f24delta 'CREATE EXTENSION pg_sift_test CASCADE' || bail "install testing functions"

# 3-level contribution tree fixture: 272 partitions x 1 L1 part (fanout 16 -> 17 L1, 2 L2, 1 L3 root)
# plus a lookup-joined part-granularity preagg to verify lifted part-summary reuse.
out=$(sql f24delta <<'SQL' 2>&1
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.4';
SET sift.test_limits = 'f2_granule_rows=16';

CREATE TABLE records (
  id int PRIMARY KEY,
  grp int NOT NULL,
  cat_id int NOT NULL,
  val int NOT NULL,
  fval float8 NOT NULL,
  dkey int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX records_col ON records USING sift_col
  (id, grp, cat_id, val, fval, dkey)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');

-- Split into 272 partitions (key stride 16) so each slice is a distinct L1 part
SELECT sift._test_f2_split_many('records_col', 1, NULL, 271, 16) \g /dev/null

INSERT INTO records (id, grp, cat_id, val, fval, dkey)
SELECT g,
       ((g / 16) % 8) + 1,
       (g / 16 + g) % 4,
       (g % 100) + 10,
       ((g % 50) + 1) * 0.25,
       ((g / 16) % 32) + (g % 4)
FROM generate_series(0, 4351) g;

SELECT sift._test_f2_stage_flush('records_col') \g /dev/null
SELECT sift._test_f2_slab_flush('records_col', part_id, key_lo)
FROM sift._test_f2_partitions('records_col') \g /dev/null
SELECT sift._test_f2_compact('records_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('records_col') p
JOIN sift.parts('records_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null

ANALYZE records;

CREATE INDEX records_mixed_pa ON records USING sift_preagg
  (grp, cat_id)
WITH (measures = 'count(*), sum(val), avg(val), sum(fval), count(distinct dkey)',
      granularity = 'global', refresh = 'manual');

CREATE INDEX records_add_pa ON records USING sift_preagg
  (grp, cat_id)
WITH (measures = 'count(*), sum(val), avg(val)',
      granularity = 'global', refresh = 'manual');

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
    (SELECT unnest(a) EXCEPT ALL SELECT unnest(b))
    UNION ALL
    (SELECT unnest(b) EXCEPT ALL SELECT unnest(a))
  ) d;
  RETURN diffs = 0;
END;
$$;

SELECT 'NPARTS=' || count(*) FROM sift.parts('records_col');
SQL
) || { diag "$out"; bail "setup failed"; }
check "f24_rollup_delta fixture built (272 L1 parts, 3-level tree)" grep -q 'NPARTS=272' <<< "$out"

# Verify initial parity and sift.check = 0
out=$(sql f24delta <<'SQL' 2>&1
SELECT public.except_all_parity(
  'SELECT grp, cat_id, count(*), sum(val), round(avg(val), 4), round(sum(fval)::numeric, 4), count(distinct dkey) FROM records GROUP BY grp, cat_id ORDER BY grp, cat_id'
) AS mixed_ok,
public.except_all_parity(
  'SELECT grp, cat_id, count(*), sum(val), round(avg(val), 4) FROM records GROUP BY grp, cat_id ORDER BY grp, cat_id'
) AS add_ok,
(SELECT count(*) FROM sift.check('records_mixed_pa')) AS chk_mixed,
(SELECT count(*) FROM sift.check('records_add_pa')) AS chk_add;
SQL
) || { diag "$out"; bail "initial parity failed"; }
check "initial mixed & additive parity and sift.check = 0" test "$out" = "t|t|0|0"

# Mutate 1 single slice (part 0, row id = 5) and settle its DV via VACUUM (keeping all 272 L1 parts)
out=$(sql f24delta <<'SQL' 2>&1
DELETE FROM records WHERE id = 5;
VACUUM records;

-- 1) Mixed merge-only index (float8 sum + exact distinct): affected ancestor path only
SELECT sift._test_f2_preagg_contrib_stats(true) \g /dev/null
SELECT sift.maintain('records_mixed_pa') \g /dev/null
SELECT 'MIXED_STATS=' || contrib_children_merged || ':' || unchanged_payload_bytes_rewritten || ':' || base_granules_decoded
FROM sift._test_f2_preagg_contrib_stats(false);

-- 2) Additive index with dict dim: exact signed patch path
SELECT sift._test_f2_preagg_contrib_stats(true) \g /dev/null
SELECT sift.maintain('records_add_pa') \g /dev/null
SELECT 'ADD_STATS=' || contrib_children_merged || ':' || unchanged_payload_bytes_rewritten || ':' || base_granules_decoded
FROM sift._test_f2_preagg_contrib_stats(false);

SELECT 'PARITY=' ||
  public.except_all_parity(
    'SELECT grp, cat_id, count(*), sum(val), round(avg(val), 4), round(sum(fval)::numeric, 4), count(distinct dkey) FROM records GROUP BY grp, cat_id ORDER BY grp, cat_id'
  ) || ':' ||
  public.except_all_parity(
    'SELECT grp, cat_id, count(*), sum(val), round(avg(val), 4) FROM records GROUP BY grp, cat_id ORDER BY grp, cat_id'
  ) || ':' ||
  (SELECT count(*) FROM sift.check('records_mixed_pa')) || ':' ||
  (SELECT count(*) FROM sift.check('records_add_pa'));
SQL
) || { diag "$out"; bail "delta refresh failed"; }

mixed_stats=$(sed -n 's/^MIXED_STATS=//p' <<< "$out" | head -n1)
add_stats=$(sed -n 's/^ADD_STATS=//p' <<< "$out" | head -n1)
parity=$(sed -n 's/^PARITY=//p' <<< "$out" | head -n1)
diag "mixed_stats=$mixed_stats add_stats=$add_stats parity=$parity"

IFS=: read -r m_merged m_rewritten m_decoded <<< "$mixed_stats"
IFS=: read -r a_merged a_rewritten a_decoded <<< "$add_stats"

check "mixed merge-only tree refresh merged <= 48 children ($m_merged / 272 parts)" \
  test "$m_merged" -gt 0 -a "$m_merged" -le 48
check "mixed tree refresh rewrote 0 unchanged payload bytes ($m_rewritten)" \
  test "$m_rewritten" -eq 0
check "mixed tree refresh decoded only dirty slice ($m_decoded <= 2, 0 unchanged base decodes)" \
  test "$m_decoded" -le 2

check "additive dict-dim tree patch merged <= 12 children ($a_merged / 272 parts)" \
  test "$a_merged" -gt 0 -a "$a_merged" -le 12
check "additive tree refresh rewrote 0 unchanged payload bytes ($a_rewritten)" \
  test "$a_rewritten" -eq 0
check "additive tree refresh decoded <= 1 base granule ($a_decoded)" \
  test "$a_decoded" -le 1

check "post-delta bidirectional EXCEPT ALL parity and sift.check = 0 ($parity)" \
  test "$parity" = "true:true:0:0"

# Test lifted lookup-joined part-summary reuse (multi-granule L1 part, 1 granule changed)
out=$(sql f24delta <<'SQL' 2>&1
SET client_min_messages = warning;
SET sift.test_limits = 'f2_granule_rows=32';

CREATE TABLE dim_items (
  item_id int PRIMARY KEY,
  itype text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_rules (
  id int PRIMARY KEY,
  itype text NOT NULL,
  raw_cat text NOT NULL,
  mapped_cat text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE events (
  id int PRIMARY KEY,
  item_id int NOT NULL,
  val int NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_items_j ON dim_items USING sift_col (item_id) WITH (track_changes = 'item_id');
CREATE INDEX dim_rules_j ON dim_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_rules_k ON dim_rules (itype, raw_cat);

INSERT INTO dim_items SELECT g, 't' || (g % 2) FROM generate_series(1, 8) g;
INSERT INTO dim_rules SELECT i * 10 + c, 't' || i, 'c' || c, 'mc' || ((i + c) % 4)
FROM generate_series(0, 1) i, generate_series(0, 3) c;

CREATE INDEX events_col ON events USING sift_col (id, item_id, val, doc)
WITH (key_order = 'id', paths = 'doc.tags[]{raw_cat astext, score float8}', preagg = 'off', track_changes = 'id');

INSERT INTO events
SELECT g, 1 + (g % 8), (g % 20) + 1,
       jsonb_build_object('tags', jsonb_build_array(jsonb_build_object('raw_cat', 'c' || (g % 4), 'score', (g % 5) + 1.0)))
FROM generate_series(0, 255) g;

SELECT sift._test_f2_stage_flush('events_col') \g /dev/null
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo)
FROM sift._test_f2_partitions('events_col') \g /dev/null
SELECT sift._test_f2_compact('events_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('events_col') p
JOIN sift.parts('events_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
ANALYZE dim_items, dim_rules, events;

SELECT $$item_id -> dim_items(item_id, itype) | dim_rules(itype, raw_cat=raw_cat) -> (mapped_cat)$$ AS lspec \gset
CREATE INDEX events_lookup_part_pa ON events USING sift_preagg (item_id)
WITH (unnest = 'doc.tags', dims = 'mapped_cat', measures = 'count(score), avg(score)',
      granularity = 'part', refresh = 'manual', list_lookup = :'lspec');

-- Delete 1 row in granule 0 of the 8-granule L1 part; unchanged 7 granules must be reused
DELETE FROM events WHERE id = 1;
VACUUM events;

SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('events_lookup_part_pa') \g /dev/null
SELECT 'LOOKUP_PART=' || base_granules_decoded || ':' || summary_granules_reused || ':' ||
       (SELECT count(*) FROM sift.check('events_lookup_part_pa'))
FROM sift._test_f2_preagg_refresh_stats(false);
SQL
) || { diag "$out"; bail "lookup part-summary test failed"; }

lstat=$(sed -n 's/^LOOKUP_PART=//p' <<< "$out" | head -n1)
diag "lookup_part=$lstat"
IFS=: read -r l_dec l_reuse l_chk <<< "$lstat"
check "lookup-joined part summary reused >= 7/8 unchanged granules ($lstat)" \
  test "$l_dec" -le 1 -a "$l_reuse" -ge 7 -a "$l_chk" -eq 0
