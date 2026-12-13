#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
plan 7
node_init lkm 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.shared_cache_kb = 0
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
statement_timeout = '30s'"
node_start lkm || bail "start failed"

sql lkm <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
CREATE TABLE lk_items (item_id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE lk_rules (id int PRIMARY KEY, kind text, raw_key text, label text);
CREATE TABLE lk_events (id int PRIMARY KEY, item_id int, doc jsonb);
INSERT INTO lk_items VALUES (1, 'alpha'), (2, 'beta');
INSERT INTO lk_rules VALUES
  (1, 'alpha', 'k1', 'north'),
  (2, 'alpha', 'k2', 'south'),
  (3, 'beta',  'k1', 'east'),
  (4, 'beta',  'k2', 'west');
CREATE INDEX lk_items_j ON lk_items USING sift_col (item_id) WITH (track_changes = 'item_id');
CREATE INDEX lk_rules_j ON lk_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX lk_rules_key ON lk_rules (kind, raw_key);
INSERT INTO lk_events
SELECT g, 1 + g % 2,
       jsonb_build_object('entries', jsonb_build_array(
         jsonb_build_object('key', 'k1', 'val', 10 + g % 5),
         jsonb_build_object('key', 'k2', 'val', 20 + g % 3)))
FROM generate_series(1, 512) g;
VACUUM (FREEZE, ANALYZE) lk_items, lk_rules, lk_events;
CREATE INDEX lk_events_col ON lk_events USING sift_col (id, item_id, doc)
  WITH (key_order = 'item_id, id', paths = 'doc.entries[]{key astext, val float8}', preagg = 'off');
CREATE INDEX lk_events_preagg ON lk_events USING sift_preagg (item_id)
  WITH (unnest = 'doc.entries', dims = 'label', measures = 'avg(val), count(val), per_fact',
        granularity = 'granule',
        list_lookup = 'item_id -> lk_items(item_id, kind) | lk_rules(kind, raw_key=key) -> (label)');
SQL

queue_state() {
	sql lkm "SELECT CASE WHEN count(*) = 0 THEN 'done' ELSE max(last_skip) END FROM sift_internal.maint_queue() WHERE relation = 'lk_events_preagg'::regclass"
}

check_parity() {
	sql lkm <<'SQL'
DO $$
DECLARE
  q text := $q$
    SELECT mi.label, round(avg(mi.val)::numeric, 6), count(*)
    FROM lk_events f
    JOIN lk_items e ON e.item_id = f.item_id
    JOIN LATERAL (
      SELECT r.label, it.val
      FROM jsonb_to_recordset(f.doc -> 'entries') AS it(key text, val float8)
      LEFT JOIN LATERAL (
        SELECT label FROM lk_rules
        WHERE lk_rules.kind = e.kind AND lk_rules.raw_key = it.key
        LIMIT 1
      ) r ON true
      WHERE it.val IS NOT NULL
    ) mi ON true
    WHERE mi.label IS NOT NULL
    GROUP BY 1 ORDER BY 1
  $q$;
  got text[];
  want text[];
BEGIN
  EXECUTE 'SELECT array_agg(t::text ORDER BY t::text) FROM (' || q || ') t' INTO got;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'SELECT array_agg(t::text ORDER BY t::text) FROM (' || q || ') t' INTO want;
  IF got IS DISTINCT FROM want OR coalesce(array_length(got, 1), 0) = 0 THEN
    RAISE EXCEPTION 'parity mismatch: got=% want=%', got, want;
  END IF;
END $$;
SELECT 'ok';
SQL
}

check "shared_cache_kb=0 initial lookup preagg matches stock PG" test "$(check_parity)" = ok

# 1. Older transaction holds xmin while lookup journal is rebuilt (trim > snap->xmin).
#    Async maintenance must defer cleanly with 0 failures instead of logging 55000.
sess_open lkm holder
sess_say holder "BEGIN; SELECT txid_current() IS NOT NULL AS held;"
wait_for "grep -q '^t$' '$(dir lkm)/holder.out'" 5 || bail "holder xid"

sql lkm "SET sift.async_maintenance = off" "REINDEX INDEX lk_rules_j" \
  "UPDATE lk_events SET doc = jsonb_set(doc, '{entries,0,val}', '99') WHERE id = 1" >/dev/null || bail "reindex"
sql lkm "SELECT sift._test_maint_enqueue('lk_events_preagg', 10)" >/dev/null || bail "enqueue"
wait_for '[[ $(queue_state) == lock_busy || $(sql lkm "SELECT maint_failures FROM sift.status('\''lk_events_preagg'\'')") != 0 ]]' 10 || bail "worker did not run: $(queue_state)"
fails=$(sql lkm "SELECT maint_failures FROM sift.status('lk_events_preagg')")
qst=$(queue_state)
diag "during journal horizon hold: queue=$qst failures=$fails"
check "async maintenance defers journal horizon without 55000 failures" test "$qst" = lock_busy -a "$fails" = 0

sess_close holder
wait_for '[[ $(queue_state) == done ]]' 10 || bail "worker did not drain after holder commit: $(queue_state)"
out=$(sql lkm "SELECT state || '|' || maint_failures FROM sift.status('lk_events_preagg')")
check "async maintenance catches up after holder commits" test "$out" = "ready|0"
check "post-journal-rebuild query matches stock PG" test "$(check_parity)" = ok

# 2. Older repeatable-read transaction holds snapshot + xid while lookup btree is created over a HOT chain (indcheckxmin=true).
sql lkm "SET sift.async_maintenance = off" "DROP INDEX lk_rules_key" >/dev/null || bail "drop btree"
sess_open lkm holder2
sess_say holder2 "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT txid_current() IS NOT NULL AS held2;"
wait_for "grep -q '^t$' '$(dir lkm)/holder2.out'" 5 || bail "holder2 xid"

sql lkm "SET sift.async_maintenance = off" \
  "UPDATE lk_rules SET label = 'north_v2' WHERE id = 1" \
  "CREATE INDEX lk_rules_key ON lk_rules (kind, raw_key, label)" >/dev/null || bail "create btree"
sql lkm "SELECT sift._test_maint_enqueue('lk_events_preagg', 10)" >/dev/null || bail "enqueue btree"
wait_for '[[ $(queue_state) == lock_busy || $(sql lkm "SELECT maint_failures FROM sift.status('\''lk_events_preagg'\'')") != 0 ]]' 10 || bail "worker did not run btree: $(queue_state)"
fails2=$(sql lkm "SELECT maint_failures FROM sift.status('lk_events_preagg')")
qst2=$(queue_state)
diag "during btree indcheckxmin hold: queue=$qst2 failures=$fails2"
check "async maintenance defers indcheckxmin btree with 0 failures" test "$qst2" = lock_busy -a "$fails2" = 0

sess_close holder2
wait_for '[[ $(queue_state) == done ]]' 10 || bail "worker did not drain after holder2 commit: $(queue_state)"
check "post-ric-btree query matches stock PG" test "$(check_parity)" = ok

# 3. Quarantine base -> detached with 0 failures, then rebind to second base -> ready with 0 failures.
sql lkm "SET sift.async_maintenance = off" \
  "CREATE INDEX lk_events_col2 ON lk_events USING sift_col (id, item_id, doc) WITH (key_order = 'item_id, id', paths = 'doc.entries[]{key astext, val float8}', preagg = 'off')" \
  "DROP INDEX lk_events_col" >/dev/null || bail "rebind"
sql lkm "SELECT sift._test_maint_enqueue('lk_events_preagg', 10)" >/dev/null || bail "enqueue rebind"
wait_for '[[ $(queue_state) == done ]]' 10 || bail "worker did not drain after rebind: $(queue_state)"
out=$(sql lkm "SELECT state || '|' || maint_failures FROM sift.status('lk_events_preagg')")
check "rebound base with shared_cache_kb=0 stays ready with 0 failures" test "$out" = "ready|0"

finish
