\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET maintenance_work_mem = '1MB';
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE links (member int, grp int, PRIMARY KEY (grp, member));
INSERT INTO links SELECT i, 1 FROM generate_series(1, 32768) i;
CREATE TABLE facts (id int, member int, day date, amount int);
INSERT INTO facts SELECT i, i, date '2020-01-01' + i % 64, i % 101 FROM generate_series(1, 8192) i;
VACUUM FREEZE ANALYZE facts;
CREATE INDEX fact_scope ON facts USING sift_col (id, member, day, amount)
    WITH (scope = 'grp: member -> links(member, grp)', track_changes = 'ctid');
DELETE FROM links WHERE member = 1;
SET sift.agg_force = on;
SELECT backend_visits AS pages FROM sift._test_phases()
WHERE phase_id = 'scope.pair.probe' AND resource_id = 'f2s_pair_pages.visits' \gset
CREATE TEMP VIEW totals AS SELECT count(*), sum(amount) FROM facts JOIN links USING (member) WHERE grp = 1;
DO $$ BEGIN PERFORM sift._test_mem_highwater(true); END $$;
CREATE TEMP TABLE indexed AS TABLE totals;
SELECT 'resident', peak BETWEEN 1 AND 131072 FROM sift._test_mem_highwater() WHERE scope = 'scope pair map';
SELECT 'paged', backend_visits > :pages FROM sift._test_phases()
WHERE phase_id = 'scope.pair.probe' AND resource_id = 'f2s_pair_pages.visits';
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SELECT 'scope', NOT EXISTS (TABLE indexed EXCEPT ALL TABLE totals),
       NOT EXISTS (TABLE totals EXCEPT ALL TABLE indexed);
DROP VIEW totals;
DROP TABLE indexed, links CASCADE;
RESET sift.enable_agg;
RESET sift.enable_col_scan;
CREATE TABLE memberships (team int, member int, PRIMARY KEY (team, member));
CREATE TABLE access_keys (member int, team int, grp int, UNIQUE (member, grp), UNIQUE (team, grp));
INSERT INTO memberships VALUES (1, 1), (1, 2), (3, 3), (4, 4);
INSERT INTO access_keys SELECT NULL, 1, i FROM generate_series(1, 4096) i;
INSERT INTO access_keys VALUES (NULL, 2, 1), (NULL, 4, 1), (1, NULL, 1);
CREATE INDEX by_team ON facts USING sift_col (id, member, day, amount)
    WITH (scope = 'grp: member -> access_keys(member, grp) | access_keys(team, grp) via memberships(team, member)');
SELECT 'two hop', count(*) = 4096, sum(rows) = 8193 FROM sift._test_f2_scope_keys('by_team', 0, NULL);
SELECT 'groups', count(*) = 4, bool_and(backend_visits > 0) FILTER (WHERE resource_id <> 'probe_via.visits')
FROM sift._test_phases() WHERE phase_id = 'scope.pair.join' AND unit = 'count'
    AND resource_id IN ('next_group.visits', 'emit_keys.visits', 'join_via.visits', 'probe_via.visits');
DROP INDEX by_team;
DROP TABLE access_keys, memberships;
CREATE TABLE items (id int, payload text) WITH (fillfactor = 10);
CREATE UNIQUE INDEX items_key ON items USING sift_col (id) WITH (key_order = 'id');
DO $$ BEGIN PERFORM sift._test_f2_split_many('items_key', 1, NULL, 7, 5000); END $$;
SELECT count(*) = 8 FROM sift._test_f2_partitions('items_key');
INSERT INTO items SELECT i, repeat('a', 200) FROM generate_series(1, 4096) i
UNION ALL SELECT i * 5000 + 1, 'slab' FROM generate_series(1, 7) i;
SELECT sift._test_f2_slab_flush('items_key', 1, NULL) IS NOT NULL;
SELECT sift._test_f2_plan_tail_hydrations() AS tails \gset
BEGIN;
SELECT pg_stat_get_xact_blocks_fetched('items'::regclass) AS reads \gset
INSERT INTO items VALUES (6000, 'new'), (4500, 'gap');
SELECT 'parts', backend_visits > 0 FROM sift._test_phases()
WHERE phase_id = 'col.unique.probe' AND resource_id = 'candidate_parts.visits' AND unit = 'count';
SELECT 'visits', sift._test_f2_plan_tail_hydrations() - :tails BETWEEN 1 AND 2;
SELECT 'pruned', pg_stat_get_xact_blocks_fetched('items'::regclass) - :reads < 32;
COMMIT;
DO $$
BEGIN
    INSERT INTO items VALUES (42, 'duplicate');
    RAISE EXCEPTION 'duplicate accepted';
EXCEPTION WHEN unique_violation THEN NULL;
END $$;
SELECT 'unique', count(*) = 4105 FROM items;
DROP TABLE items;
CREATE INDEX by_day ON facts USING sift_col (id, day, amount) WITH (key_order = 'id, day', time_slice = 'day', preagg = 'off');
DELETE FROM facts WHERE id % 5 = 0;
VACUUM FREEZE facts;
SELECT 'epochs', max(backend_visits) FILTER (WHERE resource_id = 'epoch_end.visits') BETWEEN 64 AND
       64 * max(backend_visits) FILTER (WHERE resource_id = 'epoch_ordered.visits')
FROM sift._test_phases() WHERE phase_id = 'col.compact.plan';
SELECT 'compact', count(*), sum(amount) FROM facts;
DROP TABLE facts;
CREATE TABLE samples (id int PRIMARY KEY, amount int) USING sift_table;
INSERT INTO samples SELECT i, i FROM generate_series(1, 512) i;
UPDATE samples SET amount = -amount WHERE id % 4 = 0;
VACUUM FREEZE samples;
SELECT 'hosts', count(*) = 4, bool_and(backend_visits > 0)
FROM sift._test_phases() WHERE phase_id = 'col.compact.hosts' AND unit = 'count'
    AND resource_id IN ('add_group_ex.visits', 'match_hosts.visits', 'plan_strays.visits', 'strays_of.visits');
SELECT 'rewrites', count(*) = 512, sum(amount) = 65280 FROM samples;
DROP TABLE samples;
DROP EXTENSION pg_sift_test, pg_sift;
