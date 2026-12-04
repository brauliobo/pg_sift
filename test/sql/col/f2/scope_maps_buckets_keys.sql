-- The map measures and score bins of a scope summary: a fused build (CREATE INDEX and CREATE INDEX CONCURRENTLY over several parts) keeps the measures and bins of the map leaves the
-- summary names, for a scope of one path and one of two paths (col/f2/scope/build_fused.c); ALTER INDEX .. SET (buckets) builds the summaries again at the next VACUUM, so that a filter by
-- the new cuts reads them (col/f2/scope/refresh.c, cur.c); a scope keyed by integers keeps its journal records cut to the keys a read asks when a sibling scope is keyed by a date (cur.c).
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups SELECT e, 1 + ((e - 1) * 12) / 400 FROM generate_series(1, 400) e;
CREATE TABLE memberships (group_id int NOT NULL, entity_id int NOT NULL, PRIMARY KEY (group_id, entity_id)) WITH (autovacuum_enabled = false);
INSERT INTO memberships SELECT 1 + e % 20, e FROM generate_series(1, 400) e;
CREATE TABLE grants (id int PRIMARY KEY, org_id int NOT NULL, entity_id int, group_id int) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX grants_entity ON grants (entity_id, org_id);
CREATE UNIQUE INDEX grants_group ON grants (group_id, org_id);
INSERT INTO grants SELECT e, 1 + e % 3, e, NULL FROM generate_series(1, 30) e;
INSERT INTO grants SELECT 1000 + g, 1 + g % 3, NULL, g FROM generate_series(1, 20) g;
CREATE VIEW org_pairs AS
	SELECT g.entity_id AS member, g.org_id FROM grants g WHERE g.entity_id IS NOT NULL
	UNION
	SELECT m.entity_id, g.org_id FROM grants g JOIN memberships m ON m.group_id = g.group_id;

CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, val1 float8 NOT NULL, scores jsonb NOT NULL)
	WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO facts SELECT i, 1 + ((i * 257) % 400), timestamptz '2024-01-01' + (i % 180) * interval '1 day' + (i % 86400) * interval '1 second', ((i % 40) + 1) * 0.5,
	jsonb_build_object('q', i % 7) || CASE WHEN i % 2 = 0 THEN jsonb_build_object('r', i % 5) ELSE '{}'::jsonb END
FROM generate_series(1, 32000) i;
VACUUM (FREEZE, ANALYZE) facts, entity_groups, memberships, grants;

CREATE FUNCTION pg_temp.info(idx regclass, s int, what text) RETURNS bigint LANGUAGE sql AS $$
	SELECT (regexp_match(sift._test_f2_scope_info(idx, s), what || '=([0-9]+)'))[1]::bigint
$$;
CREATE FUNCTION pg_temp.read(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	RETURN coalesce(jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}', 'none') || '/' || coalesce(jsonb_path_query_first(p, '$.**."Summary Coverage"') #>> '{}', '-');
END $$;
CREATE FUNCTION pg_temp.same_rows(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN a IS NOT DISTINCT FROM b;
END $$;
CREATE FUNCTION pg_temp.keys_md5(idx regclass) RETURNS text LANGUAGE sql AS $$
	SELECT md5(string_agg(s || ':' || scope_key || ':' || rows || ':' || sums::text, '|' ORDER BY s, scope_key))
	FROM generate_series(0, 1) s, sift._test_f2_scope_keys(idx, s)
$$;

\set q1 'SELECT count(*), avg((f.scores->>''q'')::float8), count(*) FILTER (WHERE (f.scores->>''q'')::float8 >= 4) AS ge4, count(*) FILTER (WHERE (f.scores->>''q'')::float8 < 2) AS lt2 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5'
\set q2 'SELECT count(*), avg((f.scores->>''q'')::float8), count(*) FILTER (WHERE (f.scores->>''q'')::float8 >= 4) AS ge4, count(*) FILTER (WHERE (f.scores->>''q'')::float8 < 2) AS lt2 FROM facts f JOIN org_pairs o ON o.member = f.entity_id WHERE o.org_id = 2'

SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '4MB';
SET sift.test_limits = 'f2_granule_rows=256,rowbuf_rows=8000';

-- 1. fused CREATE INDEX: both scopes summarized with the parts, their map measures and bins read from the summary, with the keys, rows and sums of a serial build (the layout may differ:
--    the fused build decides the clustering of a scope from the first pass)
CREATE INDEX facts_maps ON facts USING sift_col (id, entity_id, event_date, val1, scores) WITH (
	key_order = 'entity_id, event_date', paths = 'scores.* float8', buckets = 'scores.*: [2, 4]',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id); org_id: entity_id -> grants(entity_id, org_id) | grants(group_id, org_id) via memberships(group_id, entity_id)',
	track_changes = 'ctid');
SELECT pg_temp.info('facts_maps', 0, 'parts') >= 2 AS multi_part, pg_temp.info('facts_maps', 0, 'fused') AS fused, pg_temp.info('facts_maps', 0, 'declined') AS declined,
	pg_temp.info('facts_maps', 0, 'reread_granules') AS reread_1, pg_temp.info('facts_maps', 1, 'reread_granules') AS reread_2;
SELECT pg_temp.read(:'q1') AS read_1, pg_temp.same_rows(:'q1') AS same_1, pg_temp.read(:'q2') AS read_2, pg_temp.same_rows(:'q2') AS same_2;
SELECT pg_temp.keys_md5('facts_maps') AS fused_keys, (SELECT max(cardinality(sums)) FROM sift._test_f2_scope_keys('facts_maps', 1)) AS measures \gset
SELECT :measures AS measures_with_maps;
SET max_parallel_maintenance_workers = 0;
SELECT sift._test_f2_scope_rebuild('facts_maps') = 0 AS serial_rebuild;
SELECT pg_temp.keys_md5('facts_maps') = :'fused_keys' AS serial_matches_fused, pg_temp.read(:'q1') AS serial_read_1, pg_temp.read(:'q2') AS serial_read_2;
DROP INDEX facts_maps;

-- 2. fused CREATE INDEX CONCURRENTLY: the same summaries once the maintenance step seals the build's word on the deletes
SET max_parallel_maintenance_workers = 2;
CREATE INDEX CONCURRENTLY facts_maps ON facts USING sift_col (id, entity_id, event_date, val1, scores) WITH (
	key_order = 'entity_id, event_date', paths = 'scores.* float8', buckets = 'scores.*: [2, 4]',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id); org_id: entity_id -> grants(entity_id, org_id) | grants(group_id, org_id) via memberships(group_id, entity_id)',
	track_changes = 'ctid');
SELECT sift._test_f2_track_seal_step('facts_maps', true, NULL) AS sealed;
SELECT pg_temp.info('facts_maps', 0, 'fused') AS cic_fused, pg_temp.info('facts_maps', 0, 'declined') AS cic_declined, pg_temp.keys_md5('facts_maps') = :'fused_keys' AS cic_matches_fused;
SELECT pg_temp.read(:'q1') AS cic_read_1, pg_temp.same_rows(:'q1') AS cic_same_1, pg_temp.read(:'q2') AS cic_read_2, pg_temp.same_rows(:'q2') AS cic_same_2;
DROP INDEX facts_maps;
RESET sift.test_limits;
RESET maintenance_work_mem;
RESET max_parallel_maintenance_workers;

-- 3. ALTER INDEX .. SET (buckets): the next VACUUM builds the summary again with the bins of the new cuts, and a filter by them reads it
CREATE INDEX facts_bins ON facts USING sift_col (id, entity_id, event_date, val1, scores) WITH (
	key_order = 'entity_id, event_date', paths = 'scores.* float8', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
\set qa 'SELECT count(*) FILTER (WHERE (f.scores->>''q'')::float8 >= 4) AS ge4, count(*) FILTER (WHERE (f.scores->>''q'')::float8 > 2 AND (f.scores->>''q'')::float8 < 4) AS mid FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5'
\set qb 'SELECT count(*) FILTER (WHERE (f.scores->>''q'')::float8 >= 5) AS ge5, count(*) FILTER (WHERE (f.scores->>''q'')::float8 < 1) AS lt1 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5'
SELECT pg_temp.read(:'qa') AS no_buckets, pg_temp.same_rows(:'qa') AS no_buckets_same;
ALTER INDEX facts_bins SET (buckets = 'scores.*: [2, 4]');
SELECT sift._test_f2_scope_current('facts_bins', 0) AS current_after_alter;
VACUUM facts;
SELECT pg_temp.read(:'qa') AS buckets_2_4, pg_temp.same_rows(:'qa') AS buckets_2_4_same;
ALTER INDEX facts_bins SET (buckets = 'scores.*: [1, 5]');
SELECT sift.col_maintain('facts_bins') IS NOT NULL AS maintained;
SELECT pg_temp.read(:'qb') AS buckets_1_5, pg_temp.same_rows(:'qb') AS buckets_1_5_same, pg_temp.read(:'qa') AS old_cuts, pg_temp.same_rows(:'qa') AS old_cuts_same;
DROP INDEX facts_bins;

-- 4. an integer key beside a date key: a read of one integer key patches no pair written to another key of its scope
CREATE TABLE day_pairs (entity_id int NOT NULL, day date NOT NULL, PRIMARY KEY (entity_id, day)) WITH (autovacuum_enabled = false);
INSERT INTO day_pairs SELECT e, date '2024-01-01' + e % 9 FROM generate_series(1, 400) e;
VACUUM (ANALYZE) day_pairs;
CREATE INDEX facts_keys ON facts USING sift_col (id, entity_id, event_date, val1) WITH (
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id); day: entity_id -> day_pairs(entity_id, day)', track_changes = 'ctid');
\set qg 'SELECT count(*), sum(f.val1) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5'
SELECT pg_temp.read(:'qg') AS before_pair, pg_temp.same_rows(:'qg') AS before_pair_same;
INSERT INTO entity_groups VALUES (1, 7);
SELECT pg_temp.read(:'qg') AS other_key_pair, pg_temp.same_rows(:'qg') AS other_key_pair_same;
INSERT INTO entity_groups VALUES (2, 5);
SELECT pg_temp.read(:'qg') AS own_key_pair, pg_temp.same_rows(:'qg') AS own_key_pair_same;
DROP INDEX facts_keys;

DROP VIEW org_pairs;
DROP TABLE facts, entity_groups, memberships, grants, day_pairs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
