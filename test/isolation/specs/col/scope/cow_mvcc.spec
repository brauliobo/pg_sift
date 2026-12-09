# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	CREATE TABLE iso_cow_pairs (member int, scope_key int, PRIMARY KEY (member, scope_key));
	INSERT INTO iso_cow_pairs SELECT i, CASE WHEN i <= 1600 THEN 1 ELSE 2 + i % 2048 END FROM generate_series(1, 12000) i;
	CREATE INDEX iso_cow_pairs_member_scope_key_sift_journal ON iso_cow_pairs USING sift_col (member, scope_key) WITH (track_changes = 'ctid');
	CREATE TABLE iso_cow_facts (id int, member int, happened timestamptz, amount int) WITH (autovacuum_enabled = false);
	INSERT INTO iso_cow_facts SELECT i, i % 12000 + 1, timestamptz '2024-01-01' + i * interval '1 hour', 1 FROM generate_series(1, 120000) i;
	CREATE INDEX iso_cow_idx ON iso_cow_facts USING sift_col (member, happened, id, amount) WITH (scope = 'scope_key: member -> iso_cow_pairs(member, scope_key)');
	CREATE TABLE iso_bridge_facts (id int, member int, amount int) WITH (autovacuum_enabled = false);
	INSERT INTO iso_bridge_facts SELECT i, i % 1000 + 1, 1 FROM generate_series(1, 20000) i;
	CREATE INDEX iso_bridge_idx ON iso_bridge_facts USING sift_col (id, member, amount) WITH (key_order = 'id', scope = 'scope_key: member -> iso_cow_pairs(member, scope_key)');
	CREATE TABLE iso_bridge_summary AS SELECT meta_gen FROM sift._test_f2_scope_dir('iso_bridge_idx');
	CREATE FUNCTION iso_bridged_result() RETURNS boolean LANGUAGE plpgsql AS $$
	DECLARE plan jsonb;
	BEGIN
		EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) SELECT count(*), sum(amount) FROM iso_bridge_facts JOIN iso_cow_pairs USING (member) WHERE scope_key = 1' INTO plan;
		RETURN plan @? '$[0].Plan ? (@."Custom Plan Provider" == "Sift Scope Summary" && @."Summary Coverage" == "Corrected with changes")';
	END;
	$$;
}

teardown
{
	DROP FUNCTION iso_bridged_result();
	DROP TABLE iso_bridge_summary, iso_bridge_facts, iso_cow_facts, iso_cow_pairs;
	DROP EXTENSION pg_sift_test;
}

session reader
setup { SET sift.agg_force = on; }
step begin_read { BEGIN ISOLATION LEVEL REPEATABLE READ; }
step before_edit { SELECT count(*) FROM iso_cow_facts JOIN iso_cow_pairs USING (member) WHERE scope_key = 1; }
step old_snapshot { SELECT count(*) FROM iso_cow_facts JOIN iso_cow_pairs USING (member) WHERE scope_key = 1; }
step writer_xmin
{
	SELECT backend_xmin IS NULL AS released
	FROM pg_stat_activity WHERE application_name = 'scope_cow_writer';
}
step end_read { COMMIT; }
step new_snapshot { SELECT count(*) FROM iso_cow_facts JOIN iso_cow_pairs USING (member) WHERE scope_key = 1; }

step bridge_read { SELECT iso_bridged_result() AS summary_used, count(*) AS rows, sum(amount) AS amount FROM iso_bridge_facts JOIN iso_cow_pairs USING (member) WHERE scope_key = 1; }

session writer
setup { SET sift.async_maintenance = off; SET application_name = 'scope_cow_writer'; }
step add { INSERT INTO iso_cow_facts VALUES (120001, 1, timestamptz '2024-02-01', 1); }
step promote { SELECT sift.col_promote('iso_cow_idx') >= 0 AS promoted; }
step remove_pairs { DELETE FROM iso_cow_pairs WHERE member BETWEEN 100 AND 1299; }
step refresh_summary { SELECT sift._test_f2_scope_refresh('iso_cow_idx') = 1 AS refreshed; }
step reclaim { VACUUM iso_cow_facts; }
step verify_blocks { SELECT count(*) = 0 AS exact FROM sift.check('iso_cow_idx', true); }

step bridge_start { SET sift.dead_rewrite_pct = 5; }
step bridge_remove_first { DELETE FROM iso_bridge_facts WHERE id <= 2000; }
step bridge_compact_first { VACUUM iso_bridge_facts; }
step bridge_check_first { SELECT nrows = 18000 AND level = 2 AS rewritten FROM sift._test_f2_parts('iso_bridge_idx', 1, NULL); }
step bridge_remove_second { DELETE FROM iso_bridge_facts WHERE id <= 4000; }
step bridge_compact_second { VACUUM iso_bridge_facts; }
step bridge_remove_dv { DELETE FROM iso_bridge_facts WHERE id BETWEEN 5000 AND 5500; }
step bridge_check_second
{
	SELECT nrows = 16000 AND level = 2 AND has_dv AND ndead = 501 AS rewritten_with_dv FROM sift._test_f2_parts('iso_bridge_idx', 1, NULL);
	SELECT EXISTS (SELECT 1 FROM iso_bridge_summary JOIN sift._test_f2_scope_dir('iso_bridge_idx') USING (meta_gen)) AS same_summary;
}

permutation begin_read before_edit add promote remove_pairs refresh_summary old_snapshot writer_xmin end_read reclaim new_snapshot verify_blocks
permutation bridge_start bridge_remove_first bridge_compact_first bridge_check_first bridge_remove_second bridge_compact_second bridge_remove_dv bridge_check_second bridge_read
