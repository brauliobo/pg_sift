-- Compaction of format major 2 by level: a batch of 2048 rows or more is written as a part of level 1 at once, four parts of a level become one of the level above (never above level 2) with
-- their granules copied as they are, and the bytes written over many batches stay a few times the bytes ingested.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE c (id bigint, tenant int, status text, name text, amount numeric(12, 2), score float8);
CREATE INDEX c_idx ON c USING sift_col (id, tenant, status, name, amount, score) WITH (key_order = 'id');

-- Ingest batches of ascending keys, each compacted by the plan of a vacuum (what the plan names is compacted here, group by group, so that the bytes can be counted)
CREATE TEMP TABLE batch_stats (ingested bigint, written bigint, copied bigint, granules bigint, writer_max bigint);
CREATE PROCEDURE f2_batches(n int, rows_per_batch int) LANGUAGE plpgsql AS $$
DECLARE plan text; grp text; r record; ingested bigint := 0; written bigint := 0; copied bigint := 0; granules bigint := 0; writer_max bigint := 0; before_bytes bigint;
BEGIN
	FOR b IN 0 .. n - 1 LOOP
		SELECT sum(x) INTO before_bytes FROM unnest(sift._test_f2_part_bytes('c_idx', 1, NULL)) x;
		INSERT INTO c SELECT b * rows_per_batch + i, i % 40, (ARRAY['new', 'open', 'closed', 'paused', 'failed'])[1 + i % 5], 'user-' || (i % 3000), (i % 9000) / 100.0, (i % 977) / 10.0
		FROM generate_series(1, rows_per_batch) i;
		COMMIT;
		ingested := ingested + (SELECT sum(x) FROM unnest(sift._test_f2_part_bytes('c_idx', 1, NULL)) x) - before_bytes;
		plan := sift._test_f2_plan('c_idx', 1, NULL);
		FOREACH grp IN ARRAY string_to_array(plan, ' / ') LOOP
			CONTINUE WHEN grp = '';
			SELECT * INTO r FROM sift._test_f2_compact('c_idx', 1, NULL, string_to_array(grp, ',')::int8[]);
			written := written + r.bytes_out;
			copied := copied + r.granules_copied;
			granules := granules + r.granules_written;
			writer_max := greatest(writer_max, r.writer_bytes);
		END LOOP;
	END LOOP;
	INSERT INTO batch_stats VALUES (ingested, written, copied, granules, writer_max);
END $$;

-- 12 batches of 16000 rows: each is a part of level 1, every fourth of them joins the level above
CALL f2_batches(12, 16000);
SELECT ingested > 0 AS ingested, written > 0 AS compacted, round((ingested + written)::numeric / ingested, 1) <= 3.5 AS write_amplification_ok,
	   copied > 0 AS granules_copied, writer_max > 0 AS writer_measured, writer_max <= 8 * 1024 * 1024 AS writer_within_8mb
FROM batch_stats;
SELECT sift._test_f2_check_keys('c_idx');
SELECT level, count(*) AS parts, sum(nrows) AS rows FROM sift._test_f2_parts('c_idx', 1, NULL) GROUP BY level ORDER BY level;
SELECT sift_helpers.f2_same('SELECT id, name FROM c WHERE id BETWEEN 100000 AND 100500') AS range_read, sift_helpers.f2_same('SELECT count(*), sum(tenant) FROM c WHERE status = ''open''') AS filter_read;

-- Four parts of the first level with ascending keys are one part of the second (the rows of a part written at level 1 are not frozen yet, so the merge writes them again)
CREATE TABLE d (id bigint, tenant int, status text, v float8);
CREATE INDEX d_idx ON d USING sift_col (id, tenant, status, v) WITH (key_order = 'id');
DO $$ BEGIN
	FOR b IN 0 .. 3 LOOP
		INSERT INTO d SELECT b * 16000 + i, i % 40, (ARRAY['new', 'open', 'closed'])[1 + i % 3], (i % 977) / 10.0 FROM generate_series(1, 16000) i;
		COMMIT;
	END LOOP;
END $$;
SELECT level, count(*) AS parts, sum(nrows) AS rows FROM sift._test_f2_parts('d_idx', 1, NULL) GROUP BY level ORDER BY level;
SELECT sift._test_f2_plan('d_idx', 1, NULL) ~ '^\d+(,\d+){3}$' AS level_one_in_one_group;
SELECT done, rows_in, rows_out
FROM sift._test_f2_compact('d_idx', 1, NULL, (SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('d_idx', 1, NULL) WHERE level = 1));
SELECT level, count(*) AS parts, sum(nrows) AS rows FROM sift._test_f2_parts('d_idx', 1, NULL) GROUP BY level ORDER BY level;

-- An empty selection of generations is an error that leaves the parts as they were
\pset format unaligned
SELECT * FROM sift._test_f2_compact('d_idx', 1, NULL, ARRAY[]::int8[]);
SELECT level, count(*) AS parts, sum(nrows) AS rows FROM sift._test_f2_parts('d_idx', 1, NULL) GROUP BY level ORDER BY level;
\pset format aligned
SELECT sift._test_f2_check_keys('d_idx');
SELECT sift_helpers.f2_same('SELECT id, status, v FROM d WHERE id BETWEEN 15000 AND 25000') AS joined_range, sift_helpers.f2_same('SELECT count(*) FROM d WHERE status = ''closed''') AS joined_filter;

-- The rows a vacuum finds dead are dropped when their part is rewritten
DELETE FROM d WHERE id % 2 = 0;
VACUUM d;
SELECT sift_helpers.f2_same('SELECT id FROM d WHERE id < 30000') AS after_vacuum;
SELECT sift._test_f2_check_keys('d_idx');

-- String columns that every input part codes by a dictionary of its part: the dictionaries are merged once and the rows are read as the codes of the merged dictionary (no string of a row is
-- copied, hashed or compared); the batches have strings of their own, so the parts differ and their granules cannot be copied. What is written is the bytes that reading the strings writes
CREATE PROCEDURE f2_dict_load(t text) LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE format('CREATE TABLE %I (id bigint, tenant int, status text, name text, note text)', t);
	EXECUTE format('CREATE INDEX %I ON %I USING sift_col (id, tenant, status, name, note) WITH (key_order = ''id'')', t || '_idx', t);
	FOR b IN 0 .. 3 LOOP
		EXECUTE format($q$INSERT INTO %I SELECT $1 * 16000 + i, i %% 40, (ARRAY['new', 'open', 'closed', 'paused', 'failed', 'batch' || $1])[1 + i %% 6], 'user-' || ($1 * 500 + i %% 2000) || 'x',
			CASE WHEN i %% 7 = 0 THEN NULL ELSE 'n' || (i %% 50) || 'x' END FROM generate_series(1, 16000) i$q$, t) USING b;
		COMMIT;
	END LOOP;
END $$;
CALL f2_dict_load('dr1');
CALL f2_dict_load('dr2');
SELECT level, count(*) AS parts, sum(nrows) AS rows FROM sift._test_f2_parts('dr1_idx', 1, NULL) GROUP BY level ORDER BY level;
CREATE TEMP TABLE dr_run AS
SELECT 'codes' AS how, c.* FROM sift._test_f2_compact('dr1_idx', 1, NULL, (SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('dr1_idx', 1, NULL) WHERE level = 1), false, true) c;
INSERT INTO dr_run
SELECT 'strings', c.* FROM sift._test_f2_compact('dr2_idx', 1, NULL, (SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('dr2_idx', 1, NULL) WHERE level = 1), false, false) c;
SELECT how, done, rows_in = rows_out AS all_rows, granules_copied, dict_cols_remapped, dict_codes_remapped = (SELECT count(status) + count(name) + count(note) FROM dr1) AS every_code_remapped
FROM dr_run ORDER BY how;
SELECT (SELECT bytes_out FROM dr_run WHERE how = 'codes') = (SELECT bytes_out FROM dr_run WHERE how = 'strings') AS same_size,
	   sift._test_f2_part_digest('dr1_idx', 1, NULL) = sift._test_f2_part_digest('dr2_idx', 1, NULL) AS same_bytes;
SELECT sift._test_f2_check_keys('dr1_idx');
SELECT sift_helpers.f2_same('SELECT id, status, name, note FROM dr1 WHERE id BETWEEN 15000 AND 25000') AS merged_range, sift_helpers.f2_same('SELECT count(*), count(note) FROM dr1 WHERE status = ''batch2''') AS batch_string,
	   sift_helpers.f2_same('SELECT id FROM dr1 WHERE name = ''user-1234x'' AND note IS NULL') AS merged_name, sift_helpers.f2_same('SELECT count(*) FROM dr1 WHERE note = ''n7x''') AS note_with_nulls;

-- When the strings that are left no longer need a dictionary (the dead rows were most of the repeats) the part is written with none, as a build from them would
CREATE TABLE dr3 (id bigint, tag text);
CREATE INDEX dr3_idx ON dr3 USING sift_col (id, tag) WITH (key_order = 'id');
DO $$ BEGIN
	FOR b IN 0 .. 3 LOOP
		INSERT INTO dr3 SELECT b * 16000 + i, 'v' || ((b * 16000 + i) % 5999) || 'x' FROM generate_series(1, 16000) i;
		COMMIT;
	END LOOP;
END $$;
VACUUM dr3;
SELECT (SELECT bytes FROM sift.index_size_breakdown('dr3_idx') WHERE category = 'dicts') > 0 AS dictionaries_before;
DELETE FROM dr3 WHERE id % 10 <> 0;
VACUUM dr3;
SELECT (SELECT bytes FROM sift.index_size_breakdown('dr3_idx') WHERE category = 'dicts') AS dictionary_bytes_after, count(*) AS rows_left FROM dr3;
SELECT sift._test_f2_check_keys('dr3_idx') ~ ' exact$' AS keys_exact;
SELECT sift_helpers.f2_same('SELECT * FROM dr3 WHERE tag = ''v123x'''), sift_helpers.f2_same('SELECT count(*) FROM dr3 WHERE id BETWEEN 30000 AND 50000');

-- The merged dictionaries take at most an eighth of the maintenance budget: a column whose dictionaries do not fit is read as strings, and the columns after it that fit are still merged
CALL f2_dict_load('dr4');
SET maintenance_work_mem = '1MB';
SELECT dict_codes_remapped BETWEEN 1 AND (SELECT count(status) + count(name) + count(note) - 1 FROM dr4) AS some_codes_remapped,
       rows_in = rows_out AS all_rows
FROM sift._test_f2_compact('dr4_idx', 1, NULL, (SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('dr4_idx', 1, NULL) WHERE level = 1), false, true);
RESET maintenance_work_mem;
SELECT sift_helpers.f2_same('SELECT id, status, name, note FROM dr4 WHERE id BETWEEN 15000 AND 25000') AS over_budget_range, sift_helpers.f2_same('SELECT count(*) FROM dr4 WHERE note = ''n7x''') AS after_over_budget;

CREATE TABLE tail_copy (id int, p text);
CREATE INDEX tail_copy_idx ON tail_copy USING sift_col (id, p) WITH (compression = 'none');
SELECT (sift._test_f2_alloc('tail_copy_idx', 256)).start AS hole \gset
INSERT INTO tail_copy SELECT i, md5(i::text) || md5((i * 997)::text) FROM generate_series(1, 8192) i;
SELECT sift.col_promote('tail_copy_idx') IS NOT NULL AS promoted \gset
SELECT array_agg(part_gen ORDER BY part_gen)::text AS gens FROM sift._test_f2_parts('tail_copy_idx', 1, NULL) \gset
SELECT pg_relation_size('tail_copy_idx') AS bytes_before \gset
SELECT sift._test_f2_release('tail_copy_idx', :hole, 256, 'none') IS NOT NULL AS released \gset
SELECT sift._test_f2_tail_relocate('tail_copy_idx') AS moved \gset
\pset format unaligned
SELECT (SELECT array_agg(part_gen ORDER BY part_gen)::text FROM sift._test_f2_parts('tail_copy_idx', 1, NULL)) = :'gens' AS same_generations,
       pg_relation_size('tail_copy_idx') < :bytes_before AS shrank;
SELECT sift._test_f2_check('tail_copy_idx') ~ '^parts=1 ' AS consistent;
\pset format aligned

DROP TABLE c, d, dr1, dr2, dr3, dr4, tail_copy;
DROP PROCEDURE f2_batches(int, int), f2_dict_load(text);
-- The smallest two frozen parts exceed the planning budget. One forced call still joins all three.
CREATE TABLE force_parts (id bigint, pad text);
CREATE INDEX force_parts_i ON force_parts USING sift_col (id, pad) WITH (key_order = 'id', preagg = 'off');
DO $$ BEGIN
	FOR b IN 0 .. 2 LOOP
		INSERT INTO force_parts SELECT b * 8192 + g, md5(g::text) || md5((2 * g)::text) FROM generate_series(1, 8192) g;
		COMMIT;
	END LOOP;
END $$;
SELECT count(*) FILTER (WHERE c.done AND c.granules_copied > 0) AS frozen_parts
FROM sift.parts('force_parts_i') p
CROSS JOIN LATERAL sift._test_f2_compact('force_parts_i', p.part_id, NULL, ARRAY[p.part_gen]) c
WHERE p.kind = 'immutable';
SET maintenance_work_mem = '1MB';
SELECT count(*) = 3 AND min(bytes) > 128 * 1024 AS over_budget FROM sift.parts('force_parts_i') WHERE kind = 'immutable';
SELECT sift.merge('force_parts_i', force => true) AS merged;
SELECT count(*) AS parts, sum(rows) AS rows FROM sift.parts('force_parts_i') WHERE kind = 'immutable';
SELECT sift_helpers.f2_same('SELECT id, pad FROM force_parts WHERE id BETWEEN 8000 AND 17000') AS same_rows;
RESET maintenance_work_mem;
DROP TABLE force_parts;

-- Folding a column-delta chain larger than maintenance_work_mem keeps normal part and granule sizes
SET sift.async_maintenance = off;
SET maintenance_work_mem = '64MB';
CREATE TABLE fold_mem (id int PRIMARY KEY, c1 int, c2 int, c3 int, c4 int, c5 int, c6 int, c7 int, c8 int, payload text)
	USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO fold_mem SELECT g, g, g, g, g, g, g, g, g, repeat('z', 64) FROM generate_series(1, 20000) g;
VACUUM FREEZE fold_mem;
UPDATE fold_mem SET payload = repeat(md5(id::text), 6) WHERE id <= 20000;
SET maintenance_work_mem = '1MB';
VACUUM fold_mem;
SELECT count(*) = 1 AS single_part, min(rows) = 20000 AS all_rows, sum(granules) < 100 AS normal_granules
FROM sift.parts('fold_mem');
SELECT count(*), length(min(payload)) FROM fold_mem;
RESET maintenance_work_mem;
RESET sift.async_maintenance;
DROP TABLE fold_mem;

\pset format unaligned
SET sift.async_maintenance = off;
SET maintenance_work_mem = '32MB';
CREATE TABLE keep_level (id bigint, batch int, pad text);
CREATE FUNCTION pg_temp.part_payload(id bigint, batch int) RETURNS text LANGUAGE sql IMMUTABLE AS $$
	SELECT string_agg(encode(sha512(int8send(id * 1000 + batch * 10 + g)), 'hex'), '' ORDER BY g)
	FROM generate_series(1, 8) g
$$;
INSERT INTO keep_level SELECT id, 0, pg_temp.part_payload(id, 0) FROM generate_series(1, 14000) id;
CREATE INDEX keep_level_i ON keep_level USING sift_col (id, pad) WITH (key_order = 'id', preagg = 'off');
SET maintenance_work_mem = '128MB';
DO $$
BEGIN
	FOR b IN 1 .. 3 LOOP
		FOR c IN 0 .. 8 + 2 * b LOOP
			INSERT INTO keep_level
			SELECT id, b, pg_temp.part_payload(id, b) FROM generate_series(c * 900 + 1, (c + 1) * 900) id;
			COMMIT;
			PERFORM sift._test_f2_slab_flush('keep_level_i', 1, NULL);
			COMMIT;
		END LOOP;
		PERFORM sift._test_f2_compact('keep_level_i', 1, NULL, array_agg(part_gen))
		FROM sift._test_f2_parts('keep_level_i', 1, NULL) WHERE level = 0;
		COMMIT;
	END LOOP;
END $$;
DELETE FROM keep_level WHERE batch = 3 AND id <= 1500;
SELECT count(*) = 4 AND count(*) FILTER (WHERE level = 2) = 1 AND count(*) FILTER (WHERE ndead * 10 >= nrows) = 1 AS layout
FROM sift._test_f2_parts('keep_level_i', 1, NULL);
SELECT array_agg(round(bytes / 1048576.0)::int ORDER BY bytes) = ARRAY[5, 6, 7] AS l1_sizes
FROM sift.parts('keep_level_i') WHERE level = 1;
SELECT part_gen AS dirty_gen FROM sift._test_f2_parts('keep_level_i', 1, NULL) WHERE ndead * 10 >= nrows \gset
SET maintenance_work_mem = '32MB';
SELECT sift._test_f2_compact_step('keep_level_i', 1, 1) AS l1_step;
SELECT count(*) AS dirty_left_to_l2 FROM sift._test_f2_parts('keep_level_i', 1, NULL) WHERE part_gen = :dirty_gen;
SELECT bool_or(step = 'done') AS reached_done
FROM (SELECT sift._test_f2_compact_step('keep_level_i', 1, 2) AS step FROM generate_series(1, 4)) steps;
SELECT bool_and(ndead = 0 AND part_gen <> :dirty_gen) AND sum(nrows) = 47600 AS rewrote_dirty_part
FROM sift._test_f2_parts('keep_level_i', 1, NULL);
RESET maintenance_work_mem;
DROP TABLE keep_level;

CREATE TABLE join_budget (id bigint, label text, value_num bigint, set_id bigint);
CREATE INDEX join_budget_i ON join_budget USING sift_col (id, label, value_num, set_id) WITH (key_order = 'id', preagg = 'off');
SELECT count(sift._test_f2_add_part('join_budget_i', 1, NULL, 64, g * 64, g * 64 + 1, 0, 1)) AS inputs
FROM generate_series(1, 4) g;
SELECT count(*) FILTER (WHERE c.done) AS frozen_parts
FROM sift._test_f2_parts('join_budget_i', 1, NULL) p
CROSS JOIN LATERAL sift._test_f2_compact('join_budget_i', 1, NULL, ARRAY[p.part_gen]) c;
CREATE FUNCTION pg_temp.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
SELECT NOT more AND step_bytes <= (64 << 20) AND step_bytes - wal_bytes = (64 << 20) - 8192 AS yielded
FROM pg_temp.budgeted_step('join_budget_i', 11, (64 << 20) - 8192);
SELECT step_bytes - wal_bytes > (64 << 20) - (96 << 10) AND step_bytes <= (64 << 20) AS joined_within_remaining_budget
FROM pg_temp.budgeted_step('join_budget_i', 11, (64 << 20) - (96 << 10));
SELECT count(*) < 4 AND sum(nrows) = 256 AS joined
FROM sift._test_f2_parts('join_budget_i', 1, NULL);
DROP TABLE join_budget;

-- Many frozen parts under the floor, each a multi-page granule stream: one join step stays inside 64 MiB
CREATE TABLE join_cap (id bigint, label text, value_num bigint, set_id bigint);
CREATE INDEX join_cap_i ON join_cap USING sift_col (id, label, value_num, set_id) WITH (key_order = 'id', preagg = 'off');
SELECT count(sift._test_f2_add_part('join_cap_i', 1, NULL, 150000, g * 150000, g, 0, 1)) AS cap_inputs
FROM generate_series(1, 480) g;
SELECT count(*) FILTER (WHERE c.done) AS cap_frozen
FROM sift._test_f2_parts('join_cap_i', 1, NULL) p
CROSS JOIN LATERAL sift._test_f2_compact('join_cap_i', 1, NULL, ARRAY[p.part_gen]) c;
SELECT coalesce(sum(bytes), 0) > 32 * 1024 * 1024 AS cap_inputs_over_half
FROM sift.parts('join_cap_i') WHERE kind = 'immutable';
SELECT step_bytes > 1024 * 1024 AND step_bytes <= (64 << 20) AS cap_step
FROM pg_temp.budgeted_step('join_cap_i', 11, 0);
DROP TABLE join_cap;

CREATE TABLE settled_delta (id int PRIMARY KEY, v int);
INSERT INTO settled_delta SELECT i, i FROM generate_series(1, 10000) i;
CREATE INDEX settled_delta_i ON settled_delta USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'id', preagg = 'off');
UPDATE settled_delta SET v = -v WHERE id = 1;
SELECT sift.col_maintain('settled_delta_i') IS NOT NULL AS settled;
SELECT bytes > 0 AS patch_kept FROM sift.index_size_breakdown('settled_delta_i') WHERE category = 'col_delta';
INSERT INTO settled_delta SELECT i, i FROM generate_series(10001, 15000) i;
SELECT sift._test_maint_workers_hold(256) > 0 AS workers_held;
SET sift.async_maintenance = on;
SELECT sift._test_f2_compact_step('settled_delta_i', 1, 1) AS step;
SET sift.async_maintenance = off;
SELECT count(*) = 0 AS no_rewrite_queued FROM sift_internal.maint_queue()
WHERE relation = 'settled_delta_i'::regclass AND job = 'compact_l2';
SELECT sift._test_maint_workers_hold(0) AS workers_released;
DROP TABLE settled_delta;
RESET sift.async_maintenance;
\pset format aligned

DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
