\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
SET sift.async_maintenance = off;
SET sift.enable_shared_cache = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE lk_items (item_id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE lk_rules (id int PRIMARY KEY, kind text, raw_key text, label text);
CREATE TABLE lk_events (id int PRIMARY KEY, item_id int, doc jsonb);

CREATE INDEX lk_items_j ON lk_items USING sift_col (item_id) WITH (track_changes = 'item_id');
CREATE INDEX lk_rules_j ON lk_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX lk_rules_key ON lk_rules (kind, raw_key);

INSERT INTO lk_items VALUES (1, 'alpha'), (2, 'beta');
INSERT INTO lk_rules VALUES
  (1, 'alpha', 'k1', 'north'),
  (2, 'alpha', 'k2', 'south'),
  (3, 'beta',  'k1', 'east'),
  (4, 'beta',  'k2', 'west');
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

CREATE FUNCTION pg_temp.check_parity() RETURNS bool LANGUAGE plpgsql AS $$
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
  RETURN got IS NOT DISTINCT FROM want AND coalesce(array_length(got, 1), 0) > 0;
END $$;

SELECT state, maint_failures, pg_temp.check_parity() AS parity
FROM sift.status('lk_events_preagg');

-- 1. Rebuilding the lookup journal while an older transaction holds back xmin
--    must defer cleanly (busy=true, maint_failures=0) instead of raising 55000.
SELECT dblink_connect('holder', format('dbname=%s port=%s host=%s user=%s',
  current_database(), current_setting('port'), current_setting('unix_socket_directories'), current_user)) AS connected;
SELECT dblink_exec('holder', 'BEGIN') AS holder_begin;
SELECT count(*) = 1 AS holder_has_xid FROM dblink('holder', 'SELECT txid_current()') AS t(x bigint);

REINDEX INDEX lk_rules_j;
UPDATE lk_events SET doc = jsonb_set(doc, '{entries,0,val}', '99') WHERE id = 1;
SELECT busy AS journal_horizon_busy FROM sift.maintain('lk_events_preagg');
SELECT state, maint_failures FROM sift.status('lk_events_preagg');

SELECT dblink_exec('holder', 'COMMIT') AS holder_commit;
SELECT NOT busy AS journal_recovered FROM sift.maintain('lk_events_preagg');
SELECT state, maint_failures, pg_temp.check_parity() AS parity
FROM sift.status('lk_events_preagg');

-- 2. Creating a lookup btree over a broken HOT chain while an older repeatable-read
--    transaction holds a snapshot + xid sets indcheckxmin=true; maintenance must defer cleanly.
DROP INDEX lk_rules_key;
SELECT dblink_exec('holder', 'BEGIN ISOLATION LEVEL REPEATABLE READ') AS holder_begin2;
SELECT count(*) = 1 AS holder_has_xid2 FROM dblink('holder', 'SELECT txid_current()') AS t(x bigint);

UPDATE lk_rules SET label = 'north_v2' WHERE id = 1;
CREATE INDEX lk_rules_key ON lk_rules (kind, raw_key, label);
SELECT indcheckxmin AS btree_has_checkxmin FROM pg_index WHERE indexrelid = 'lk_rules_key'::regclass;
SELECT busy AS btree_xmin_busy FROM sift.maintain('lk_events_preagg');
SELECT state, maint_failures FROM sift.status('lk_events_preagg');

SELECT dblink_exec('holder', 'COMMIT') AS holder_commit2;
SELECT dblink_disconnect('holder') AS disconnected;
SELECT NOT busy AS btree_recovered FROM sift.maintain('lk_events_preagg');
SELECT state, maint_failures, pg_temp.check_parity() AS parity
FROM sift.status('lk_events_preagg');

-- 3. Rebound and detached base with shared cache disabled: zero 55000 failures.
CREATE INDEX lk_events_col2 ON lk_events USING sift_col (id, item_id, doc)
  WITH (key_order = 'item_id, id', paths = 'doc.entries[]{key astext, val float8}', preagg = 'off');
DROP INDEX lk_events_col;
SELECT NOT busy AS rebound_ok FROM sift.maintain('lk_events_preagg');
SELECT state, maint_failures, pg_temp.check_parity() AS parity
FROM sift.status('lk_events_preagg');

BEGIN;
DELETE FROM pg_depend WHERE classid = 'pg_class'::regclass AND refclassid = 'pg_class'::regclass
  AND objid = 'lk_events_preagg'::regclass AND refobjid = 'lk_events_col2'::regclass AND deptype = 'n';
SELECT NOT busy AS detached_ok FROM sift.maintain('lk_events_preagg');
SELECT state, maint_failures FROM sift.status('lk_events_preagg');
ROLLBACK;

CREATE INDEX lk_events_col3 ON lk_events USING sift_col (id, item_id, doc)
  WITH (key_order = 'item_id, id', paths = 'doc.entries[]{key astext, val float8}', preagg = 'off');
ALTER INDEX lk_events_preagg SET (base = 'lk_events_col3');
SELECT NOT busy AS reattached_ok FROM sift.maintain('lk_events_preagg');
SELECT state, maint_failures, pg_temp.check_parity() AS parity
FROM sift.status('lk_events_preagg');

DROP TABLE lk_events, lk_rules, lk_items;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
