\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SET sift.test_limits = 'f2_granule_rows=32';

CREATE SCHEMA f23_transform_log;
SET search_path = f23_transform_log, public;

CREATE FUNCTION pg_temp.exact_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
BEGIN
	EXECUTE format('CREATE TEMP TABLE _sift_accel ON COMMIT DROP AS %s', q);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE _sift_native ON COMMIT DROP AS %s', q);
	RESET sift.enable_agg;
	EXECUTE 'SELECT count(*) FROM ((TABLE _sift_accel EXCEPT ALL TABLE _sift_native) UNION ALL (TABLE _sift_native EXCEPT ALL TABLE _sift_accel)) d' INTO diff_cnt;
	DROP TABLE _sift_accel, _sift_native;
	RETURN diff_cnt = 0;
END $$;

CREATE TABLE dim_pairs (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO dim_pairs SELECT i, i % 3 FROM generate_series(1, 64) i;

CREATE TABLE facts (id int, entity_id int, event_date date, kind int, amount int);
INSERT INTO facts SELECT i, (i % 64) + 1, date '2025-01-01' + (i % 30), i % 4, (i % 83) + 1
FROM generate_series(1, 128) i;
VACUUM (FREEZE, ANALYZE) facts, dim_pairs;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, kind, amount)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_pa_part ON facts USING sift_preagg (kind) INCLUDE (amount)
	WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX facts_pa_gran ON facts USING sift_preagg (kind) INCLUDE (amount)
	WITH (granularity = 'granule', refresh = 'manual');
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
	WITH (base = 'facts_col', pairs = 'dim_pairs(entity_id, group_id)', dims = 'kind', measures = 'amount', refresh = 'manual');

SELECT $$SELECT kind, count(*), sum(amount) FROM facts GROUP BY kind$$ AS q_pa \gset
SELECT $$SELECT kind, count(*), sum(amount)
	FROM facts JOIN dim_pairs USING (entity_id)
	WHERE group_id = 1 GROUP BY kind$$ AS q_sc \gset

-- 1. >64 chained compaction events (68 compactions) on unified TransformRoot without dropping lineage.
DO $$
DECLARE
	b int;
	gens bigint[];
BEGIN
	FOR b IN 1..68 LOOP
		INSERT INTO facts
		SELECT 1000 + b * 32 + i, ((b * 32 + i) % 64) + 1,
		       date '2025-02-01' + ((b + i) % 28), (b + i) % 4, ((b * 7 + i) % 97) + 1
		FROM generate_series(1, 32) i;
		PERFORM bool_or(sift._test_f2_slab_flush('facts_col', part_id, key_lo))
		FROM sift._test_f2_partitions('facts_col') WHERE has_slab;
		SELECT array_agg(part_gen ORDER BY part_gen) INTO gens
		FROM (SELECT part_gen FROM sift._test_f2_parts('facts_col', 1, NULL) ORDER BY part_gen LIMIT 2) s;
		IF array_length(gens, 1) >= 2 THEN
			PERFORM sift._test_f2_compact('facts_col', 1, NULL, gens);
		END IF;
	END LOOP;
END $$;
VACUUM (FREEZE) facts;

SELECT * FROM sift.maintain('facts_pa_part') \gset
SELECT * FROM sift.maintain('facts_pa_gran') \gset
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'over_64_events',
	pg_temp.exact_parity(:'q_pa'),
	pg_temp.derived_same(:'q_sc'),
	(SELECT count(*) = 0 FROM sift.check('facts_col')),
	(SELECT count(*) = 0 FROM sift.check('facts_pa_part')),
	(SELECT count(*) = 0 FROM sift.check('facts_pa_gran')),
	(SELECT count(*) = 0 FROM sift.check('facts_scope'));

-- 2. Multi-hop pure compaction replay (P1 + P2 -> P12, then P12 + P3 -> P123) with zero base rescans / zero fact decodes.
INSERT INTO facts SELECT 50000 + i, (i % 64) + 1, date '2025-03-01' + (i % 20), i % 4, (i % 53) + 1
FROM generate_series(1, 64) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_col', part_id, key_lo))
FROM sift._test_f2_partitions('facts_col') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 0)
SELECT done FROM p, sift._test_f2_compact('facts_col', 1, NULL, p.ids) \g /dev/null

INSERT INTO facts SELECT 60000 + i, (i % 64) + 1, date '2025-04-01' + (i % 20), i % 4, (i % 59) + 1
FROM generate_series(1, 64) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_col', part_id, key_lo))
FROM sift._test_f2_partitions('facts_col') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 0)
SELECT done FROM p, sift._test_f2_compact('facts_col', 1, NULL, p.ids) \g /dev/null
VACUUM (FREEZE) facts;

-- Refresh all three consumers to baseline with 3 separate L1/L2 parts.
SELECT * FROM sift.maintain('facts_pa_part') \gset
SELECT * FROM sift.maintain('facts_pa_gran') \gset
SELECT * FROM sift.maintain('facts_scope') \gset

-- Hop 1: compact first two parts -> P12.
WITH gens AS (
	SELECT array_agg(part_gen ORDER BY part_gen) AS ids
	FROM (SELECT part_gen FROM sift._test_f2_parts('facts_col', 1, NULL) ORDER BY part_gen LIMIT 2) s
)
SELECT done FROM gens, sift._test_f2_compact('facts_col', 1, NULL, gens.ids) \g /dev/null

-- Hop 2: compact P12 + remaining part -> P123 (2-hop chain before any consumer refreshes).
WITH gens AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids FROM sift._test_f2_parts('facts_col', 1, NULL))
SELECT done FROM gens, sift._test_f2_compact('facts_col', 1, NULL, gens.ids) \g /dev/null

SELECT sift.stats_reset() \g /dev/null
SELECT * FROM sift.maintain('facts_pa_part') \gset
SELECT value = 0 AS mh_pa_part_zero FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset

SELECT sift.stats_reset() \g /dev/null
SELECT * FROM sift.maintain('facts_pa_gran') \gset
SELECT value = 0 AS mh_pa_gran_zero FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'multihop_replay',
	:'mh_pa_part_zero'::bool,
	:'mh_pa_gran_zero'::bool,
	s.granules = 0, s.row_decodes = 0, s.last_mode = 'handoff',
	pg_temp.exact_parity(:'q_pa'),
	pg_temp.derived_same(:'q_sc'),
	(SELECT count(*) = 0 FROM sift.check('facts_col')),
	(SELECT count(*) = 0 FROM sift.check('facts_pa_part')),
	(SELECT count(*) = 0 FROM sift.check('facts_pa_gran')),
	(SELECT count(*) = 0 FROM sift.check('facts_scope'))
FROM sift._test_f2_scope_build_stats(false) s;

-- 3. Folded corrections (deletes on sift_col, plus deletes + updates on sift_table) and vac_stage.c batch publication.
DELETE FROM facts WHERE id % 17 = 0;
VACUUM (FREEZE) facts;
WITH gens AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids FROM sift._test_f2_parts('facts_col', 1, NULL))
SELECT done FROM gens, sift._test_f2_compact('facts_col', 1, NULL, gens.ids) \g /dev/null
SELECT count(*) = 0 AS pre_maintain_deep_check FROM sift.check('facts_col') \gset
SELECT * FROM sift.maintain('facts_pa_part') \gset
SELECT * FROM sift.maintain('facts_pa_gran') \gset
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'folded_col_deletes',
	pg_temp.exact_parity(:'q_pa'),
	pg_temp.derived_same(:'q_sc'),
	(SELECT count(*) = 0 FROM sift.check('facts_col')),
	(SELECT count(*) = 0 FROM sift.check('facts_pa_part')),
	(SELECT count(*) = 0 FROM sift.check('facts_pa_gran')),
	(SELECT count(*) = 0 FROM sift.check('facts_scope'));

CREATE TABLE tbl_facts (id int PRIMARY KEY, entity_id int, event_date date, kind int, amount int) USING sift_table;
INSERT INTO tbl_facts SELECT i, (i % 64) + 1, date '2025-01-01' + (i % 30), i % 4, (i % 71) + 1
FROM generate_series(1, 256) i;
INSERT INTO tbl_facts SELECT 256 + i, (i % 64) + 1, date '2025-02-01' + (i % 28), i % 4, (i % 67) + 1
FROM generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE) tbl_facts;

CREATE INDEX tbl_pa_part ON tbl_facts USING sift_preagg (kind) INCLUDE (amount)
	WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX tbl_pa_gran ON tbl_facts USING sift_preagg (kind) INCLUDE (amount)
	WITH (granularity = 'granule', refresh = 'manual');
CREATE INDEX tbl_scope ON tbl_facts USING sift_scope (entity_id, event_date)
	WITH (pairs = 'dim_pairs(entity_id, group_id)', dims = 'kind', measures = 'amount', refresh = 'manual');

SELECT $$SELECT kind, count(*), sum(amount) FROM tbl_facts GROUP BY kind$$ AS tq_pa \gset
SELECT $$SELECT kind, count(*), sum(amount)
	FROM tbl_facts JOIN dim_pairs USING (entity_id)
	WHERE group_id = 1 GROUP BY kind$$ AS tq_sc \gset

-- 3a. vac_stage.c batch publication (pure inserts + VACUUM with both sift_preagg and sift_scope attached).
INSERT INTO tbl_facts SELECT 1000 + i, (i % 64) + 1, date '2025-03-01' + (i % 28), i % 4, (i % 61) + 1
FROM generate_series(1, 128) i;
INSERT INTO tbl_facts SELECT 2000 + i, (i % 64) + 1, date '2025-04-01' + (i % 28), i % 4, (i % 59) + 1
FROM generate_series(1, 128) i;
VACUUM (FREEZE) tbl_facts;

SELECT * FROM sift.maintain('tbl_pa_part') \gset
SELECT * FROM sift.maintain('tbl_pa_gran') \gset
SELECT * FROM sift.maintain('tbl_scope') \gset
SELECT 'vac_stage_batch',
	pg_temp.exact_parity(:'tq_pa'),
	pg_temp.derived_same(:'tq_sc'),
	(SELECT count(*) = 0 FROM sift.check('tbl_facts')),
	(SELECT count(*) = 0 FROM sift.check('tbl_pa_part')),
	(SELECT count(*) = 0 FROM sift.check('tbl_pa_gran')),
	(SELECT count(*) = 0 FROM sift.check('tbl_scope'));

-- 3b. Folded deletes + col-delta updates on sift_table replayed cleanly across both consumers.
DELETE FROM tbl_facts WHERE id % 19 = 0;
UPDATE tbl_facts SET amount = amount + 25 WHERE id % 13 = 0;
VACUUM (FREEZE) tbl_facts;

SELECT * FROM sift.maintain('tbl_pa_part') \gset
SELECT * FROM sift.maintain('tbl_pa_gran') \gset
SELECT * FROM sift.maintain('tbl_scope') \gset
SELECT 'folded_table_updates',
	pg_temp.exact_parity(:'tq_pa'),
	pg_temp.derived_same(:'tq_sc'),
	(SELECT count(*) = 0 FROM sift.check('tbl_facts')),
	(SELECT count(*) = 0 FROM sift.check('tbl_pa_part')),
	(SELECT count(*) = 0 FROM sift.check('tbl_pa_gran')),
	(SELECT count(*) = 0 FROM sift.check('tbl_scope'));

SELECT 'transform_log_owners',
	count(*) = 52,
	bool_and(CASE WHEN resource_id IN (
		'batch_push_xform.visits',
		'batch_record_xform.visits',
		'draft_add_folds.visits',
		'draft_capture_generic.visits',
		'draft_clone.visits',
		'encode_event_bytes.visits',
		'merge_out_idx.visits',
		'parse_event_bytes.visits',
		'find_output.visits',
		'max_seq_at_version.visits',
		'part_blocks.visits',
		'prepare_batch.visits',
		'verify.visits',
		'write_root_part_merged.visits',
		'pin_root_entry.visits',
		'root_cache_install.visits',
		'append_scope_part_refs.visits',
		'expand_one_hop.visits',
		'free_resolved_chain.visits',
		'init_resolved_from_event.visits',
		'pack_resolved_view.visits',
		'has_folded.visits',
		'resolve_preagg.visits',
		'to_scope_log.visits',
		'attach_prepared.visits',
		'plan_handoff_map.visits')
	THEN backend_visits > 0 ELSE true END)
FROM sift._test_phases()
WHERE phase_id = 'col.compact.transform_log' AND unit = 'count' AND resource_id IN (
	'batch_push_xform.visits',
	'batch_record_xform.visits',
	'legacy_assemble_lineage.visits',
	'legacy_code_map_is_identity.visits',
	'legacy_lineage_build_full.visits',
	'legacy_lineage_build_hybrid.visits',
	'coalesce_granule_runs.visits',
	'finalize_draft_concat_runs.visits',
	'finalize_draft_fold_state.visits',
	'preagg_index_needs_str_dicts.visits',
	'collect_inline_inputs.visits',
	'draft_add_folds.visits',
	'draft_capture_generic.visits',
	'draft_clone.visits',
	'inline_ok.visits',
	'copy_legacy_part_refs.visits',
	'draft_from_legacy_event.visits',
	'encode_event_bytes.visits',
	'merge_out_idx.visits',
	'parse_corr_bytes.visits',
	'parse_event_bytes.visits',
	'find_output.visits',
	'max_seq_at_version.visits',
	'part_blocks.visits',
	'prepare_batch.visits',
	'prune.visits',
	'verify.visits',
	'write_root_part_merged.visits',
	'copy_ext_if_wanted.visits',
	'ensure_root_cache.visits',
	'pin_root_entry.visits',
	'root_cache_bytes.visits',
	'root_cache_evict_one.visits',
	'root_cache_oldest.visits',
	'root_pin_cb.visits',
	'root_cache_install.visits',
	'append_scope_part_refs.visits',
	'compose_dict_entry.visits',
	'dict_buf_find.visits',
	'dict_buf_push.visits',
	'expand_one_hop.visits',
	'extract_event_fold_state.visits',
	'free_resolved_chain.visits',
	'init_resolved_from_event.visits',
	'pack_resolved_view.visits',
	'has_folded.visits',
	'resolve_preagg.visits',
	'source_gens.visits',
	'to_scope_log.visits',
	'attach_prepared.visits',
	'lineage_attach_run.visits',
	'plan_handoff_map.visits');

DROP TABLE tbl_facts, facts, dim_pairs;
DROP SCHEMA f23_transform_log;
DROP EXTENSION pg_sift_test, pg_sift;
