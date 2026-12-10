# DROP INDEX CONCURRENTLY of a track_changes = ctid index must not make a concurrent UPDATE or DELETE open the index after indislive is cleared.
# The row trigger remembers the index; the drop is held on the test gate, after the index is marked dead and before its triggers are removed.
# requires: col gates format_pin

setup
{
	SET sift.test_create_format1 = on;
	CREATE TABLE events (id int PRIMARY KEY, amount int) WITH (autovacuum_enabled = off);
	INSERT INTO events VALUES (1, 10), (2, 20), (3, 30);
	CREATE INDEX events_amount ON events USING sift_col (id, amount) WITH (track_changes = 'ctid');
}

teardown { DROP TABLE events; }

session gate
step lock_drop { SELECT pg_advisory_lock(20983, 9); }
step unlock_drop { SELECT pg_advisory_unlock(20983, 9); }

session ddl
setup { SET sift.test_drop_gate = on; }
step drop_index { DROP INDEX CONCURRENTLY events_amount; }

session writer
step warm_update { UPDATE events SET amount = 15 WHERE id = 1; }
step warm_delete { DELETE FROM events WHERE id = 1; }
step update { UPDATE events SET amount = 25 WHERE id = 2; }
step delete { DELETE FROM events WHERE id = 2; }
step contents { SELECT * FROM events ORDER BY id; }

permutation warm_update lock_drop drop_index update unlock_drop contents
permutation warm_delete lock_drop drop_index delete unlock_drop contents
