# READ COMMITTED EvalPlanQual must tombstone the version this command actually replaced.
# A snapshot taken before the wait still names the previous version (already tombstoned) or, when the
# row was inserted by the transaction waited for, no version. The heap and the index then agree on (1, 30).
# requires: col format_pin

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	SET sift.test_create_format1 = on;
	CREATE TABLE events (id int PRIMARY KEY, amount int) WITH (autovacuum_enabled = off);
	INSERT INTO events VALUES (1, 10);
	CREATE INDEX events_amount ON events USING sift_col (id, amount) WITH (track_changes = 'id');
	CREATE TABLE orders (id int PRIMARY KEY, amount int) WITH (autovacuum_enabled = off);
	CREATE INDEX orders_amount ON orders USING sift_col (id, amount) WITH (track_changes = 'id');
	CREATE FUNCTION epq_totals(rel regclass) RETURNS text LANGUAGE plpgsql AS $$
	DECLARE h text; s text; q text := format('SELECT count(*)::text || '','' || sum(amount)::text FROM %s', rel);
	BEGIN
		PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		PERFORM set_config('sift.enable_agg', 'off', true);
		EXECUTE q INTO h;
		PERFORM set_config('sift.enable_agg', 'on', true);
		PERFORM set_config('sift.agg_force', 'on', true);
		EXECUTE q INTO s;
		RETURN h || '|' || s;
	END $$;
}

teardown
{
	DROP TABLE events, orders;
	DROP FUNCTION epq_totals(regclass);
}

session first
step begin_update { BEGIN ISOLATION LEVEL READ COMMITTED; UPDATE events SET amount = 20 WHERE id = 1; }
step begin_insert { BEGIN ISOLATION LEVEL READ COMMITTED; INSERT INTO orders VALUES (1, 10); }
step commit_first { COMMIT; }

session second
step update { UPDATE events SET amount = 30 WHERE id = 1; }
step upsert { INSERT INTO events VALUES (1, 30) ON CONFLICT (id) DO UPDATE SET amount = excluded.amount; }
step conflict { INSERT INTO orders VALUES (1, 30) ON CONFLICT (id) DO UPDATE SET amount = excluded.amount; }

session reader
step events { SELECT epq_totals('events'); }
step orders { SELECT epq_totals('orders'); }

permutation begin_update update commit_first events
permutation begin_update upsert commit_first events
permutation begin_insert conflict commit_first orders
