# requires: tam pg18
# skip-reason: RETURNING OLD needs PostgreSQL 18
setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE FUNCTION fetch_owned(regclass, tid, tid) RETURNS bool STRICT LANGUAGE C AS 'pg_sift', 'sift_test_fetch_slot_owned';
	CREATE TABLE fs (id int PRIMARY KEY, v int, body text, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO fs SELECT i, 0, repeat(md5(i::text), 400), jsonb_build_object('body', repeat(md5(i::text), 400)) FROM generate_series(1, 32) i;
	CREATE FUNCTION fs_check() RETURNS trigger LANGUAGE plpgsql AS $$
	BEGIN
		IF OLD.body IS DISTINCT FROM repeat(md5(OLD.id::text), 400) OR OLD.doc->>'body' IS DISTINCT FROM OLD.body THEN
			RAISE EXCEPTION 'wrong old payload for %', OLD.id;
		END IF;
		RETURN NEW;
	END $$;
	CREATE TRIGGER fs_before BEFORE UPDATE ON fs FOR EACH ROW EXECUTE FUNCTION fs_check();
	CREATE TRIGGER fs_after AFTER UPDATE ON fs FOR EACH ROW EXECUTE FUNCTION fs_check();
}
setup { VACUUM fs; }
teardown
{
	DROP TABLE fs;
	DROP FUNCTION fs_check(), fetch_owned(regclass, tid, tid);
}

session writer
step owned { SELECT fetch_owned('fs', a.ctid, b.ctid)::int AS x FROM fs a, fs b WHERE a.id = 1 AND b.id = 2; }
step change { BEGIN; UPDATE fs SET v = v + 1 WHERE id = 1 RETURNING old.v, length(old.body), (old.doc->>'body' = old.body)::int AS y; }
step finish { COMMIT; }

session waiter
step retry { UPDATE fs SET v = v + 10 WHERE id = 1 RETURNING old.v, new.v, length(old.body), (old.doc->>'body' = old.body)::int AS y; }

permutation owned change retry finish
