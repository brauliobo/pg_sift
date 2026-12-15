-- LATERAL jsonb_each of a map joined to a dimension: a granule whose zones say every row's key is one of the dimension's unique keys is answered from the cubes
-- of the map's members, as the unnest alone is; a granule of other keys, a dimension of duplicate keys, a dimension the statement reads and rows still in the
-- slab go through the rows. Then a jsonb_path_exists test of the objects of an array next to the jsonb_each. Every query keeps the answer of the normal plan.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/base.sql

-- 64 entities of 1024 rows each, in the order of the index: a granule holds the rows of a few entities, so that a filter of the dimension keeps some granules whole
CREATE TABLE events (entity_id int NOT NULL, id int NOT NULL, payload jsonb, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO events
SELECT (i - 1) / 1024, i,
	jsonb_build_object('parts', jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 5), 'score', (i % 9)::text), jsonb_build_object('kind', 'k' || (i % 3), 'score', 'x'))),
	CASE WHEN i % 17 = 0 THEN NULL WHEN i % 19 = 0 THEN '{}'::jsonb
		ELSE jsonb_build_object('m_a', (i % 13) + 0.5, 'm_b', (i % 7) * 1.25, 'm_c', i % 5) END
FROM generate_series(1, 65536) i; -- 64 entities of 1024 rows: granules whole entities fill, so that tiers of 16 keep granules whole
CREATE INDEX events_col ON events USING sift_col (entity_id, id, payload, metrics) WITH (paths = 'metrics.* float8, payload.parts[]{kind astext, score astext}', preagg = 'cube(entity_id); rollup(metrics.*)');
VACUUM (FREEZE, ANALYZE) events;

-- one row for each entity; a tier for each run of 16 entities
CREATE TABLE tenant_entities (entity_id int NOT NULL, tier int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO tenant_entities SELECT g, g / 16 FROM generate_series(0, 63) g;
ANALYZE tenant_entities;
-- two rows for some entities
CREATE TABLE dims (entity_id int NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT g, 'l' || g % 4 FROM generate_series(0, 63) g UNION ALL SELECT g, 'extra' FROM generate_series(0, 63, 5) g;
ANALYZE dims;

CREATE FUNCTION grans(q text, OUT pushed bool, OUT answered int, OUT parity bool) LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config(s, 'off', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	pushed := jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
	answered := coalesce((SELECT sum(x::int) FROM jsonb_path_query(j, '$.**."Granules"."Answered From Stored Aggregates"') x), 0);
	parity := outcome(q, true) = outcome(q, false);
END $$;

-- 1. The unnest alone, and joined to every entity: the same granules answered from the cubes
SELECT 'alone' AS c, g.pushed, g.answered > 0 AS from_cubes, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8), min(m.value::float8), max(m.value::float8) FROM events e, LATERAL jsonb_each(e.metrics) m GROUP BY m.key') g;
SELECT 'inner_all' AS c, g.pushed, g.answered > 0 AS from_cubes, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8), min(m.value::float8), max(m.value::float8) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m GROUP BY m.key') g;

-- 2. A filter of the dimension: the granules of its entities from the cubes, a granule that also holds other entities through its rows, the rest not read
SELECT 'inner_filtered' AS c, g.pushed, g.answered > 0 AS from_cubes, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8), max(m.value::float8) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE t.tier IN (1, 2) GROUP BY m.key') g;
SELECT 'inner_scattered' AS c, g.pushed, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE t.entity_id % 3 = 0 GROUP BY m.key') g;

-- 3. A semi join of the same keys
SELECT 'semi' AS c, g.pushed, g.answered > 0 AS from_cubes, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e, LATERAL jsonb_each(e.metrics) m WHERE e.entity_id IN (SELECT entity_id FROM tenant_entities WHERE tier IN (0, 3)) GROUP BY m.key') g;

-- 4. Duplicate keys of the dimension weigh the rows they join via exact multiplicity from the cubes
SELECT 'duplicate_keys' AS c, g.pushed, g.answered > 0 AS from_cubes, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN dims d ON d.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m GROUP BY m.key') g;

-- 5. A unique dimension supplies the group key through the fact key stored in the cube.
SELECT 'dim_group' AS c, g.pushed, g.answered > 0 AS from_cubes, g.parity
FROM grans('SELECT t.tier, m.key, count(*), sum(m.value::float8) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m GROUP BY t.tier, m.key') g;

-- 6. jsonb_path_exists over the objects of an array next to the jsonb_each of a map, alone and joined
SELECT 'path_exists' AS c, g.pushed, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e, LATERAL jsonb_each(e.metrics) m WHERE jsonb_path_exists(e.payload, ''$.parts[*] ? (@.kind == "k1")'') GROUP BY m.key') g;
SELECT 'path_exists_joined' AS c, g.pushed, g.parity
FROM grans('SELECT m.key, count(*), max(m.value::float8) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE e.payload @? ''$.parts[*] ? (@.kind == "k2" && @.score == "x")'' AND t.tier < 3 GROUP BY m.key') g;

-- 7. Rows still in the slab, of an entity the dimension keeps and of one it drops: the parts from the cubes, the slab through its rows
INSERT INTO events SELECT 20, 70000 + i, '{"parts": []}', jsonb_build_object('m_a', i + 0.25, 'm_d', i) FROM generate_series(1, 50) i;
INSERT INTO events SELECT 99, 80000 + i, '{"parts": []}', jsonb_build_object('m_a', 1000 + i) FROM generate_series(1, 50) i;
SELECT 'slab' AS c, g.pushed, g.answered > 0 AS from_cubes, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8), max(m.value::float8) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m GROUP BY m.key') g;
SELECT 'slab_filtered' AS c, g.pushed, g.parity
FROM grans('SELECT m.key, count(*), sum(m.value::float8) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id, LATERAL jsonb_each(e.metrics) m WHERE t.tier = 1 GROUP BY m.key') g;

DROP FUNCTION grans(text);
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP TABLE events, tenant_entities, dims;
