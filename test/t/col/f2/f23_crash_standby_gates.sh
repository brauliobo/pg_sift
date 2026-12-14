#!/usr/bin/env bash
# Unified Cross-Track Format 2.3 Crash, Standby WAL Replay & Storage/BPR Gate (v6.0.0rc8)
# Covers:
#   T1: Multi-hop (>2) compaction replay across `pg_ctl restart -m immediate`
#   T2: Standby WAL replay (atomic publication of PTAL v2, CDDIR v2, DV v2,
#       SEC_TRANSFORM_EVENT, ScopeRootV3, DerivedRootV3)
#   T3: Bounded multi-partition storage/BPR & quarantine reclaim check
# Generic typified fixtures ONLY: facts, dim_entities, dim_mappings, dim_pairs.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing

p=f23_primary
s=f23_standby

node_init "$p" 4 "wal_level = replica
max_wal_senders = 4
autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '256kB'
work_mem = '4MB'"
node_start "$p" || bail "primary start failed"

out=$(sql "$p" <<'SQL' 2>&1
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET TimeZone = 'UTC';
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

CREATE TABLE dim_pairs (
  member_id bigint NOT NULL,
  scope_key int NOT NULL,
  PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
  id int PRIMARY KEY,
  member_id bigint NOT NULL,
  entity_id int NOT NULL,
  event_day date NOT NULL,
  kind int NOT NULL,
  val int NOT NULL,
  extra int NOT NULL DEFAULT 0,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, cat, sub);

INSERT INTO dim_entities (entity_id, etype)
SELECT g, 't' || ((g - 1) % 4) FROM generate_series(1, 16) g;

INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub)
SELECT (e * 100) + (c * 10) + s,
       't' || e, 'c' || c, 's' || s,
       'mc' || ((e + c) % 4), 'ms' || ((e + s) % 4)
FROM generate_series(0, 3) e, generate_series(0, 3) c, generate_series(0, 3) s;

INSERT INTO dim_pairs (member_id, scope_key)
SELECT m::bigint, (m / 32) + 1 FROM generate_series(0, 255) m;

CREATE INDEX facts_base ON facts USING sift_col
  (id, member_id, entity_id, event_day, kind, val, extra, doc)
WITH (key_order = 'member_id, event_day',
      paths = 'doc.items[]{cat astext, sub astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 64) \g /dev/null

-- 4 partitions x 4 128-row granules = 2,048 rows.
INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
SELECT g,
       ((g / 512) * 64) + (g % 64),
       1 + (g / 128),
       DATE '2025-01-01' + ((g / 128) % 4) * 31 + (g % 28),
       g % 4,
       (g % 50) + 1,
       0,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (g % 4), 'sub', 's' || ((g / 4) % 4),
                            'score', (g % 5) + 1.0)
       ))
FROM generate_series(0, 2047) g;

SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
SELECT sift._test_f2_compact('facts_base', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_base') p
JOIN sift.parts('facts_base') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
SELECT sift._test_f2_compact('facts_base', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_base') p
JOIN sift.parts('facts_base') s ON s.part_id = p.part_id AND s.level = 1 \g /dev/null
ANALYZE dim_entities, dim_mappings, dim_pairs, facts;

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_day)
WITH (base = 'facts_base', pairs = 'dim_pairs(member_id, scope_key)',
      dims = 'kind', measures = 'val', ring_cols = 'id, kind, val',
      topk = '8', refresh = 'manual');

CREATE INDEX facts_pa ON facts USING sift_preagg
  (entity_id, date_trunc('month', event_day::timestamp)) INCLUDE (val)
WITH (base = 'facts_base', measures = 'count(*), sum(val), avg(val), min(val), max(val)',
      granularity = 'granule', refresh = 'manual');

SELECT $$entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub)$$ AS lookup_spec \gset
CREATE INDEX facts_lookup_pa ON facts USING sift_preagg
  (entity_id, date_trunc('month', event_day::timestamp))
WITH (base = 'facts_base', unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), per_fact',
      granularity = 'granule', refresh = 'manual',
      list_lookup = :'lookup_spec');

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
SQL
) || bail "primary fixture setup failed: $out"

node_clone "$p" "$s" 5 "hot_standby_feedback = on
wal_receiver_status_interval = 1s"
node_start "$s" || bail "standby start failed"
check "standby catches up after initial fixture" catchup "$p" "$s"

QS=(
	"SELECT count(*), sum(val), min(val), max(val) FROM facts"
	"SELECT count(*), sum(val) FROM facts WHERE event_day BETWEEN DATE '2025-01-01' AND DATE '2025-01-15'"
	"SELECT entity_id, date_trunc('month', event_day::timestamp), count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val) FROM facts GROUP BY 1, 2 ORDER BY 1, 2"
	"SELECT lm.mapped_cat, lm.mapped_sub, count((it->>'score')::float8), round(sum((it->>'score')::float8)::numeric, 4) FROM facts f JOIN dim_entities e ON e.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it JOIN dim_mappings lm ON lm.etype = e.etype AND lm.cat = it->>'cat' AND lm.sub = it->>'sub' GROUP BY 1, 2 ORDER BY 1, 2"
	"SELECT kind, count(*), sum(val), min(val), max(val) FROM facts WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1) GROUP BY kind ORDER BY kind"
	"SELECT count(DISTINCT member_id) FROM facts WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1)"
	"SELECT id, member_id, event_day, val FROM facts WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1) ORDER BY event_day DESC, id DESC LIMIT 8"
)

answers() {
	local q
	for q in "${QS[@]}"; do
		sql "$1" "SET TimeZone = 'UTC'" "SET sift.enable_agg = on" "SET sift.enable_scan = on" "SET sift.agg_force = on" "$q" 2>&1 | tr '\n' ' '
		echo
	done
}

agree() {
	local pa sa
	pa=$(answers "$p")
	sa=$(answers "$s")
	out=$sa
	check "$1: no query error on standby" test "$(grep -c ERROR <<<"$sa")" -eq 0
	check "$1: standby matches primary" test "$sa" == "$pa"
}

agree "initial 4-partition fixture"

# ============================================================================
# T1: Multi-hop (>2) compaction replay across `pg_ctl restart -m immediate`
# ============================================================================
out=$(sql "$p" <<'SQL' 2>&1
SET client_min_messages = warning;
SET sift.test_limits = 'f2_granule_rows=128';
DO $$
DECLARE
  hop int;
  p1_id bigint;
  gens bigint[];
BEGIN
  SELECT part_id INTO p1_id FROM sift._test_f2_partitions('facts_base') ORDER BY part_id LIMIT 1;
  FOR hop IN 1..3 LOOP
    INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
    SELECT 4000 + hop * 100 + i, i % 32, 1, DATE '2025-05-01' + hop, i % 4, 20 + hop, 0,
           jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c0', 'sub', 's0', 'score', 3.0)))
    FROM generate_series(1, 24) i;
    PERFORM sift._test_f2_stage_flush('facts_base');
    PERFORM sift._test_f2_slab_flush('facts_base', p1_id, NULL);
    SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] INTO gens
    FROM sift._test_f2_parts('facts_base', p1_id, NULL);
    IF cardinality(gens) >= 2 THEN
      PERFORM done FROM sift._test_f2_compact('facts_base', p1_id, NULL, gens);
    END IF;
  END LOOP;
END $$;
SQL
) || bail "multi-hop compaction setup failed: $out"

# Immediate crash-restart of primary before derived maintain replays the >2 compaction hops.
pg_ctl -D "$(dir "$p")/data" -m immediate stop >/dev/null 2>&1
out=$(node_start "$p" 2>&1)
check "T1: primary crash-restart (-m immediate) succeeds" test $? -eq 0

out=$(sql "$p" <<'SQL' 2>&1
SET client_min_messages = warning;
SET TimeZone = 'UTC';
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.agg_force = on;
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT busy FROM sift.maintain('facts_lookup_pa') \g /dev/null
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SELECT
  NOT EXISTS (SELECT FROM sift.check('facts_base', true))
  AND NOT EXISTS (SELECT FROM sift.check('facts_pa', true))
  AND NOT EXISTS (SELECT FROM sift.check('facts_lookup_pa', true))
  AND NOT EXISTS (SELECT FROM sift.check('facts_scope', true))
  AND public.except_all_parity(
    'SELECT entity_id, date_trunc(''month'', event_day::timestamp), count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val) FROM facts GROUP BY 1, 2 ORDER BY 1, 2'
  )
  AND public.except_all_parity(
    'SELECT kind, count(*), sum(val), min(val), max(val) FROM facts WHERE member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1) GROUP BY kind ORDER BY kind'
  );
SQL
)
check "T1: post-crash multi-hop maintain clean & exact EXCEPT ALL parity" test "$out" == "t"

# ============================================================================
# T2: Standby WAL replay (PTAL v2, CDDIR v2, DV v2, SEC_TRANSFORM_EVENT,
#     ScopeRootV3, DerivedRootV3 atomic publication)
# ============================================================================
# F23_GATE: once Phase 0 + Phase 1 land, this workload exercises atomic WAL
# publication & standby replay of PTAL v2, CDDIR v2, DV v2, SEC_TRANSFORM_EVENT,
# ScopeRootV3, and DerivedRootV3 simultaneously.
out=$(sql "$p" <<'SQL' 2>&1
SET client_min_messages = warning;
SET TimeZone = 'UTC';
SET sift.test_limits = 'f2_granule_rows=128';

-- Column delta UPDATE (CDDIR v2) + DELETE + VACUUM (DV v2) + lookup edit.
UPDATE facts SET val = val + 17 WHERE id IN (5, 520, 1030, 1540);
DELETE FROM facts WHERE id IN (10, 525, 1035, 1545);
UPDATE dim_entities SET etype = 't2' WHERE entity_id = 1;
UPDATE dim_mappings SET mapped_cat = 'mc_standby' WHERE id = 200;
VACUUM facts;
SELECT busy FROM sift.maintain('facts_base') \g /dev/null
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT busy FROM sift.maintain('facts_lookup_pa') \g /dev/null
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

-- Unflushed L0 slab inserts + hot href promotion (PTAL v2) readable on standby without WAL writes.
INSERT INTO facts (id, member_id, entity_id, event_day, kind, val, extra, doc)
SELECT 6000 + i, i % 32, 1, DATE '2025-07-01' + (i % 10), i % 4, 80 + i, 0,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c0', 'sub', 's0', 'score', 4.5)))
FROM generate_series(1, 20) i;
SELECT sift._test_f2_l0_hot_promote('facts_base', true) \g /dev/null
SQL
) || bail "T2 primary WAL workload failed: $out"

check "T2: standby catches up after cross-track WAL workload" catchup "$p" "$s"
agree "T2: standby replay (L0/PTAL, col_delta/CDDIR, DV, preagg, lookup, scope)"

# ============================================================================
# T3: Bounded multi-partition storage/BPR & structural integrity check
# ============================================================================
out=$(sql "$p" <<'SQL' 2>&1
SET client_min_messages = warning;
SET TimeZone = 'UTC';
SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
VACUUM facts;
SELECT busy FROM sift.maintain('facts_base') \g /dev/null
SELECT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT busy FROM sift.maintain('facts_lookup_pa') \g /dev/null
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SQL
) || bail "T3 maintenance failed: $out"
check "T3: standby releases retired blocks before reclaim" horizon_past "$p" "$s"
out=$(sql "$p" <<'SQL' 2>&1
SET client_min_messages = warning;
SET sift.standby_conflicts = off;
SELECT sift._test_f2_reclaim('facts_base') \g /dev/null
SELECT sift._test_f2_tail_shrink('facts_base') \g /dev/null
SELECT sift._test_f2_reclaim('facts_scope') \g /dev/null
SELECT sift._test_f2_tail_shrink('facts_scope') \g /dev/null

-- F23_GATE: tighten multi-partition base/scope BPR ceilings once Format 2.3 lands.
SELECT format('base_bpr=%s|scope_bpr=%s|pa_bpr=%s|chk=%s',
  (pg_relation_size('facts_base')::numeric / greatest((SELECT count(*) FROM facts), 1)) <= 512.0,
  (pg_relation_size('facts_scope')::numeric / greatest((SELECT count(*) FROM facts), 1)) <= 512.0,
  (pg_relation_size('facts_pa')::numeric / greatest((SELECT count(*) FROM facts), 1)) <= 512.0,
  (NOT EXISTS (SELECT FROM sift.check('facts_base', true))
   AND NOT EXISTS (SELECT FROM sift.check('facts_scope', true))
   AND NOT EXISTS (SELECT FROM sift.check('facts_pa', true))
   AND NOT EXISTS (SELECT FROM sift.check('facts_lookup_pa', true)))
);
SQL
)
check "T3: bounded multi-partition storage/BPR & sift.check clean" test "$out" == "base_bpr=t|scope_bpr=t|pa_bpr=t|chk=t"

check "T3: standby catches up after reclaim/shrink" catchup "$p" "$s"
agree "T3: post-churn standby parity"
check "no WAL write errors in standby log" test "$(grep -c 'cannot make new WAL entries' "$(dir "$s")/postgres.log")" -eq 0

finish
