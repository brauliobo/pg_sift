-- The union semi-probe reads the member set of its scope key once and keeps it for
-- later statements while the journals of the scope vouch for it, instead of
-- descending the pair indexes for every outer row. Every answer must match Sift off
-- under commits, rollbacks, open writers, old snapshots, TRUNCATE and VACUUM.
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
CREATE EXTENSION dblink;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE SCHEMA union_member_set;
SET search_path TO union_member_set, public;

CREATE TABLE ents (id int PRIMARY KEY, tag text NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE links_a (id serial PRIMARY KEY, sub_id int NOT NULL, ent_id int, grp_id int, deleted_at timestamp)
  WITH (autovacuum_enabled = false);
CREATE TABLE links_b (id serial PRIMARY KEY, grp_id int NOT NULL, ent_id int NOT NULL, deleted_at timestamp)
  WITH (autovacuum_enabled = false);
INSERT INTO ents SELECT e, 'tag_' || e FROM generate_series(1, 2000) e;
-- key 1: direct members and groups; key 2: direct members only
INSERT INTO links_a (sub_id, ent_id) SELECT k, k + 2 * g FROM generate_series(1, 20) k, generate_series(1, 60) g;
INSERT INTO links_a (sub_id, grp_id) SELECT k, 10 * k + g FROM generate_series(1, 20) k, generate_series(1, 4) g
WHERE k <> 2;
INSERT INTO links_a (sub_id, ent_id) SELECT 2, g FROM generate_series(300, 1500) g;
INSERT INTO links_b (grp_id, ent_id) SELECT g, 1 + (g * 7 + m * 13) % 400 FROM generate_series(11, 210) g, generate_series(1, 12) m;
CREATE INDEX links_a_ent_sub ON links_a (ent_id, sub_id) WHERE deleted_at IS NULL;
CREATE INDEX links_a_grp_sub ON links_a (grp_id, sub_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX links_b_grp_ent ON links_b (grp_id, ent_id) WHERE deleted_at IS NULL;
CREATE INDEX links_b_ent_grp ON links_b (ent_id, grp_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (id bigint PRIMARY KEY, ent_id int NOT NULL, d date NOT NULL, val int NOT NULL)
  WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + i % 2000, date '2025-01-01' + (i % 90)::int, (i % 10)::int FROM generate_series(1, 20000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, ent_id, d, val) WITH (key_order = 'ent_id, d', preagg = off);
CREATE INDEX facts_scope ON facts USING sift_scope (ent_id, d)
  WITH (base = facts_col, refresh = 'manual',
        pairs = 'links_a(ent_id, sub_id) using links_a_ent_sub | links_a(grp_id, sub_id) using links_a_grp_sub via links_b(grp_id, ent_id) using links_b_grp_ent');
VACUUM (ANALYZE) ents, links_a, links_b, facts;

CREATE FUNCTION members_query(key int, outer_rows text DEFAULT 'e.id <= 200') RETURNS text LANGUAGE sql IMMUTABLE AS $f$
  SELECT format($q$
    SELECT e.id FROM union_member_set.ents e
    WHERE %2$s AND e.id IN (
      SELECT ent_id FROM union_member_set.links_a WHERE sub_id = %1$s AND ent_id IS NOT NULL AND deleted_at IS NULL
      UNION
      SELECT b.ent_id FROM union_member_set.links_a a JOIN union_member_set.links_b b ON b.grp_id = a.grp_id AND b.deleted_at IS NULL
      WHERE a.sub_id = %1$s AND a.deleted_at IS NULL)
  $q$, key, outer_rows)
$f$;

-- The probe node of the plan, and the shared blocks it read itself
CREATE FUNCTION probe_blocks(key int, outer_rows text DEFAULT 'e.id <= 200') RETURNS int LANGUAGE plpgsql AS $f$
DECLARE
  plan json;
  node jsonb;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || union_member_set.members_query(key, outer_rows) INTO plan;
  node := jsonb_path_query_first(plan::jsonb, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Union Semi-Probe")');
  IF node IS NULL THEN
    RAISE EXCEPTION 'no union semi-probe in %', plan;
  END IF;
  RETURN (node ->> 'Shared Hit Blocks')::int + (node ->> 'Shared Read Blocks')::int
       - (node #>> '{Plans,0,Shared Hit Blocks}')::int - (node #>> '{Plans,0,Shared Read Blocks}')::int;
END $f$;

CREATE FUNCTION answer(key int, sift bool) RETURNS int[] LANGUAGE plpgsql AS $f$
DECLARE
  ids int[];
BEGIN
  PERFORM set_config('sift.enable_agg', sift::text, true), set_config('sift.enable_scan', sift::text, true);
  EXECUTE 'SELECT array_agg(id ORDER BY id) FROM (' || union_member_set.members_query(key) || ') m' INTO ids;
  PERFORM set_config('sift.enable_agg', 'on', true), set_config('sift.enable_scan', 'on', true);
  RETURN ids;
END $f$;

-- The number of members, or an error when Sift on and off disagree
CREATE FUNCTION members(key int DEFAULT 1) RETURNS int LANGUAGE plpgsql AS $f$
DECLARE
  got int[] := union_member_set.answer(key, true);
  want int[] := union_member_set.answer(key, false);
BEGIN
  IF got IS DISTINCT FROM want THEN
    RAISE EXCEPTION 'key %: sift % <> postgres %', key, got, want;
  END IF;
  RETURN cardinality(got);
END $f$;

SELECT members(1) > 40 AS two_hop, members(2) > 40 AS pair_only;

\c
SET search_path TO union_member_set, public;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
-- A new backend loads the set (RUN1); the next statement finds it (RUN2)
SELECT probe_blocks(1) < 200 AS two_hop_run1;
SELECT probe_blocks(1) < 30 AS two_hop_run2;
SELECT probe_blocks(2) < 100 AS pair_run1;
SELECT probe_blocks(2) < 30 AS pair_run2;

-- Far more outer rows than the plan expects: probes first, then the set is read
\c
SET search_path TO union_member_set, public;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
\set few 'e.id <= 200 AND abs(e.id) > 0 AND abs(e.id + 1) > 0 AND abs(e.id + 2) > 0 AND abs(e.id + 3) > 0'
SELECT probe_blocks(1, :'few') < 250 AS underestimated_run1;
SELECT probe_blocks(1, :'few') < 30 AS underestimated_run2;

-- Committed changes of the direct arm, the joined arm and the via rows
SELECT members() AS start;
INSERT INTO links_a (sub_id, ent_id) VALUES (1, 4);
SELECT members() AS direct_added;
UPDATE links_a SET deleted_at = now() WHERE sub_id = 1 AND ent_id = 4;
SELECT members() AS direct_removed;
INSERT INTO links_b (grp_id, ent_id) VALUES (11, 6);
SELECT members() AS via_added;
UPDATE links_b SET deleted_at = now() WHERE grp_id = 11 AND ent_id = 6;
SELECT members() AS via_removed;
INSERT INTO links_a (sub_id, grp_id) VALUES (1, 40);
SELECT members() AS group_added;
UPDATE links_a SET deleted_at = now() WHERE sub_id = 1 AND grp_id = 40;
SELECT members() AS group_removed;
UPDATE links_a SET sub_id = 2 WHERE sub_id = 1 AND ent_id = 3;
SELECT members() AS moved_from, members(2) AS moved_to;

-- Own uncommitted changes are read, and leave with their transaction
BEGIN;
INSERT INTO links_a (sub_id, ent_id) VALUES (1, 4);
SELECT members() AS own_insert;
SAVEPOINT s;
INSERT INTO links_b (grp_id, ent_id) VALUES (11, 6);
SELECT members() AS own_savepoint;
ROLLBACK TO s;
SELECT members() AS savepoint_undone;
ROLLBACK;
SELECT members() AS rolled_back;

-- A set first loaded by a transaction that wrote is not kept past its rollback
\c
SET search_path TO union_member_set, public;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
BEGIN;
INSERT INTO links_a (sub_id, ent_id) VALUES (1, 4), (1, 8);
SELECT members() AS loaded_in_writer;
ROLLBACK;
SELECT members() AS after_writer_rollback;

-- A concurrent writer is unseen until it commits
CREATE FUNCTION writer_open() RETURNS void LANGUAGE sql AS $f$
  SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
    current_database(), current_user, current_setting('port'), current_setting('unix_socket_directories')));
$f$;
SELECT writer_open() \g /dev/null
SELECT dblink_exec('writer', 'BEGIN') \g /dev/null
SELECT dblink_exec('writer', 'INSERT INTO union_member_set.links_a (sub_id, ent_id) VALUES (1, 4)') \g /dev/null
SELECT members() AS writer_open;
SELECT dblink_exec('writer', 'COMMIT') \g /dev/null
SELECT members() AS writer_committed;

-- An old snapshot reads its own members, from a set loaded before or after it
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT members() AS snapshot_before;
SELECT dblink_exec('writer', 'UPDATE union_member_set.links_a SET deleted_at = now() WHERE sub_id = 1 AND ent_id = 4') \g /dev/null
SELECT members() AS snapshot_after;
COMMIT;
SELECT members() AS new_snapshot;

\c
SET search_path TO union_member_set, public;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SELECT writer_open() \g /dev/null
CREATE TEMP TABLE old_members AS SELECT answer(1, false) AS ids;
BEGIN;
DECLARE old CURSOR FOR
  SELECT e.id FROM union_member_set.ents e
  WHERE e.id <= 200 AND e.id IN (
    SELECT ent_id FROM union_member_set.links_a WHERE sub_id = 1 AND ent_id IS NOT NULL AND deleted_at IS NULL
    UNION
    SELECT b.ent_id FROM union_member_set.links_a a JOIN union_member_set.links_b b ON b.grp_id = a.grp_id AND b.deleted_at IS NULL
    WHERE a.sub_id = 1 AND a.deleted_at IS NULL);
SELECT dblink_exec('writer', 'UPDATE union_member_set.links_a SET deleted_at = now() WHERE sub_id = 1 AND grp_id = 11') \g /dev/null
SELECT dblink_exec('writer', 'INSERT INTO union_member_set.links_a (sub_id, ent_id) VALUES (1, 10)') \g /dev/null
SELECT members() AS newer_set;
CREATE TEMP TABLE cursor_members (id int);
DO $$
DECLARE
  c refcursor := 'old';
  v int;
BEGIN
  LOOP
    FETCH c INTO v;
    EXIT WHEN NOT FOUND;
    INSERT INTO cursor_members VALUES (v);
  END LOOP;
END $$;
SELECT (SELECT array_agg(id ORDER BY id) FROM cursor_members) = ids AS old_cursor_reads_its_snapshot FROM old_members;
COMMIT;
SELECT dblink_disconnect('writer') \g /dev/null

-- Many changes of the key load the set again
INSERT INTO links_a (sub_id, ent_id) SELECT 1, e FROM generate_series(1, 200, 2) e;
SELECT members() AS bulk_added;
SELECT probe_blocks(1) < 200 AS bulk_run1;
SELECT probe_blocks(1) < 200 AS bulk_run2;

-- TRUNCATE, VACUUM, an evicted cache, a budget too small to load, and SERIALIZABLE
TRUNCATE links_b;
SELECT members() AS truncated;
INSERT INTO links_b (grp_id, ent_id) SELECT g, 1 + (g * 37) % 200 FROM generate_series(11, 40) g;
SELECT members() AS refilled;
VACUUM links_a, links_b;
SELECT members() AS vacuumed;
SELECT sift._test_cache_stress(true);
SELECT members() AS stressed, members(2) AS stressed_pair;
SELECT sift._test_cache_stress(false);
SET sift.backend_cache_kb = 0;
SELECT members() AS no_budget;
RESET sift.backend_cache_kb;
BEGIN ISOLATION LEVEL SERIALIZABLE;
SELECT members() AS serializable;
COMMIT;

RESET search_path;
DROP SCHEMA union_member_set CASCADE;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
