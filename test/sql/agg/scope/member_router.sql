-- entity_id IN (..) and = ANY (..) on the member column of a scope, without the pairs table: the scan reads only the granules the summary names for the keys of the members (and, for a
-- member of no key, those whose member zone holds it), past the 256 probes of a bloom filter. The facts are clustered by a bucket, so the member zones of every granule span the members and
-- prune nothing: the unscoped twin index reads every granule. Duplicates, NULLs, unknown ids, rows of slabs, deleted and updated rows give what the heap gives.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET sift.test_limits = 'f2_granule_rows=1024';
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_groups_key ON entity_groups (group_id, entity_id);
INSERT INTO entity_groups SELECT e, e % 10 FROM generate_series(1, 2000) e;
CREATE TABLE facts (id bigserial, entity_id int, bucket int, event_date date, metric int) WITH (autovacuum_enabled = false);
INSERT INTO facts (entity_id, bucket, event_date, metric)
SELECT e, e % 10, date '2024-01-01' + i % 700, i % 17
FROM (SELECT i, 1 + (i * 7919) % 2000 AS e FROM generate_series(1, 60000) i) s; -- 59 granules in 10 buckets: a group of members is in a tenth of them
-- an entity of no group: only the zones of its granules route it
INSERT INTO facts (entity_id, bucket, event_date, metric) SELECT 5000, 0, date '2024-06-01', 3 FROM generate_series(1, 50);
CREATE TABLE facts_plain AS SELECT * FROM facts;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, bucket, event_date, metric)
WITH (key_order = 'bucket, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id) using entity_groups_key');
CREATE INDEX facts_plain_col ON facts_plain USING sift_col (id, entity_id, bucket, event_date, metric) WITH (key_order = 'bucket, id');
VACUUM (FREEZE, ANALYZE) facts, facts_plain, entity_groups;

-- the count and the sum of the rows of the members, the granules the scan read, and whether the heap gives the same
CREATE FUNCTION pg_temp.measure(tbl text, members text, OUT granules bigint, OUT same boolean)
LANGUAGE plpgsql AS $$
DECLARE
	query text := format('SELECT count(*), sum(metric) FROM %I WHERE entity_id = ANY (%s)', tbl, members);
	fast record;
	plain record;
BEGIN
	PERFORM sift._test_f2_scan_counters(true);
	EXECUTE query INTO fast;
	granules := (sift._test_f2_scan_counters(true))[4];
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_indexonlyscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_seqscan = on;
	EXECUTE query INTO plain;
	same := fast IS NOT DISTINCT FROM plain;
END $$;

CREATE TABLE lists (name text, members text);
INSERT INTO lists VALUES
	('eleven members of one group', $$'{3,13,23,33,43,53,63,73,83,93,103}'::int[]$$),
	('300 members, two groups', $$ARRAY(SELECT e FROM generate_series(1, 2000) e WHERE e % 10 IN (3, 7) ORDER BY e LIMIT 300)$$),
	('duplicates, NULL, unknown ids', $$'{3,3,13,NULL,13,-7,99999,2147483647}'::int[]$$),
	('a member of no group', $$'{3,13,5000}'::int[]$$),
	('no member has rows', $$'{-1,99999}'::int[]$$),
	('every group', $$ARRAY(SELECT e FROM generate_series(1, 2000, 7) e)$$);

\pset format unaligned
SELECT l.name, s.same AND p.same AS same, s.granules <= p.granules AS no_more_granules, s.granules * 3 <= p.granules AS a_third_or_less
FROM lists l, pg_temp.measure('facts', l.members) s, pg_temp.measure('facts_plain', l.members) p ORDER BY l.name;

SELECT count(*), sum(metric) FROM facts WHERE entity_id IN (3, 13, 23, 5000, NULL);

-- rows the summary does not hold yet (slabs), deleted and moved rows, a member that changed groups
INSERT INTO facts (entity_id, bucket, event_date, metric) SELECT 13, 4, date '2025-01-01', 100 FROM generate_series(1, 30);
INSERT INTO facts_plain (entity_id, bucket, event_date, metric) SELECT 13, 4, date '2025-01-01', 100 FROM generate_series(1, 30);
DELETE FROM facts WHERE entity_id = 23 AND id % 2 = 0;
DELETE FROM facts_plain WHERE entity_id = 23 AND id % 2 = 0;
UPDATE facts SET entity_id = 33 WHERE entity_id = 1234 AND id % 3 = 0;
UPDATE facts_plain SET entity_id = 33 WHERE entity_id = 1234 AND id % 3 = 0;
UPDATE entity_groups SET group_id = 9 WHERE entity_id = 43;
SELECT l.name, s.same AND p.same AS same FROM lists l, pg_temp.measure('facts', l.members) s, pg_temp.measure('facts_plain', l.members) p ORDER BY l.name;
BEGIN;
INSERT INTO facts (entity_id, bucket, event_date, metric) VALUES (53, 6, date '2025-02-01', 7);
DELETE FROM facts WHERE entity_id = 63;
SELECT same FROM pg_temp.measure('facts', $$'{53,63,73}'::int[]$$);
ROLLBACK;
VACUUM facts, facts_plain;
SELECT l.name, s.same AND p.same AS same FROM lists l, pg_temp.measure('facts', l.members) s, pg_temp.measure('facts_plain', l.members) p ORDER BY l.name;
\pset format aligned

DROP TABLE facts, facts_plain, entity_groups, lists;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
RESET sift.test_limits;
RESET max_parallel_workers_per_gather;
RESET enable_seqscan;
