-- Format 2 scope summaries of a concurrent build, the refresh they wait for, and the _tid offsets of the parts. CREATE INDEX CONCURRENTLY writes the summary in its first pass as
-- SIFT_SCOPEREF_PREBUILT (no read opens it) with the pairs it read, and the validation pass compares them with the pairs and the parts of then: nothing changed stamps the summary and
-- publishes it (prebuilt=1/0/0); changes are patched in one pass (test/t/col/f2/scope_prebuilt_cic.sh). A compaction asks for a refresh only when one is due: the reads overlay a few added rows, a part the summary named
-- that is gone is refreshed at once. Every part carries SEC_TID_OFFSETS, the end of the _tid chunk of each granule, which the reads of the addresses take in one exact read.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;

CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
-- entity e (1..800) is in 1 + e % 3 of the 30 groups
INSERT INTO entity_groups SELECT e, 1 + (e * 31 + j * 13) % 30 FROM generate_series(1, 800) e, generate_series(0, 2) j WHERE j <= e % 3 ON CONFLICT DO NOTHING;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int, event_date timestamptz NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i * 7919) % 800, timestamptz '2026-01-01' + i * interval '11 minutes', i % 1000 FROM generate_series(1, 40000) i;

-- the summary of scope 0 against the join over the heap: the groups whose rows or sums differ
CREATE FUNCTION cube_diff(idx regclass) RETURNS bigint LANGUAGE sql AS
$$ SELECT count(*) FROM sift._test_f2_scope_keys(idx, 0) k
	FULL JOIN (SELECT g.group_id AS scope_key, count(*) AS rows, ARRAY[sum(f.id), sum(f.metric)]::float8[] AS sums
			   FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id GROUP BY 1) b USING (scope_key)
	WHERE k.rows IS DISTINCT FROM b.rows OR k.sums IS DISTINCT FROM b.sums $$;
CREATE FUNCTION prebuilt(idx regclass) RETURNS text LANGUAGE sql AS
$$ SELECT substring(sift._test_f2_scope_info(idx, 0) from 'prebuilt=[0-9/]+') $$;
CREATE FUNCTION refreshes(idx regclass) RETURNS text LANGUAGE sql AS
$$ SELECT substring(sift._test_f2_scope_info(idx, 0) from 'refreshes=[0-9/]+ combined=[0-9]+') $$;

-- 1. CREATE INDEX CONCURRENTLY with nothing changed between its passes: the prebuilt summary is published as it is, every cube as the join says
CREATE INDEX CONCURRENTLY facts_c ON facts USING sift_col (id, entity_id, event_date, metric) WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
SELECT prebuilt('facts_c') AS flipped_patched_rebuilt, cube_diff('facts_c') AS cube_differences, sift._test_f2_scope_current('facts_c', 0) AS current;
SELECT sift._test_f2_tid_offsets('facts_c') ~ '^parts=\d+ granules=(\d+) exact=\1$' AS build_parts_exact;

-- 2. A few added rows: VACUUM compacts what they flushed, no summary part is gone, the refresh waits and the reads overlay them
CREATE INDEX facts_s ON facts USING sift_col (id, entity_id, event_date, metric) WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
SELECT refreshes('facts_s') AS before \gset
INSERT INTO facts SELECT i, 1 + (i * 7919) % 800, timestamptz '2026-06-01' + i * interval '3 minutes', i % 1000 FROM generate_series(40001, 40400) i;
VACUUM facts;
SELECT refreshes('facts_s') = :'before' AS refresh_waits, sift._test_f2_scope_current('facts_s', 0) AS current;
SET sift.agg_force = on;
SELECT g.group_id, count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (3, 17) GROUP BY 1 ORDER BY 1;
RESET sift.agg_force;
SELECT g.group_id, count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (3, 17) GROUP BY 1 ORDER BY 1;
SELECT sift._test_f2_tid_offsets('facts_s') ~ '^parts=\d+ granules=(\d+) exact=\1$' AS flushed_parts_exact;

-- 3. Rows past what the overlay is worth: the refresh is due and VACUUM writes it
INSERT INTO facts SELECT i, 1 + (i * 7919) % 800, timestamptz '2026-07-01' + i * interval '1 minute', i % 1000 FROM generate_series(40401, 60000) i;
DELETE FROM facts WHERE id % 23 = 0;
VACUUM facts;
SELECT sift.merge('facts_s', force => true) >= 0 AS merged_replacements;
SELECT refreshes('facts_s') <> :'before' AS refreshed, cube_diff('facts_s') AS cube_differences, sift._test_f2_scope_current('facts_s', 0) AS current;
SELECT sift._test_f2_tid_offsets('facts_s') ~ '^parts=\d+ granules=(\d+) exact=\1$' AS compacted_parts_exact;
SELECT count(*) = 0 AS verifies FROM sift.check('facts_s', true, 50);


-- 4. The cold stream of a summary is packed on the threads of the backend (pack_par.c): the same summary packed by one thread and by seven is the same bytes, and reads the same cubes.
CREATE TABLE wide_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id));
INSERT INTO wide_groups SELECT e, 1 + e % 4000 FROM generate_series(1, 40000) e;
CREATE TABLE wide_facts (id int PRIMARY KEY, entity_id int, event_date timestamptz NOT NULL, metric int NOT NULL) WITH (parallel_workers = 0, autovacuum_enabled = false);
-- why: 120000 facts over 4000 groups make a summary of about 40 MB raw, so that each cold chunk holds several 64 KB sub-chunks for the threads to share
INSERT INTO wide_facts SELECT i, 1 + (i::int8 * 7919) % 40000, timestamptz '2020-01-01' + i * interval '9 minutes', i % 1000 FROM generate_series(1, 120000) i;
SET max_parallel_maintenance_workers = 0;
CREATE INDEX wide_one ON wide_facts USING sift_col (id, entity_id, event_date, metric) WITH (scope = 'group_id: entity_id -> wide_groups(entity_id, group_id)', track_changes = 'ctid');
SET max_parallel_maintenance_workers = 6;
CREATE INDEX wide_seven ON wide_facts USING sift_col (id, entity_id, event_date, metric) WITH (scope = 'group_id: entity_id -> wide_groups(entity_id, group_id)', track_changes = 'ctid');
RESET max_parallel_maintenance_workers;
-- why: the chunks, not the whole section: its header holds the snapshot stamps of each build, and so packs to a length of its own
SELECT substring(sift._test_f2_scope_info('wide_one', 0) from 'chunks_packed=[0-9]+') = substring(sift._test_f2_scope_info('wide_seven', 0) from 'chunks_packed=[0-9]+') AS same_packed_bytes,
       substring(sift._test_f2_scope_info('wide_one', 0) from 'bytes=[0-9]+') = substring(sift._test_f2_scope_info('wide_seven', 0) from 'bytes=[0-9]+') AS same_raw_bytes,
       (SELECT array_agg(k ORDER BY scope_key) FROM sift._test_f2_scope_keys('wide_one', 0) k) = (SELECT array_agg(k ORDER BY scope_key) FROM sift._test_f2_scope_keys('wide_seven', 0) k) AS same_cubes;

DROP TABLE facts, entity_groups, wide_facts, wide_groups;
DROP FUNCTION cube_diff(regclass), prebuilt(regclass), refreshes(regclass);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
