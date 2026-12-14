\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=32';
SET sift.agg_force = on;
SET maintenance_work_mem = '64kB';

CREATE SCHEMA preagg_resowner_clean;
SET search_path = preagg_resowner_clean, public;

CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE TABLE facts (id bigint PRIMARY KEY, entity_id int, grp int, val float8);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, grp, val)
	WITH (key_order = 'id', preagg = 'off');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 47, 1000) \g /dev/null
INSERT INTO facts
SELECT p * 1000 + i, (i % 16) + 1, (i % 32) + 1, (i % 50)::float8
FROM generate_series(0, 47) p CROSS JOIN generate_series(1, 128) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('facts_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
CROSS JOIN LATERAL sift._test_f2_compact('facts_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_col', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

SELECT 'fixture', count(*), sum(nparts - l0_parts), sum(total_rows) FROM sift._test_f2_partitions('facts_col');

CREATE INDEX facts_rollup_gran ON facts USING sift_preagg (entity_id)
	WITH (dims = 'grp', measures = 'sum(val), count(val)', granularity = 'granule', refresh = 'manual', populate = 'async');
CREATE INDEX facts_rollup_part ON facts USING sift_preagg (entity_id)
	WITH (dims = 'grp', measures = 'sum(val), count(val)', granularity = 'part', refresh = 'manual', populate = 'async');
CREATE INDEX facts_rollup_glob ON facts USING sift_preagg (entity_id)
	WITH (dims = 'grp', measures = 'sum(val), count(val)', granularity = 'global', refresh = 'manual', populate = 'async');

-- Phase 1: Bounded resumable async builds across granule, part, and global rollups.
DO $$
DECLARE
	idx text;
	r record;
	steps int;
BEGIN
	FOREACH idx IN ARRAY ARRAY['facts_rollup_gran', 'facts_rollup_part', 'facts_rollup_glob'] LOOP
		steps := 0;
		LOOP
			steps := steps + 1;
			SELECT * INTO r FROM pg_temp.step(idx::regclass, 10, 0);
			COMMIT;
			IF r.busy THEN
				RAISE EXCEPTION 'unexpected busy on % async build step %', idx, steps;
			END IF;
			EXIT WHEN NOT r.more;
			IF steps > 50 THEN
				RAISE EXCEPTION '% async build did not finish in 50 steps', idx;
			END IF;
		END LOOP;
	END LOOP;
END $$;

SELECT 'async_build',
	pg_temp.derived_clean('facts_rollup_gran', 'facts_rollup_part', 'facts_rollup_glob'),
	pg_temp.derived_same('SELECT entity_id, grp, sum(val), count(val) FROM facts GROUP BY entity_id, grp');

-- Phase 2: Bounded resumable incremental DV refresh after deletes.
DELETE FROM facts WHERE id % 1000 IN (1, 33, 65, 97);
VACUUM (FREEZE) facts;

DO $$
DECLARE
	idx text;
	r record;
	steps int;
BEGIN
	FOREACH idx IN ARRAY ARRAY['facts_rollup_gran', 'facts_rollup_part', 'facts_rollup_glob'] LOOP
		steps := 0;
		LOOP
			steps := steps + 1;
			SELECT * INTO r FROM pg_temp.step(idx::regclass, 10, 0);
			COMMIT;
			IF r.busy THEN
				RAISE EXCEPTION 'unexpected busy on % dv refresh step %', idx, steps;
			END IF;
			EXIT WHEN NOT r.more;
			IF steps > 50 THEN
				RAISE EXCEPTION '% dv refresh did not finish in 50 steps', idx;
			END IF;
		END LOOP;
	END LOOP;
END $$;

SELECT 'dv_refresh',
	pg_temp.derived_clean('facts_rollup_gran', 'facts_rollup_part', 'facts_rollup_glob'),
	pg_temp.derived_same('SELECT entity_id, grp, sum(val), count(val) FROM facts GROUP BY entity_id, grp');

-- Phase 3: Bounded resumable compaction-merge refresh after inserts + base compaction.
INSERT INTO facts
SELECT p * 1000 + 200 + i, (i % 16) + 1, (i % 32) + 1, (i % 50)::float8
FROM generate_series(0, 47) p CROSS JOIN generate_series(1, 32) i;
VACUUM (FREEZE) facts;
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('facts_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
CROSS JOIN LATERAL sift._test_f2_compact('facts_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_col', p.part_id, p.key_lo))) c
WHERE c.done \g /dev/null

DO $$
DECLARE
	idx text;
	r record;
	steps int;
BEGIN
	FOREACH idx IN ARRAY ARRAY['facts_rollup_gran', 'facts_rollup_part', 'facts_rollup_glob'] LOOP
		steps := 0;
		LOOP
			steps := steps + 1;
			SELECT * INTO r FROM pg_temp.step(idx::regclass, 10, 0);
			COMMIT;
			IF r.busy THEN
				RAISE EXCEPTION 'unexpected busy on % compact refresh step %', idx, steps;
			END IF;
			EXIT WHEN NOT r.more;
			IF steps > 50 THEN
				RAISE EXCEPTION '% compact refresh did not finish in 50 steps', idx;
			END IF;
		END LOOP;
	END LOOP;
END $$;

SELECT 'compact_refresh',
	pg_temp.derived_clean('facts_rollup_gran', 'facts_rollup_part', 'facts_rollup_glob'),
	pg_temp.derived_same('SELECT entity_id, grp, sum(val), count(val) FROM facts GROUP BY entity_id, grp');

-- Phase 4: Bounded resumable lookup-join preagg refresh across multiple chunks.
SET maintenance_work_mem = '256kB';
CREATE TABLE dim_entities (entity_id int PRIMARY KEY, kind text);
CREATE TABLE dim_mappings (id int PRIMARY KEY, kind text, raw_key text, label text);
CREATE INDEX dim_entities_j ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_j ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (kind, raw_key);
INSERT INTO dim_entities SELECT i, i::text FROM generate_series(1, 4) i;
INSERT INTO dim_mappings SELECT i, i::text, 'k', 'init_' || i FROM generate_series(1, 4) i;

CREATE TABLE lookup_facts (id bigint PRIMARY KEY, entity_id int, body jsonb);
CREATE INDEX lookup_facts_col ON lookup_facts USING sift_col (id, entity_id, body)
	WITH (key_order = 'id', paths = 'body.items[]{key astext, val float8}', preagg = 'off', track_changes = 'id');
SELECT sift._test_f2_split_many('lookup_facts_col', 1, NULL, 3, 1000) \g /dev/null
INSERT INTO lookup_facts
SELECT p * 1000 + i, p + 1, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'k', 'val', (i % 7) + 1)))
FROM generate_series(0, 3) p CROSS JOIN generate_series(1, 128) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) lookup_facts;
VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings;
SELECT count(*) FROM sift._test_f2_partitions('lookup_facts_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('lookup_facts_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('lookup_facts_col') p
CROSS JOIN LATERAL sift._test_f2_compact('lookup_facts_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('lookup_facts_col', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

CREATE INDEX lookup_facts_rollup ON lookup_facts USING sift_preagg (entity_id)
	WITH (unnest = 'body.items', dims = 'label', measures = 'avg(val), count(val), per_fact',
		  granularity = 'granule', refresh = 'manual',
		  list_lookup = 'entity_id -> dim_entities(entity_id, kind) | dim_mappings(kind, raw_key=key) -> (label)');
SELECT NOT busy FROM sift.maintain('lookup_facts_rollup') \g /dev/null

UPDATE dim_mappings SET label = 'updated_' || id WHERE id IN (1, 2);
DO $$
DECLARE
	r record;
	steps int := 0;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT * INTO r FROM pg_temp.step('lookup_facts_rollup', 10, 67108863);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'unexpected busy on lookup refresh step %', steps;
		END IF;
		EXIT WHEN NOT r.more;
		IF steps > 32 THEN
			RAISE EXCEPTION 'lookup refresh did not finish in 32 steps';
		END IF;
	END LOOP;
	IF steps < 2 THEN
		RAISE EXCEPTION 'expected multi-step lookup refresh, got %', steps;
	END IF;
END $$;

SELECT 'lookup_refresh',
	pg_temp.derived_clean('lookup_facts_rollup'),
	(SELECT dirty_granules = 0 FROM sift.status('lookup_facts_rollup'));

DROP SCHEMA preagg_resowner_clean CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
