\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.agg_force = on;

CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION pg_temp.exact_parity(q text)
RETURNS boolean LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on AS $$
DECLARE
	diff_count bigint;
BEGIN
	DROP TABLE IF EXISTS _sift_res, _pg_res;
	CREATE TEMP TABLE _sift_res (row_text text) ON COMMIT DROP;
	CREATE TEMP TABLE _pg_res (row_text text) ON COMMIT DROP;
	EXECUTE format('INSERT INTO _sift_res SELECT r::text FROM (%s) r', q);
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	EXECUTE format('INSERT INTO _pg_res SELECT r::text FROM (%s) r', q);
	SELECT count(*) INTO diff_count FROM (
		(SELECT row_text FROM _sift_res EXCEPT ALL SELECT row_text FROM _pg_res)
		UNION ALL
		(SELECT row_text FROM _pg_res EXCEPT ALL SELECT row_text FROM _sift_res)
	) d;
	RETURN diff_count = 0 AND (SELECT count(*) FROM _pg_res) > 0;
END $$;

CREATE TABLE dim_entities (entity_id int PRIMARY KEY, kind text);
CREATE TABLE dim_mappings (id int PRIMARY KEY, kind text, raw_key text, label text);
CREATE INDEX entities_j ON dim_entities USING sift_col (entity_id) WITH (track_changes='entity_id');
CREATE INDEX mappings_j ON dim_mappings USING sift_col (id) WITH (track_changes='id');
CREATE INDEX mappings_key ON dim_mappings (kind, raw_key);
INSERT INTO dim_entities SELECT i, i::text FROM generate_series(1, 4) i;
INSERT INTO dim_mappings SELECT i, i::text, 'k', 'init_' || i FROM generate_series(1, 4) i;

CREATE TABLE facts (id bigint PRIMARY KEY, entity_id int, body jsonb);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, body)
	WITH (key_order = 'id', paths = 'body.items[]{key astext, val float8}', preagg = 'off', track_changes = 'id');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 3, 1000) \g /dev/null
INSERT INTO facts
SELECT p * 1000 + i, p + 1, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'k', 'val', (i % 7) + 1)))
FROM generate_series(0, 3) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings;
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('facts_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
CROSS JOIN LATERAL sift._test_f2_compact('facts_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_col', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null

SELECT 'fixture', count(*), sum(nparts - l0_parts), sum(total_rows) FROM sift._test_f2_partitions('facts_col');

SET maintenance_work_mem = '256kB';
CREATE INDEX facts_pa ON facts USING sift_preagg (entity_id)
	WITH (unnest = 'body.items', dims = 'label', measures = 'avg(val), count(val), per_fact',
		  granularity = 'granule', refresh = 'manual',
		  list_lookup = 'entity_id -> dim_entities(entity_id, kind) | dim_mappings(kind, raw_key=key) -> (label)');

SELECT $$SELECT m.label, count(*), sum((it->>'val')::float8)
	FROM facts f JOIN dim_entities e USING (entity_id)
	CROSS JOIN LATERAL jsonb_array_elements(body->'items') it
	JOIN dim_mappings m ON m.kind = e.kind AND m.raw_key = it->>'key'
	GROUP BY m.label$$ AS lookup_q \gset

SELECT NOT busy FROM sift.maintain('facts_pa');
SELECT 'initial', pg_temp.exact_parity(:'lookup_q'), pg_temp.derived_clean('facts_pa'),
	dirty_granules = 0 FROM sift.status('facts_pa');

-- Test 1: 1-granule budget commits completed granule batch without losing work.
UPDATE dim_mappings SET label = 'updated_1' WHERE id = 1;
CREATE TEMP TABLE before_one AS SELECT part_gen FROM sift.parts('facts_pa');
SELECT sift.stats_reset() \g /dev/null
SELECT more, busy FROM pg_temp.step('facts_pa', 10, 67108863) \gset s1_
SELECT 'step1', :'s1_more'::bool AS more, NOT :'s1_busy'::bool AS not_busy,
	(SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') <= 64 AS bounded_rows,
	(SELECT count(*) FROM (SELECT part_gen FROM sift.parts('facts_pa') EXCEPT TABLE before_one) added) >= 1 AS committed_batch,
	pg_temp.exact_parity(:'lookup_q') AS parity,
	pg_temp.derived_clean('facts_pa') AS clean;
DROP TABLE before_one;

DO $$
DECLARE
	r record;
	steps int := 0;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT * INTO r FROM pg_temp.step('facts_pa', 10, 67108863);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'unexpected busy on drain step %', steps;
		END IF;
		IF NOT r.more THEN
			EXIT;
		END IF;
		IF steps > 16 THEN
			RAISE EXCEPTION 'did not drain single-partition edit in 16 steps';
		END IF;
	END LOOP;
	IF steps < 2 THEN
		RAISE EXCEPTION 'expected multi-step drain, got %', steps;
	END IF;
END $$;
SELECT 'drained1',
	(SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') <= 256 AS exact_rescan,
	(SELECT dirty_granules = 0 FROM sift.status('facts_pa')) AS clean_status,
	pg_temp.exact_parity(:'lookup_q') AS parity,
	pg_temp.derived_clean('facts_pa') AS clean;

-- Test 2: Continuous lookup edits never starve high-generation partitions.
CREATE TEMP TABLE before_fair AS SELECT part_gen FROM sift.parts('facts_pa');
DO $$
DECLARE
	r record;
	i int;
	q text := $q$SELECT m.label, count(*), sum((it->>'val')::float8)
		FROM facts f JOIN dim_entities e USING (entity_id)
		CROSS JOIN LATERAL jsonb_array_elements(body->'items') it
		JOIN dim_mappings m ON m.kind = e.kind AND m.raw_key = it->>'key'
		GROUP BY m.label$q$;
BEGIN
	FOR i IN 1 .. 16 LOOP
		UPDATE dim_mappings SET label = 'r' || i || '_' || id;
		COMMIT;
		SELECT * INTO r FROM pg_temp.step('facts_pa', 10, 67108863);
		COMMIT;
		IF NOT r.more OR r.busy THEN
			RAISE EXCEPTION 'expected fair budgeted yield at step %, got more=% busy=%', i, r.more, r.busy;
		END IF;
		IF NOT pg_temp.exact_parity(q) THEN
			RAISE EXCEPTION 'parity mismatch at fair step %', i;
		END IF;
	END LOOP;
END $$;

SELECT 'fair_sweep',
	NOT EXISTS (SELECT part_gen FROM before_fair INTERSECT SELECT part_gen FROM sift.parts('facts_pa')) AS all_parts_advanced,
	pg_temp.exact_parity(:'lookup_q') AS parity,
	pg_temp.derived_clean('facts_pa') AS clean;
DROP TABLE before_fair;

-- Stop lookup writes and drain cleanly.
DO $$
DECLARE
	r record;
	steps int := 0;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT * INTO r FROM pg_temp.step('facts_pa', 10, 67108863);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'unexpected busy on final drain step %', steps;
		END IF;
		IF NOT r.more THEN
			EXIT;
		END IF;
		IF steps > 20 THEN
			RAISE EXCEPTION 'did not converge after stopping lookup edits';
		END IF;
	END LOOP;
END $$;
SELECT 'converged',
	(SELECT dirty_granules = 0 FROM sift.status('facts_pa')) AS clean_status,
	pg_temp.exact_parity(:'lookup_q') AS parity,
	pg_temp.derived_clean('facts_pa') AS clean;

SELECT 'owners', bool_and(backend_visits > 0) AND count(*) = 3
FROM sift._test_phases()
WHERE phase_id = 'col.derived.fair_cursor' AND unit = 'count' AND resource_id IN (
	'derived_carry_records.visits',
	'derived_copy_granule_prefix.visits',
	'derived_copy_granule_suffix.visits');

DROP TABLE facts, dim_entities, dim_mappings;
DROP EXTENSION pg_sift_test, pg_sift;
