# A transaction updates a column no index holds, staging a column delta for a
# row in a part, while another session rewrites that part via VACUUM of rows
# deleted before the transaction began. Observing part generation replacement
# before COMMIT guarantees the writer flushes its staged delta against a stale
# part and relocates the row in the replacement part without crashing or losing
# the update.
# requires: tam

setup
{
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE cd (id bigint, a bigint, b text, c text, d text, e text)
		USING sift_table WITH (autovacuum_enabled = false);
	CREATE TABLE cd_before_parts (part_id bigint, part_gen bigint);
	INSERT INTO cd
	SELECT g, g, repeat('b', 40), repeat('c', 40), repeat('d', 40), repeat('e', 40)
	FROM generate_series(1, 6000) g;
}

setup
{
	DELETE FROM cd WHERE id % 10 >= 3;
}

teardown
{
	DROP TABLE cd, cd_before_parts;
}

session writer
step w_stage	{ BEGIN; UPDATE cd SET b = b || 'x' WHERE id IN (10, 2500, 5000); }
step w_commit	{ COMMIT; }

session maint
step m_snap
{
	TRUNCATE cd_before_parts;
	INSERT INTO cd_before_parts SELECT part_id, part_gen FROM sift.parts('cd');
	SELECT count(*) > 0 AS had_parts FROM cd_before_parts;
}
step m_vacuum	{ VACUUM cd; }
step m_replaced
{
	SELECT count(*) > 0 AS has_parts,
	       count(*) FILTER (WHERE NOT EXISTS (
	           SELECT 1 FROM cd_before_parts b
	           WHERE b.part_id = p.part_id AND b.part_gen = p.part_gen
	       )) > 0 AS replaced_any,
	       count(*) FILTER (WHERE EXISTS (
	           SELECT 1 FROM cd_before_parts b
	           WHERE b.part_id = p.part_id AND b.part_gen = p.part_gen
	       )) = 0 AS replaced_all
	FROM sift.parts('cd') p;
}
step m_verify
{
	SELECT 1 AS alive,
	       (SELECT count(*) FROM cd WHERE right(b, 1) = 'x') AS updated_rows,
	       (SELECT count(*) FROM cd) AS total_rows,
	       (SELECT count(*) FROM sift.check('cd'::regclass)) AS check_issues;
}

permutation m_snap w_stage m_vacuum m_replaced w_commit m_verify
