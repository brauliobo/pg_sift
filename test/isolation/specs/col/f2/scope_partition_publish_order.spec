# A compaction of one partition takes its manifest generation and holds on the gate before it publishes. The compaction of another partition waits for
# the lineage lock that the first one holds to the end of its publish, so no newer part reaches the manifest, nor a scope refresh, before the older
# generation does. The refresh after both still finds the first partition changed: the scope covers exactly the parts at its watermark.
# requires: col gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	SET sift.test_limits = 'f2_granule_rows=64';
	CREATE TABLE iso_po_members (member int, grp int, PRIMARY KEY (member, grp));
	INSERT INTO iso_po_members SELECT i, i % 4 FROM generate_series(1, 64) i;
	CREATE TABLE iso_po_facts (id bigint, member int, day date, amount int) WITH (autovacuum_enabled = off);
	CREATE INDEX iso_po_base ON iso_po_facts USING sift_col (id, member, day, amount)
		WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid', scope = 'g: member -> iso_po_members(member, grp)');
	SELECT sift._test_f2_split_many('iso_po_base', 1, NULL, 1, 1000);
	INSERT INTO iso_po_facts SELECT p * 1000 + i, 1 + i % 64, date '2025-01-01' + i % 30, i % 7 FROM generate_series(0, 1) p CROSS JOIN generate_series(1, 256) i;
}

setup { VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) iso_po_facts, iso_po_members; }

setup
{
	SET sift.test_create_format1 = off;
	SET sift.test_limits = 'f2_granule_rows=64';
	CREATE FUNCTION iso_po_settle() RETURNS int LANGUAGE sql AS $$
		SELECT count(*) FROM sift._test_f2_partitions('iso_po_base') p WHERE p.has_slab AND sift._test_f2_slab_flush('iso_po_base', p.part_id, p.key_lo);
		SELECT count(*)::int FROM sift._test_f2_partitions('iso_po_base') p
		CROSS JOIN LATERAL sift._test_f2_compact('iso_po_base', p.part_id, p.key_lo,
			ARRAY(SELECT part_gen FROM sift._test_f2_parts('iso_po_base', p.part_id, p.key_lo) WHERE level = 0)) c
		WHERE p.l0_parts > 0 AND c.done
	$$;
	SELECT iso_po_settle();
}

setup
{
	SET sift.test_create_format1 = off;
	SET sift.test_limits = 'f2_granule_rows=64';
	INSERT INTO iso_po_facts SELECT i, 1 + i % 64, date '2025-01-01' + i % 30, i % 7 FROM generate_series(1300, 1315) i;
	SELECT sift._test_f2_stage_flush('iso_po_base');
	SELECT iso_po_settle();
}

setup
{
	SET sift.test_create_format1 = off;
	SET sift.test_limits = 'f2_granule_rows=64';
	SELECT count(*) AS promoted FROM sift._test_f2_partitions('iso_po_base') p
	CROSS JOIN LATERAL sift._test_f2_parts('iso_po_base', p.part_id, p.key_lo) x
	CROSS JOIN LATERAL sift._test_f2_compact('iso_po_base', p.part_id, p.key_lo, ARRAY[x.part_gen]) c
	WHERE p.key_lo IS NOT NULL AND x.level = 1 AND c.done;
}

setup
{
	SET sift.test_create_format1 = off;
	SET sift.test_limits = 'f2_granule_rows=64';
	SELECT sift._test_f2_scope_refresh('iso_po_base', true) > 0 AS built;
}

setup
{
	CREATE FUNCTION iso_po_covered() RETURNS bool LANGUAGE sql AS $$
		SELECT substring(sift._test_f2_scope_info('iso_po_base', 0) FROM 'parts=([0-9]+)')::int = count(*)
		FROM sift._test_f2_partitions('iso_po_base') p, sift._test_f2_parts('iso_po_base', p.part_id, p.key_lo) x WHERE x.level = 2
	$$;
	CREATE FUNCTION iso_po_same() RETURNS bool LANGUAGE plpgsql AS $$
	DECLARE
		q text := 'SELECT ARRAY(SELECT r::text FROM (SELECT count(*), sum(amount) FROM iso_po_facts
			WHERE member IN (SELECT member FROM iso_po_members WHERE grp = 1)) r)';
		actual text[];
		oracle text[];
	BEGIN
		PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		PERFORM set_config('sift.agg_force', 'on', true);
		EXECUTE q INTO actual;
		PERFORM set_config('sift.enable_agg', 'off', true);
		PERFORM set_config('sift.enable_scan', 'off', true);
		EXECUTE q INTO oracle;
		RETURN actual = oracle;
	END $$;
}

teardown
{
	DROP TABLE iso_po_facts, iso_po_members;
	DROP FUNCTION iso_po_settle(), iso_po_same(), iso_po_covered();
}

session merger
setup	{ SET sift.test_create_format1 = off; SET sift.test_limits = 'f2_granule_rows=64'; SET sift.test_phase_gate = 8300; }
step merge
{
	SELECT c.done FROM (SELECT part_id, key_lo FROM sift._test_f2_partitions('iso_po_base') ORDER BY key_lo NULLS FIRST LIMIT 1 OFFSET 1) p
	CROSS JOIN LATERAL sift._test_f2_compact('iso_po_base', p.part_id, p.key_lo,
		ARRAY(SELECT part_gen FROM sift._test_f2_parts('iso_po_base', p.part_id, p.key_lo) WHERE level = 2)) c;
}

session writer
setup	{ SET sift.test_create_format1 = off; SET sift.test_limits = 'f2_granule_rows=64'; }
step grow
{
	SELECT c.done FROM (SELECT part_id, key_lo FROM sift._test_f2_partitions('iso_po_base') ORDER BY key_lo NULLS FIRST LIMIT 1) p
	CROSS JOIN LATERAL sift._test_f2_compact('iso_po_base', p.part_id, p.key_lo,
		ARRAY(SELECT part_gen FROM sift._test_f2_parts('iso_po_base', p.part_id, p.key_lo) WHERE level = 1)) c;
}

session reader
setup	{ SET sift.test_create_format1 = off; SET sift.test_limits = 'f2_granule_rows=64'; }
step hold	{ SELECT pg_advisory_lock(8300 + sift._test_phase('SIFT_F2_GATE_MANIFEST_BUILT')); }
step refresh	{ SELECT sift._test_f2_scope_refresh('iso_po_base', true) > 0 AS refreshed; }
step release	{ SELECT pg_advisory_unlock(8300 + sift._test_phase('SIFT_F2_GATE_MANIFEST_BUILT')); }
step levels
{
	SELECT x.level, count(*) AS parts FROM sift._test_f2_partitions('iso_po_base') p, sift._test_f2_parts('iso_po_base', p.part_id, p.key_lo) x
	GROUP BY x.level ORDER BY x.level;
}
step same	{ SELECT iso_po_same() AS same; }
step covered	{ SELECT iso_po_covered() AS covered; }
step check	{ SELECT count(*) AS problems FROM sift.check('iso_po_base', true); }

permutation covered hold merge grow refresh release levels refresh covered same check
