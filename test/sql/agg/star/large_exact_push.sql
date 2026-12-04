-- A dimension of more than 65536 integer keys spread over the whole fact table keeps them exact while they fit its share of work_mem: the zones of a granule
-- are bisected in the sorted keys, so the granules of no key are not read although the range [min, max] of the keys covers every granule. Inner join, EXISTS,
-- a filtered dimension, a parallel scan and rows still in the slab, each with the answer of the normal plan.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '8MB';
SET jit = off;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/base.sql

CREATE TABLE events (entity_id int8, region int4, amount int8) WITH (autovacuum_enabled = false);
-- 655360 entities: 80 granules, of which a dimension of more than 65536 keys (the old cap of the exact keys) leaves most out
INSERT INTO events SELECT g, g % 7, g % 1000 FROM generate_series(1, 655360) g;
CREATE INDEX events_col ON events USING sift_col (entity_id, region, amount);
VACUUM (FREEZE, ANALYZE) events;

-- the keys of one block of 8192 entities in eight, and the last entity: the range of the keys is the whole table
CREATE TABLE tenant_entities (entity_id int8 PRIMARY KEY, tier int4) WITH (autovacuum_enabled = false);
-- 81921 keys, past the 65536 the exact keys were held to
INSERT INTO tenant_entities SELECT g, g % 10 FROM generate_series(1, 655360) g WHERE ((g - 1) / 8192) % 8 = 0 OR g = 655360;
ANALYZE tenant_entities;

CREATE TABLE dims (tier int4, label text) WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT t, 'tier ' || t FROM generate_series(0, 9) t;
ANALYZE dims;

SELECT count(*) > 65536 AS past_old_cap, min(entity_id) = 1 AND max(entity_id) = 655360 AS spans_table FROM tenant_entities;

CREATE FUNCTION grans(q text, OUT pushed bool, OUT scanned int, OUT pruned int, OUT parity bool) LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config(s, 'off', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	pushed := jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
	scanned := coalesce((SELECT sum(x::int) FROM jsonb_path_query(j, '$.**."Granules"."Scanned"') x), 0);
	pruned := coalesce((SELECT sum(x::int) FROM jsonb_path_query(j, '$.**."Granules"."Pruned By Zone Map"') x), 0);
	parity := outcome(q, true) = outcome(q, false);
END $$;

-- 1. Inner join: the granules of the blocks of keys are read, not the others
SELECT 'inner' AS c, g.pushed, g.scanned < g.pruned AS most_pruned, g.scanned > 0 AS reads_keys, g.parity
FROM grans('SELECT e.region, count(*), sum(e.amount) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id GROUP BY e.region') g;

-- 2. EXISTS (a semi join of the same keys)
SELECT 'semi' AS c, g.pushed, g.scanned < g.pruned AS most_pruned, g.parity
FROM grans('SELECT e.region, count(*), sum(e.amount) FROM events e WHERE EXISTS (SELECT FROM tenant_entities t WHERE t.entity_id = e.entity_id) GROUP BY e.region') g;

-- 3. A filter of the dimension, and a join of it to another table, still past 65536 keys
SELECT count(*) > 65536 AS filtered_past_old_cap FROM tenant_entities WHERE tier <> 0;
SELECT 'filtered' AS c, g.pushed, g.scanned < g.pruned AS most_pruned, g.parity
FROM grans('SELECT e.region, count(*), sum(e.amount) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id WHERE t.tier <> 0 GROUP BY e.region') g;
SELECT 'two_dims' AS c, g.pushed, g.parity
FROM grans('SELECT d.label, count(*), sum(e.amount) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id JOIN dims d ON d.tier = t.tier GROUP BY d.label') g;

-- 4. A parallel scan: every participant prunes by the same keys
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
SELECT 'parallel' AS c, g.pushed, g.scanned < g.pruned AS most_pruned, g.parity
FROM grans('SELECT e.region, count(*), sum(e.amount) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id GROUP BY e.region') g;
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_index_scan_size;
SET max_parallel_workers_per_gather = 0;

-- 5. Rows still in the slab, of keys of pruned granules and of others, are read whatever the zones say
INSERT INTO events SELECT g, g % 7, 5000 + g % 13 FROM generate_series(8193, 8292) g;
INSERT INTO events SELECT g, g % 7, 5000 + g % 13 FROM generate_series(1, 100) g;
SELECT 'slab' AS c, g.pushed, g.pruned > 0 AS pruned, g.parity
FROM grans('SELECT e.region, count(*), sum(e.amount) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id GROUP BY e.region') g;

DROP FUNCTION grans(text);
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP TABLE events, tenant_entities, dims;
