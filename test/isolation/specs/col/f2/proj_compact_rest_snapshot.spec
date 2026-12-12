# A projection sort scan pauses after selecting its served base parts and before scanning the rest of the relation while a concurrent compaction replaces those base parts: the remainder scan
# reads the exact same hydrated manifest snapshot and skips the served parts, returning 20 distinct rows matching the heap instead of emitting compacted rows twice.
# requires: col tam gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;

	CREATE TABLE pr_col (id int, v int) WITH (autovacuum_enabled = off);
	INSERT INTO pr_col SELECT g, g FROM generate_series(1, 1000) g;
	CREATE INDEX pr_col_idx ON pr_col USING sift_col (id, v) WITH (key_order = 'id', preagg = 'off');
	INSERT INTO pr_col SELECT g, g FROM generate_series(1001, 2000) g;

	CREATE TABLE pr_tbl (id int, v int) USING sift_table WITH (autovacuum_enabled = off);
	SELECT sift.table_set_option('pr_tbl', 'key_order', 'id');
	SELECT sift.table_set_option('pr_tbl', 'preagg', 'off');
	COPY pr_tbl FROM PROGRAM 'seq 1 5000 | while read -r g; do printf "%s\t%s\n" "$g" "$g"; done' WITH (FREEZE);
}
setup { VACUUM (FREEZE) pr_col; }
setup { VACUUM (FREEZE) pr_tbl; }
setup
{
	CREATE INDEX pr_col_proj ON pr_col USING sift_proj (v, id) WITH (base = 'pr_col_idx');
	CREATE INDEX pr_tbl_proj ON pr_tbl USING sift_proj (v, id);
	INSERT INTO pr_col SELECT g, g FROM generate_series(2001, 2100) g;
	INSERT INTO pr_tbl SELECT g, g FROM generate_series(5001, 5100) g;
}
setup { VACUUM (FREEZE, ANALYZE) pr_col; }
setup { VACUUM (FREEZE, ANALYZE) pr_tbl; }
setup
{
	INSERT INTO pr_col VALUES (2101, 2101);
	INSERT INTO pr_tbl VALUES (5101, 5101);
	CREATE FUNCTION pr_col_check() RETURNS TABLE(node text, n bigint, ndistinct bigint, parity bool) LANGUAGE plpgsql AS $$
	DECLARE l text; got int[]; ref int[];
	BEGIN
		SET LOCAL enable_seqscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL sift.agg_force = off;
		SET LOCAL max_parallel_workers_per_gather = 0;
		node := 'normal';
		FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) SELECT id FROM pr_col ORDER BY v, id LIMIT 20' LOOP
			IF l ~ 'Custom Scan \(Sift' THEN node := substring(l from 'Custom Scan \((Sift [^)]+)\)'); END IF;
		END LOOP;
		SELECT array_agg(id ORDER BY v, id) INTO got FROM (SELECT v, id FROM pr_col ORDER BY v, id LIMIT 20) q;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_seqscan = on;
		SELECT array_agg(id ORDER BY v, id) INTO ref FROM (SELECT v, id FROM pr_col ORDER BY v, id LIMIT 20) q;
		n := coalesce(array_length(got, 1), 0);
		SELECT count(DISTINCT x) INTO ndistinct FROM unnest(got) x;
		parity := got IS NOT DISTINCT FROM ref;
		RETURN NEXT;
	END $$;
	CREATE FUNCTION pr_tbl_check() RETURNS TABLE(node text, n bigint, ndistinct bigint, parity bool) LANGUAGE plpgsql AS $$
	DECLARE l text; got int[]; ref int[];
	BEGIN
		SET LOCAL sift.agg_force = off;
		SET LOCAL max_parallel_workers_per_gather = 0;
		node := 'normal';
		FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) SELECT id FROM pr_tbl ORDER BY v, id LIMIT 20' LOOP
			IF l ~ 'Custom Scan \(Sift' THEN node := substring(l from 'Custom Scan \((Sift [^)]+)\)'); END IF;
		END LOOP;
		SELECT array_agg(id ORDER BY v, id) INTO got FROM (SELECT v, id FROM pr_tbl ORDER BY v, id LIMIT 20) q;
		SELECT array_agg(id ORDER BY v, id) INTO ref FROM (SELECT v, id FROM pr_tbl ORDER BY v + 0, id LIMIT 20) q;
		n := coalesce(array_length(got, 1), 0);
		SELECT count(DISTINCT x) INTO ndistinct FROM unnest(got) x;
		parity := got IS NOT DISTINCT FROM ref;
		RETURN NEXT;
	END $$;
}

teardown
{
	DROP FUNCTION pr_col_check(), pr_tbl_check();
	DROP TABLE pr_col, pr_tbl;
}

session gate
step hold	{ SELECT pg_advisory_lock(8200 + sift._test_phase('SIFT_F2_GATE_PROJ_SCAN_REST')); }
step release	{ SELECT pg_advisory_unlock(8200 + sift._test_phase('SIFT_F2_GATE_PROJ_SCAN_REST')); }

session reader
setup		{ SET sift.test_create_format1 = off; SET sift.test_phase_gate = 8200; }
step r_col	{ SELECT * FROM pr_col_check(); }
step r_tbl	{ SELECT * FROM pr_tbl_check(); }

session compactor
setup		{ SET sift.test_create_format1 = off; SET sift.async_maintenance = off; }
step c_col	{ SELECT done FROM sift._test_f2_compact('pr_col_idx', 1, NULL, (SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('pr_col_idx', 1, NULL))); }
step c_tbl	{ SELECT sift._test_f2_compact_step('pr_tbl', 1, 1) IN ('done', 'more') AS compacted; }

permutation hold r_col c_col release
permutation hold r_tbl c_tbl release
