-- Format 2 scope summaries built by the participants of a parallel build and written with the parts. With max_parallel_maintenance_workers the participants claim
-- runs of parts, summarize them with builders of their own and the leader joins the objects (col/f2/cube/merge.c); the inference of the map measures runs on them
-- too. A staged CREATE INDEX summarizes each part as soon as it wrote it and joins those objects once the parts are in the manifest: no part is read again
-- (reread_granules stays), and the summary reads as one built after the parts, serial or parallel (sift._test_f2_scope_digest: rows, cubes of every month,
-- year and day, rings, the granules of each month, route, pairs and per-entity months).
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
-- small tables that still split into several key ranges in a parallel build
SET sift.test_limits = 'par_range_granules=1';
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
SET min_parallel_table_scan_size = 0;

CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups SELECT e, 1 + (e * 31 + j * 13) % 30 FROM generate_series(1, 3000) e, generate_series(0, 2) j WHERE j <= e % 3 ON CONFLICT DO NOTHING;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int, event_date timestamptz NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false, parallel_workers = 2);
-- 200000 rows: past three quarters of a 4 MB maintenance_work_mem, the build stages them in key ranges and writes several parts
INSERT INTO facts SELECT i, 1 + (i::int8 * 7919 % 3000)::int, timestamptz '2025-01-01' + i * interval '2 minutes', i % 1000 FROM generate_series(1, 200000) i;
VACUUM ANALYZE facts, entity_groups;

-- the summary of scope 0 against the join over the heap: the groups whose rows or sums differ (id is a key of the order, metric the measure)
CREATE FUNCTION cube_diff(idx regclass) RETURNS bigint LANGUAGE sql AS
$$ SELECT count(*) FROM sift._test_f2_scope_keys(idx, 0) k
	FULL JOIN (SELECT g.group_id AS scope_key, count(*) AS rows, ARRAY[sum(f.metric)]::float8[] AS sums
			   FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id GROUP BY 1) b USING (scope_key)
	WHERE k.rows IS DISTINCT FROM b.rows OR k.sums IS DISTINCT FROM b.sums $$;
CREATE FUNCTION info(idx regclass, what text) RETURNS bigint LANGUAGE sql AS
$$ SELECT (regexp_match(sift._test_f2_scope_info(idx, 0), what || '=([0-9]+)'))[1]::bigint $$;
CREATE FUNCTION newest(idx regclass) RETURNS text LANGUAGE sql AS
$$ SELECT md5(string_agg(k || ':' || sift._test_f2_scope_latest(idx, 0, k, 64)::text, ',' ORDER BY k)) FROM generate_series(1, 30) k $$;

-- 1. The merge of the objects of several builders against the serial build, in the backend: participants over runs of parts, and one object a part
SELECT sift._test_scope_summary('merge', 42) LIKE '%failures=0' AS merge_like_serial;

-- 2. A staged CREATE INDEX: every part summarized as it was written, no part read again, the summary as the join says
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_s ON facts USING sift_col (id, entity_id, event_date, metric) WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
SELECT info('facts_s', 'parts') >= 2 AS several_parts, info('facts_s', 'fused') AS fused, info('facts_s', 'reread_granules') AS reread_granules,
	cube_diff('facts_s') AS cube_differences, (SELECT count(*) FROM sift.check('facts_s')) AS problems;
SELECT sift._test_f2_scope_digest('facts_s', 0) AS fused_digest, newest('facts_s') AS fused_newest \gset

-- 3. The same parts summarized again after them: alone, then by the participants of a parallel build; the same summary, the parts read once each time
SELECT sift._test_f2_scope_rebuild('facts_s') AS serial_workers;
SELECT sift._test_f2_scope_digest('facts_s', 0) = :'fused_digest' AS serial_like_fused, newest('facts_s') = :'fused_newest' AS serial_rings,
	info('facts_s', 'reread_granules') = info('facts_s', 'granules') AS serial_read_once;
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '64MB';
SELECT sift._test_f2_scope_rebuild('facts_s') > 0 AS parallel_workers;
SELECT sift._test_f2_scope_digest('facts_s', 0) = :'fused_digest' AS parallel_like_fused, newest('facts_s') = :'fused_newest' AS parallel_rings,
	info('facts_s', 'parallel') AS parallel_builds, cube_diff('facts_s') AS cube_differences, (SELECT count(*) FROM sift.check('facts_s')) AS problems;
SET sift.agg_force = on;
SELECT g.group_id, count(*), sum(f.metric), max(f.event_date) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (4, 19) GROUP BY 1 ORDER BY 1;
RESET sift.agg_force;
SELECT info('facts_s', 'reread_granules') AS reread \gset
DROP INDEX facts_s;

-- 4. A parallel staged CREATE INDEX: the participants summarize the parts they write, the leader joins them
SET maintenance_work_mem = '4MB';
CREATE INDEX facts_p ON facts USING sift_col (id, entity_id, event_date, metric) WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
SELECT (SELECT workers_launched > 0 FROM sift._test_build_stats()) AS build_workers, info('facts_p', 'fused') AS fused, info('facts_p', 'reread_granules') = :reread AS no_reread,
	cube_diff('facts_p') AS cube_differences, (SELECT count(*) FROM sift.check('facts_p')) AS problems;
SELECT sift._test_f2_scope_digest('facts_p', 0) AS fused_digest \gset
SET maintenance_work_mem = '64MB';
SELECT sift._test_f2_scope_rebuild('facts_p') > 0 AS parallel_workers;
SELECT sift._test_f2_scope_digest('facts_p', 0) = :'fused_digest' AS parallel_like_fused;
SELECT info('facts_p', 'reread_granules') AS reread \gset
DROP INDEX facts_p;

-- 5. CREATE INDEX CONCURRENTLY: the first pass writes the summary with its parts as prebuilt, the validation finds nothing changed and publishes it
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX CONCURRENTLY facts_c ON facts USING sift_col (id, entity_id, event_date, metric) WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
SELECT info('facts_c', 'fused') AS fused, info('facts_c', 'reread_granules') = :reread AS no_reread, substring(sift._test_f2_scope_info('facts_c', 0) from 'prebuilt=[0-9/]+') AS flipped_patched_rebuilt,
	sift._test_f2_scope_current('facts_c', 0) AS current, cube_diff('facts_c') AS cube_differences, (SELECT count(*) FROM sift.check('facts_c')) AS problems;
DROP INDEX facts_c;

-- 6. Map measures are inferred from the first phase: the build summarizes the parts with them as it writes them; a build after the parts counts the keys of the parts,
-- alone or by the participants that claim them, and picks the same
CREATE TABLE grp (item_id int, grp_id int, PRIMARY KEY (item_id, grp_id));
INSERT INTO grp SELECT i, 1 + i % 4 FROM generate_series(1, 400) i;
CREATE TABLE fact (id int PRIMARY KEY, item_id int, ts date, score int, meta jsonb) WITH (autovacuum_enabled = false);
INSERT INTO fact SELECT i, 1 + (i * 7) % 400, DATE '2025-01-01' + i % 300, i % 50, jsonb_build_object('k1', i % 25 + 0.5, 'm' || lpad((i % 16)::text, 2, '0'), i % 13 + 0.5) ||
	-- 60000 documents: a staged build of several parts, whose map keys the participants count
	CASE WHEN i % 3 <> 0 THEN jsonb_build_object('k2', i % 15 + 0.5) ELSE '{}'::jsonb END FROM generate_series(1, 60000) i;
VACUUM ANALYZE fact, grp;
SET max_parallel_maintenance_workers = 0;
CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, score, meta)
	WITH (key_order = 'item_id, id', paths = 'meta.* float8', scope = 'grp_id: item_id -> grp(item_id, grp_id)');
SELECT info('fact_scope', 'declined') AS declined, info('fact_scope', 'reread_granules') = :reread AS maps_from_first_phase, (SELECT count(*) FROM sift.check('fact_scope')) AS problems;
SET sift.agg_force = on;
SELECT grp_id, sum((meta->>'k1')::float8), count((meta->>'k2')::float8), sum(score) FROM fact JOIN grp USING (item_id) WHERE grp_id = 2 GROUP BY 1;
RESET sift.agg_force;
SELECT sift._test_f2_scope_rebuild('fact_scope') IS NOT NULL AS rebuilt;
SELECT sift._test_f2_scope_digest('fact_scope', 0) AS map_digest \gset
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '64MB';
SELECT sift._test_f2_scope_rebuild('fact_scope') > 0 AS parallel_workers;
SELECT sift._test_f2_scope_digest('fact_scope', 0) = :'map_digest' AS parallel_maps_like_serial, (SELECT count(*) FROM sift.check('fact_scope')) AS problems;
SET sift.agg_force = on;
SELECT grp_id, sum((meta->>'k1')::float8), count((meta->>'k2')::float8), sum(score) FROM fact JOIN grp USING (item_id) WHERE grp_id = 2 GROUP BY 1;
RESET sift.agg_force;
DROP TABLE facts, entity_groups, fact, grp;
DROP FUNCTION cube_diff(regclass), info(regclass, text), newest(regclass);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
