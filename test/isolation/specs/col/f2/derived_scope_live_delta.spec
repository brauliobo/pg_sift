# requires: col
setup
{
	SET sift.async_maintenance = off;
	CREATE TABLE dim_pairs (member int, owner_id int, PRIMARY KEY (member, owner_id));
	INSERT INTO dim_pairs VALUES (1,1);
	CREATE TABLE facts (id int PRIMARY KEY, member int, day date, amount int);
	INSERT INTO facts SELECT i, 1, date '2025-03-01', 1 FROM generate_series(1,512) i;
	CREATE INDEX facts_base ON facts USING sift_col (id, member, day, amount)
		WITH (key_order = 'id', track_changes = 'ctid', preagg = 'off');
	CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
		WITH (pairs = 'dim_pairs(member, owner_id)', measures = 'amount');
	CREATE FUNCTION scope_total() RETURNS bigint LANGUAGE plpgsql AS $$
	DECLARE
		q text := 'SELECT sum(amount) FROM facts WHERE member IN (SELECT member FROM dim_pairs WHERE owner_id = 1)';
		plan jsonb;
		total bigint;
	BEGIN
		EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO plan;
		IF plan->0->'Plan'->>'Scope Source' IS DISTINCT FROM 'Stored summary' THEN
			RAISE EXCEPTION 'expected stored summary';
		END IF;
		EXECUTE q INTO total;
		RETURN total;
	END $$;
}
teardown
{
	DROP FUNCTION scope_total();
	DROP TABLE facts, dim_pairs;
}
session reader
setup { SET sift.agg_force = on; SET sift.async_maintenance = off; }
step begin_read { BEGIN ISOLATION LEVEL REPEATABLE READ; }
step before_update { SELECT scope_total(); }
step old_snapshot { SELECT scope_total(); }
step finish_read { COMMIT; }
step begin_new { BEGIN; }
step new_snapshot { SELECT scope_total(); }
step finish_new { COMMIT; }
session writer
setup { SET sift.async_maintenance = off; }
step change { UPDATE facts SET amount = 11 WHERE id = 1; }
permutation begin_read before_update change old_snapshot finish_read begin_new new_snapshot finish_new
