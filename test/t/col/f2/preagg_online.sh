#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
plan 8
node_init pa 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
statement_timeout = '30s'"
node_start pa || bail "start failed"
sql pa <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
CREATE TABLE tenants(id int PRIMARY KEY, kind text, code int NOT NULL UNIQUE);
CREATE TABLE labels(id int PRIMARY KEY, kind text, tag text, label text);
INSERT INTO tenants VALUES (1, 'a', 10);
INSERT INTO labels VALUES (1, 'a', 'x', 'first');
CREATE INDEX tenants_j ON tenants USING sift_col(id, code) WITH (track_changes = 'id');
CREATE INDEX labels_j ON labels USING sift_col(id) WITH (track_changes = 'id');
CREATE TABLE events(id int PRIMARY KEY, tenant int, doc jsonb);
INSERT INTO events SELECT i, 1, '{"items":[{"tag":"x","score":8}]}' FROM generate_series(1,1000) i;
VACUUM FREEZE ANALYZE events, tenants, labels;
CREATE INDEX events_col ON events USING sift_col(id,tenant,doc)
  WITH (paths = 'doc.items[]{tag astext, score float8}', preagg = 'off');
CREATE INDEX summary ON events USING sift_preagg(tenant)
  WITH (base = events_col, unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
        granularity = granule, list_lookup = 'tenant -> tenants(id, kind) | labels(kind, tag=tag) -> (label)');
UPDATE events SET doc = '{"items":[{"tag":"x","score":4}]}' WHERE id = 1;
SQL
sess_open pa blocker
sess_say blocker "BEGIN; LOCK labels IN ACCESS EXCLUSIVE MODE; SELECT 'locked';"
wait_for "grep -q locked '$(dir pa)/blocker.out'" 5 || bail "lookup lock"
out=$(sql pa "SELECT busy FROM sift.maintain('summary')" 2>&1)
check "lookup contention reports busy instead of failing maintenance" test "$out" = t
queue_state() {
	sql pa "SELECT CASE WHEN count(*) = 0 THEN 'done' ELSE max(last_skip) END FROM sift_internal.maint_queue() WHERE relation = 'summary'::regclass"
}
sql pa "SELECT sift._test_maint_enqueue('summary', 10)" >/dev/null || bail "enqueue refresh"
wait_for '[[ $(queue_state) == lock_busy ]]' 10 || bail "worker did not defer refresh: $(queue_state)"
sess_close blocker
wait_for '[[ $(queue_state) == done ]]' 10 || bail "worker did not drain refresh: $(queue_state)"
[[ $(sql pa "SELECT maint_failures FROM sift.status('summary')") == 0 ]] || bail "worker failed refresh"
out=$(sql pa "SELECT NOT busy FROM sift.maintain('summary')")
check "refresh succeeds after unlock" test "$out" = t
out=$(sql pa <<'SQL' 2>&1
SET sift.async_maintenance = off;
BEGIN;
DO $$
BEGIN
  BEGIN
    ALTER INDEX tenants_j RESET (track_changes);
    RAISE EXCEPTION 'journal reset was accepted';
  EXCEPTION WHEN dependent_objects_still_exist THEN
    IF SQLERRM NOT LIKE '%tenants_j%' THEN RAISE; END IF;
  END;
  BEGIN
    ALTER INDEX tenants_j SET (track_changes = 'code');
    RAISE EXCEPTION 'journal key change was accepted';
  EXCEPTION WHEN dependent_objects_still_exist THEN NULL;
  END;
  BEGIN
    ALTER INDEX labels_j SET (track_changes = 'off');
    RAISE EXCEPTION 'journal disable was accepted';
  EXCEPTION WHEN dependent_objects_still_exist THEN NULL;
  END;
  ALTER INDEX tenants_j SET (track_changes = 'id');
END $$;
COMMIT;
UPDATE events SET doc = '{"items":[{"tag":"x","score":2}]}' WHERE id = 2;
SELECT NOT busy FROM sift.maintain('summary');
SQL
)
check "a journal reset cannot strand its dependent summary" test "$out" = t
sql pa "SET sift.async_maintenance = off" "UPDATE labels SET label = 'second'" >/dev/null || bail "change mapping"
out=$(sql pa "SELECT NOT busy FROM sift.maintain('summary')")
check "valid journals allow refresh after reset attempt" test "$out" = t
sql pa <<'SQL' >/dev/null || bail "map setup"
SET sift.async_maintenance = off;
CREATE TABLE metrics(id int PRIMARY KEY, tenant int, doc jsonb);
INSERT INTO metrics SELECT i,i%8192,jsonb_build_object('a',i%9,'b',i%10,'c',i%11) FROM generate_series(1,65536)i;
VACUUM FREEZE ANALYZE metrics;
CREATE INDEX metrics_col ON metrics USING sift_col(id,tenant,doc)
  WITH (key_order='tenant', paths='doc.* float8', preagg=basic);
CREATE INDEX totals ON metrics USING sift_preagg(tenant)
  WITH (base=metrics_col, unnest='doc.*', measures='avg(value),count(distinct id),count(distinct tenant),per_fact',
        granularity=granule, populate=async, refresh=manual);
SQL
sess_open pa ddl
sess_say ddl "BEGIN; LOCK metrics IN SHARE UPDATE EXCLUSIVE MODE; SELECT 'held';"
wait_for "grep -q held '$(dir pa)/ddl.out'" 5 || bail "table lock"
out=$(sql pa "SELECT NOT busy FROM sift.maintain('totals')" "SELECT state FROM sift.status('totals')")
check "populate while another session owns the table DDL lock" test "$out" = $'t\nready'
sess_close ddl
sql pa <<'SQL' >/dev/null || bail "churn"
SET sift.async_maintenance = off;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SELECT $$SELECT m.key, count(*), sum(m.value::float8)
         FROM metrics, jsonb_each_text(doc) m GROUP BY 1$$ AS q \gset
CREATE TABLE sizes(physical bigint, payload bigint);
SELECT format('UPDATE metrics SET doc = ''{"a":3,"b":4,"c":5}'' WHERE id=%s',i*997),
       'VACUUM metrics', 'SELECT * FROM sift.maintain(''totals'')',
       'SELECT * FROM sift.maintain(''totals'')',
       'INSERT INTO sizes SELECT size_bytes,data_bytes FROM sift.status(''totals'')',
       CASE WHEN i = 1 THEN format($sql$CREATE TABLE moved AS
           SELECT pg_temp.derived_same(%L) AS parity, pg_temp.derived_uses(pg_temp.derived_plan(%L), 'totals') AS used$sql$,
           :'q', :'q') END
FROM generate_series(1,10)i \gexec
SQL
out=$(sql pa "SELECT parity, used, NOT EXISTS (SELECT FROM sift.check('totals')),
              NOT EXISTS (SELECT FROM sift.health('totals') WHERE check_name='derived_lag') FROM moved")
check "relocated groups match the heap and single-row changes catch up" test "$out" = 't|t|t|t'
out=$(sql pa "SELECT physical, payload, physical <= 2*payload + 16*current_setting('block_size')::int
              FROM sizes ORDER BY physical - 2*payload DESC LIMIT 1")
diag "physical bytes, payload bytes, within budget: $out"
check "idle summary fits two live payloads plus fixed pages" test "${out##*|}" = t
out=$(sql pa "REINDEX INDEX CONCURRENTLY summary" "SELECT state FROM sift.status('summary')")
check "concurrent rebuild leaves the lookup summary ready" test "$out" = ready
sql pa "DROP INDEX summary" "ALTER INDEX tenants_j RESET (track_changes)" >/dev/null || bail "release journal"
finish
