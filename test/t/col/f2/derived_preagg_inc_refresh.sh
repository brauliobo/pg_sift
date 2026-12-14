#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
node_init inc 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '256kB'
work_mem = '4MB'"
node_start inc || bail "start preagg incremental refresh server"
sql inc 'CREATE EXTENSION pg_sift_test CASCADE' || bail "install testing functions"

# Fixture: facts / dim_entities / dim_mappings (4 partitions x 4 granules x 128 rows = 2,048 rows).
out=$(sql inc <<'SQL' 2>&1
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE dim_entities (
  entity_id int PRIMARY KEY,
  etype text NOT NULL,
  note text NOT NULL DEFAULT 'init'
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_mappings (
  id int PRIMARY KEY,
  etype text NOT NULL,
  cat text NOT NULL,
  sub text NOT NULL,
  mapped_cat text NOT NULL,
  mapped_sub text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  val int NOT NULL,
  extra int NOT NULL DEFAULT 0,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, cat, sub);

INSERT INTO dim_entities (entity_id, etype)
SELECT g, 't' || ((g - 1) % 4)
FROM generate_series(1, 16) g;

INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub)
SELECT (e * 100) + (c * 10) + s,
       't' || e, 'c' || c, 's' || s,
       'mc' || ((e + c) % 4), 'ms' || ((e + s) % 4)
FROM generate_series(0, 3) e, generate_series(0, 3) c, generate_series(0, 3) s;

CREATE INDEX facts_col ON facts USING sift_col
  (id, entity_id, event_date, val, extra, doc)
WITH (key_order = 'id',
      paths = 'doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'id');

SELECT sift._test_f2_split_many('facts_col', 1, NULL, 3, 512) \g /dev/null

INSERT INTO facts (id, entity_id, event_date, val, extra, doc)
SELECT g,
       1 + (g / 128),
       DATE '2025-01-01' + ((g / 128) % 4) * 31 + (g % 28),
       (g % 50) + 1,
       0,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (g % 4), 'sub', 's' || ((g / 4) % 4),
                            'pol', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (g % 5) + 1.0)
       ))
FROM generate_series(0, 2047) g;

SELECT sift._test_f2_stage_flush('facts_col') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_col', part_id, key_lo)
FROM sift._test_f2_partitions('facts_col') \g /dev/null
SELECT sift._test_f2_compact('facts_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_col') p
JOIN sift.parts('facts_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
ANALYZE dim_entities, dim_mappings, facts;

CREATE INDEX facts_pa ON facts USING sift_preagg
  (entity_id, date_trunc('month', event_date::timestamp)) INCLUDE (val)
WITH (measures = 'count(*), sum(val), avg(val)', granularity = 'granule', refresh = 'manual');

SELECT $$entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub)$$ AS lookup \gset
CREATE INDEX facts_lookup_pa ON facts USING sift_preagg
  (entity_id, date_trunc('month', event_date::timestamp))
WITH (unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), per_fact',
      granularity = 'granule', refresh = 'manual',
      list_lookup = :'lookup');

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

SELECT (SELECT count(*) = 4 AND sum(granules) = 16 AND sum(rows) = 2048
        FROM sift.parts('facts_col') WHERE kind = 'immutable'),
       NOT EXISTS (SELECT FROM sift.check('facts_pa')),
       NOT EXISTS (SELECT FROM sift.check('facts_lookup_pa'));
SQL
) || { diag "$out"; bail "setup 4x4x128 fixture"; }
check "fixture built 4 partitions x 4 granules x 128 rows cleanly" test "$out" = 't|t|t'

PLAIN_Q="SELECT entity_id, date_trunc('month', event_date::timestamp), count(*), sum(val), round(avg(val)::numeric, 6) FROM facts GROUP BY 1, 2 ORDER BY 1, 2"
LOOKUP_Q="WITH items AS (SELECT f.id, f.entity_id, lm.mapped_cat, lm.mapped_sub, (it->>'score')::float8 AS score FROM facts f JOIN dim_entities e ON e.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it JOIN dim_mappings lm ON lm.etype = e.etype AND lm.cat = it->>'cat' AND lm.sub = it->>'sub') SELECT mapped_cat, mapped_sub, count(score), round(sum(score)::numeric, 4) FROM items GROUP BY 1, 2 ORDER BY 1, 2"

# Case 13: Concurrency — concurrent reader + writer + sift.maintain().
reader_log="$SIFT_TMP/case13-reader.log"
writer_log="$SIFT_TMP/case13-writer.log"
maint_log="$SIFT_TMP/case13-maint.log"

(
  for i in 1 2 3 4 5 6; do
    sql inc "SELECT count(*) FROM ($PLAIN_Q) p; SELECT count(*) FROM ($LOOKUP_Q) l;" || exit 1
  done
) >"$reader_log" 2>&1 &
r_pid=$!

(
  for i in 1 2 3 4; do
    sql inc "UPDATE dim_entities SET etype = 't' || (($i) % 4) WHERE entity_id = $i; UPDATE facts SET val = val + 1 WHERE id = $((i * 256));" || exit 1
  done
) >"$writer_log" 2>&1 &
w_pid=$!

(
  for i in 1 2 3 4; do
    sql inc "SELECT sift.maintain('facts_pa'); SELECT sift.maintain('facts_lookup_pa');" || exit 1
  done
) >"$maint_log" 2>&1 &
m_pid=$!

r_rc=0; w_rc=0; m_rc=0
wait "$r_pid" || r_rc=$?
wait "$w_pid" || w_rc=$?
wait "$m_pid" || m_rc=$?
check "case13 concurrent reader, writer, and maintain completed without errors" \
  test "$r_rc" -eq 0 -a "$w_rc" -eq 0 -a "$m_rc" -eq 0

out=$(sql inc <<SQL 2>&1
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT public.except_all_parity(\$\$ $PLAIN_Q \$\$),
       public.except_all_parity(\$\$ $LOOKUP_Q \$\$),
       NOT EXISTS (SELECT FROM sift.check('facts_pa')),
       NOT EXISTS (SELECT FROM sift.check('facts_lookup_pa'));
SQL
) || { diag "$out"; bail "case13 post-concurrency verify"; }
check "case13 post-concurrency EXCEPT ALL parity and sift.check clean" test "$out" = 't|t|t|t'

# Case 14: Snapshot isolation — REPEATABLE READ reader stays pinned across lookup edit, delete, and maintain.
snap_out="$(dir inc)/snap14.out"
sess_open inc snap14
sess_say snap14 \
  "BEGIN ISOLATION LEVEL REPEATABLE READ;" \
  "SELECT 's1_before', (SELECT sum(val) FROM facts), (SELECT count(*) FROM ($LOOKUP_Q) l);"
wait_for "grep -q '^s1_before|' '$snap_out'" 60
s1_before=$(grep '^s1_before|' "$snap_out" | head -n 1)
check "case14 snapshot S1 captured pre-mutation answer" test -n "$s1_before"

# Mutate facts + dim_entities in a separate session and maintain both preaggs.
out=$(sql inc <<'SQL' 2>&1
DELETE FROM facts WHERE id = 1500;
UPDATE dim_entities SET etype = 't3' WHERE entity_id = 5;
VACUUM facts;
SELECT sift.maintain('facts_col') \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT 's2_after', (SELECT sum(val) FROM facts);
SQL
) || { diag "$out"; bail "case14 concurrent mutation"; }
s2_after=$(grep '^s2_after|' <<<"$out" | head -n 1)

# Re-query inside snapshot S1 and commit.
sess_say snap14 \
  "SELECT 's1_after', (SELECT sum(val) FROM facts), (SELECT count(*) FROM ($LOOKUP_Q) l);" \
  "COMMIT;"
wait_for "grep -q '^s1_after|' '$snap_out'" 60
sess_close snap14
snap_rc=$?
s1_after=$(grep '^s1_after|' "$snap_out" | head -n 1)

check "case14 snapshot S1 stayed isolated across maintain" \
  test "$snap_rc" -eq 0 -a "${s1_before#s1_before|}" = "${s1_after#s1_after|}"
check "case14 new snapshot S2 sees mutated total" \
  test "${s2_after#s2_after|}" != "$(cut -d'|' -f2 <<<"$s1_before")"

out=$(sql inc <<SQL 2>&1
SELECT public.except_all_parity(\$\$ $PLAIN_Q \$\$),
       public.except_all_parity(\$\$ $LOOKUP_Q \$\$),
       NOT EXISTS (SELECT FROM sift.check('facts_pa')),
       NOT EXISTS (SELECT FROM sift.check('facts_lookup_pa'));
SQL
) || { diag "$out"; bail "case14 post-snapshot parity"; }
check "case14 post-snapshot EXCEPT ALL parity and sift.check clean" test "$out" = 't|t|t|t'

# Case 15: Tail trim / relation size boundedness after repeated incremental refreshes.
out=$(sql inc <<SQL 2>&1
SELECT pg_relation_size('facts_pa') AS pa_sz0,
       (SELECT sum(bytes) FROM sift.parts('facts_pa')) AS pa_data0 \gset
DO \$\$
DECLARE
  i int;
BEGIN
  FOR i IN 1..6 LOOP
    DELETE FROM facts WHERE id = 100 + i * 250;
    PERFORM sift.maintain('facts_col');
    PERFORM sift.maintain('facts_pa');
    PERFORM sift.maintain('facts_lookup_pa');
  END LOOP;
END \$\$;
VACUUM facts;
SELECT sift.maintain('facts_col') \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT sift.maintain('facts_lookup_pa') \g /dev/null
SELECT pg_relation_size('facts_pa') <= :pa_sz0 + GREATEST(:pa_data0 * 2, 65536),
       public.except_all_parity(\$\$ $PLAIN_Q \$\$),
       public.except_all_parity(\$\$ $LOOKUP_Q \$\$),
       NOT EXISTS (SELECT FROM sift.check('facts_pa')),
       NOT EXISTS (SELECT FROM sift.check('facts_lookup_pa'));
SQL
) || { diag "$out"; bail "case15 tail trim"; }
check "case15 repeated incremental refreshes keep relation size bounded and clean" test "$out" = 't|t|t|t|t'
