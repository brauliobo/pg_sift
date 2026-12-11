# An unconsumed EPQ/ON CONFLICT acknowledgement must not leak across sub-operations in the same command (e.g. a wCTE or self-join whose qual fails) to let an outer UPDATE bypass EPQ and overwrite a concurrent column delta. Both heap and sift_table must produce identical results.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_epq_heap (id int PRIMARY KEY, v int NOT NULL, a text, b text, c text, d text) WITH (autovacuum_enabled = false);
	CREATE TABLE iso_epq_sift (id int PRIMARY KEY, v int NOT NULL, a text, b text, c text, d text) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_epq_heap VALUES (1, 1, 'a', 'b', 'c', 'd'), (2, 0, 'a', 'b', 'c', 'd');
	INSERT INTO iso_epq_sift VALUES (1, 1, 'a', 'b', 'c', 'd'), (2, 0, 'a', 'b', 'c', 'd');

	CREATE FUNCTION iso_epq_bu_fn() RETURNS trigger LANGUAGE plpgsql AS $$
	BEGIN
		NEW.v := NEW.v + 100;
		RETURN NEW;
	END $$;
	CREATE FUNCTION iso_epq_bd_fn() RETURNS trigger LANGUAGE plpgsql AS $$
	BEGIN
		RETURN OLD;
	END $$;
	CREATE TABLE iso_epq_trig_heap (id int PRIMARY KEY, v int NOT NULL, a text, b text, c text, d text) WITH (autovacuum_enabled = false);
	CREATE TABLE iso_epq_trig_sift (id int PRIMARY KEY, v int NOT NULL, a text, b text, c text, d text) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_epq_trig_heap VALUES (1, 1, 'a', 'b', 'c', 'd'), (2, 0, 'a', 'b', 'c', 'd'), (3, 0, 'a', 'b', 'c', 'd');
	INSERT INTO iso_epq_trig_sift VALUES (1, 1, 'a', 'b', 'c', 'd'), (2, 0, 'a', 'b', 'c', 'd'), (3, 0, 'a', 'b', 'c', 'd');
	CREATE TRIGGER iso_epq_bu BEFORE UPDATE ON iso_epq_trig_heap FOR EACH ROW EXECUTE FUNCTION iso_epq_bu_fn();
	CREATE TRIGGER iso_epq_bd BEFORE DELETE ON iso_epq_trig_heap FOR EACH ROW EXECUTE FUNCTION iso_epq_bd_fn();
	CREATE TRIGGER iso_epq_bu BEFORE UPDATE ON iso_epq_trig_sift FOR EACH ROW EXECUTE FUNCTION iso_epq_bu_fn();
	CREATE TRIGGER iso_epq_bd BEFORE DELETE ON iso_epq_trig_sift FOR EACH ROW EXECUTE FUNCTION iso_epq_bd_fn();

	CREATE TABLE iso_epq_src (id int, tag int) WITH (autovacuum_enabled = false);
	COPY iso_epq_src FROM PROGRAM 'printf "1\t1\n1\t2\n"' WITH (FREEZE);
	CREATE INDEX iso_epq_src_col ON iso_epq_src USING sift_col (id, tag);
	CREATE FUNCTION iso_epq_ioss_oc(tbl text) RETURNS TABLE(id int, v int) LANGUAGE plpgsql AS $$
	DECLARE
		l text;
		saw_ios bool := false;
	BEGIN
		PERFORM set_config('enable_seqscan', 'off', true);
		PERFORM set_config('enable_bitmapscan', 'off', true);
		PERFORM set_config('random_page_cost', '1000', true);
		PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		FOR l IN EXECUTE format(
			'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) '
			'INSERT INTO %I (id, v) '
			'SELECT id, tag FROM iso_epq_src WHERE id = 1 '
			'ON CONFLICT (id) DO UPDATE SET v = %I.v + 100 WHERE EXCLUDED.v = 2',
			tbl, tbl)
		LOOP
			IF l ~ 'Index Only Scan using iso_epq_src_col' THEN
				saw_ios := true;
			END IF;
		END LOOP;
		IF NOT saw_ios THEN
			RAISE EXCEPTION 'expected Index Only Scan on iso_epq_src_col';
		END IF;
		RETURN QUERY EXECUTE format('SELECT id, v FROM %I WHERE id = 1', tbl);
	END $$;
}

setup
{
	SELECT busy FROM sift.table_maintain('iso_epq_sift');
	SELECT busy FROM sift.table_maintain('iso_epq_trig_sift');
}

setup
{
	VACUUM (FREEZE, ANALYZE) iso_epq_src;
}

teardown
{
	DROP TABLE iso_epq_heap, iso_epq_sift, iso_epq_trig_heap, iso_epq_trig_sift, iso_epq_src;
	DROP FUNCTION iso_epq_bu_fn(), iso_epq_bd_fn(), iso_epq_ioss_oc(text);
}

session s1
step s1_repro_a	{ BEGIN; UPDATE iso_epq_heap SET v = v + 10 WHERE id = 1; UPDATE iso_epq_sift SET v = v + 10 WHERE id = 1; }
step s1_repro_b	{ BEGIN; UPDATE iso_epq_heap SET v = v + 10 WHERE id = 2; UPDATE iso_epq_sift SET v = v + 10 WHERE id = 2; }
step s1_repro_t1_h	{ BEGIN; UPDATE iso_epq_trig_heap SET v = v + 10 WHERE id = 1; }
step s1_repro_t1_s	{ BEGIN; UPDATE iso_epq_trig_sift SET v = v + 10 WHERE id = 1; }
step s1_repro_t2_h	{ BEGIN; UPDATE iso_epq_trig_heap SET v = v + 10 WHERE id = 2; }
step s1_repro_t2_s	{ BEGIN; UPDATE iso_epq_trig_sift SET v = v + 10 WHERE id = 2; }
step s1_repro_t3_h	{ BEGIN; UPDATE iso_epq_trig_heap SET v = v + 10 WHERE id = 3; }
step s1_repro_t3_s	{ BEGIN; UPDATE iso_epq_trig_sift SET v = v + 10 WHERE id = 3; }
step s1_commit	{ COMMIT; }

session s2
step s2_reset_a	{ UPDATE iso_epq_heap SET v = 1 WHERE id = 1; UPDATE iso_epq_sift SET v = 1 WHERE id = 1; }
step s2_reset_b	{ UPDATE iso_epq_heap SET v = 0 WHERE id = 2; UPDATE iso_epq_sift SET v = 0 WHERE id = 2; }
step s2_heap_a	{
	WITH skip_oc AS (
		INSERT INTO iso_epq_heap VALUES (1, 1, 'a', 'b', 'c', 'd')
		ON CONFLICT (id) DO UPDATE SET v = iso_epq_heap.v + 1 WHERE iso_epq_heap.v < 0 RETURNING id
	)
	UPDATE iso_epq_heap SET v = iso_epq_heap.v + 1
	WHERE id = 1 AND (SELECT count(*) FROM skip_oc) = 0 RETURNING id, v;
}
step s2_sift_a	{
	WITH skip_oc AS (
		INSERT INTO iso_epq_sift VALUES (1, 1, 'a', 'b', 'c', 'd')
		ON CONFLICT (id) DO UPDATE SET v = iso_epq_sift.v + 1 WHERE iso_epq_sift.v < 0 RETURNING id
	)
	UPDATE iso_epq_sift SET v = iso_epq_sift.v + 1
	WHERE id = 1 AND (SELECT count(*) FROM skip_oc) = 0 RETURNING id, v;
}
step s2_heap_b	{
	WITH skip_upd AS (
		UPDATE iso_epq_heap SET v = v + 1 WHERE id = 2 AND v = 0 RETURNING id
	)
	UPDATE iso_epq_heap SET v = v + 100
	WHERE id = 2 AND (SELECT count(*) FROM skip_upd) = 0 RETURNING id, v;
}
step s2_sift_b	{
	WITH skip_upd AS (
		UPDATE iso_epq_sift SET v = v + 1 WHERE id = 2 AND v = 0 RETURNING id
	)
	UPDATE iso_epq_sift SET v = v + 100
	WHERE id = 2 AND (SELECT count(*) FROM skip_upd) = 0 RETURNING id, v;
}
step s2_heap_sj	{
	UPDATE iso_epq_heap a SET v = a.v + 100
	FROM (VALUES (1), (2)) AS b(k)
	WHERE a.id = 2 AND ((a.v = 0 AND b.k = 1) OR b.k = 2) RETURNING a.id, a.v;
}
step s2_sift_sj	{
	UPDATE iso_epq_sift a SET v = a.v + 100
	FROM (VALUES (1), (2)) AS b(k)
	WHERE a.id = 2 AND ((a.v = 0 AND b.k = 1) OR b.k = 2) RETURNING a.id, a.v;
}
step s2_heap_del {
	WITH skip_del AS (
		DELETE FROM iso_epq_heap WHERE id = 2 AND v = 0 RETURNING id
	)
	UPDATE iso_epq_heap SET v = v + 100
	WHERE id = 2 AND (SELECT count(*) FROM skip_del) = 0 RETURNING id, v;
}
step s2_sift_del {
	WITH skip_del AS (
		DELETE FROM iso_epq_sift WHERE id = 2 AND v = 0 RETURNING id
	)
	UPDATE iso_epq_sift SET v = v + 100
	WHERE id = 2 AND (SELECT count(*) FROM skip_del) = 0 RETURNING id, v;
}
step s2_heap_oc_trig {
	INSERT INTO iso_epq_trig_heap VALUES (1, 1, 'a', 'b', 'c', 'd')
	ON CONFLICT (id) DO UPDATE SET v = iso_epq_trig_heap.v + 1 RETURNING id, v;
}
step s2_sift_oc_trig {
	INSERT INTO iso_epq_trig_sift VALUES (1, 1, 'a', 'b', 'c', 'd')
	ON CONFLICT (id) DO UPDATE SET v = iso_epq_trig_sift.v + 1 RETURNING id, v;
}
step s2_heap_merge_upd {
	MERGE INTO iso_epq_trig_heap t USING (VALUES (2, 5)) AS s(id, d) ON t.id = s.id
	WHEN MATCHED THEN UPDATE SET v = t.v + s.d RETURNING t.id, t.v;
}
step s2_sift_merge_upd {
	MERGE INTO iso_epq_trig_sift t USING (VALUES (2, 5)) AS s(id, d) ON t.id = s.id
	WHEN MATCHED THEN UPDATE SET v = t.v + s.d RETURNING t.id, t.v;
}
step s2_heap_merge_del {
	MERGE INTO iso_epq_trig_heap t USING (VALUES (3)) AS s(id) ON t.id = s.id
	WHEN MATCHED THEN DELETE RETURNING t.id, t.v;
}
step s2_sift_merge_del {
	MERGE INTO iso_epq_trig_sift t USING (VALUES (3)) AS s(id) ON t.id = s.id
	WHEN MATCHED THEN DELETE RETURNING t.id, t.v;
}
step s2_heap_ioss_oc	{ SELECT id, v FROM iso_epq_ioss_oc('iso_epq_heap'); }
step s2_sift_ioss_oc	{ SELECT id, v FROM iso_epq_ioss_oc('iso_epq_sift'); }

# Repro A: ON CONFLICT DO UPDATE WHERE false wCTE + outer UPDATE (heap vs sift parity)
permutation s1_repro_a s2_heap_a s1_commit s2_reset_a s1_repro_a s2_sift_a s1_commit
# Repro B: UPDATE EPQ qual-fail wCTE + outer UPDATE (heap vs sift parity)
permutation s1_repro_b s2_heap_b s1_commit s2_reset_b s1_repro_b s2_sift_b s1_commit
# Self-join EPQ qual-fail on first arm + second arm update (heap vs sift parity)
permutation s2_reset_b s1_repro_b s2_heap_sj s1_commit s2_reset_b s1_repro_b s2_sift_sj s1_commit
# DELETE EPQ qual-fail wCTE + outer UPDATE (heap vs sift parity)
permutation s2_reset_b s1_repro_b s2_heap_del s1_commit s2_reset_b s1_repro_b s2_sift_del s1_commit
# ON CONFLICT DO UPDATE + BEFORE UPDATE trigger under concurrent update (heap vs sift parity)
permutation s1_repro_t1_h s2_heap_oc_trig s1_commit s1_repro_t1_s s2_sift_oc_trig s1_commit
# MERGE WHEN MATCHED UPDATE + BEFORE UPDATE trigger under concurrent update (heap vs sift parity)
permutation s1_repro_t2_h s2_heap_merge_upd s1_commit s1_repro_t2_s s2_sift_merge_upd s1_commit
# MERGE WHEN MATCHED DELETE + BEFORE DELETE trigger under concurrent update (heap vs sift parity)
permutation s1_repro_t3_h s2_heap_merge_del s1_commit s1_repro_t3_s s2_sift_merge_del s1_commit
# EXPLAIN ANALYZE INSERT ... SELECT FROM sift_col Index Only Scan ON CONFLICT DO UPDATE WHERE (heap vs sift parity)
permutation s2_reset_a s1_repro_a s2_heap_ioss_oc s1_commit s2_reset_a s1_repro_a s2_sift_ioss_oc s1_commit
