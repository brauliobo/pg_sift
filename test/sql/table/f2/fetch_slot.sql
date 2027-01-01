-- Format 2: tuple_fetch_row_version copies the slot, so a later fetch that resets the row context leaves the first row's wide text and jsonb intact.
-- UPDATE ... RETURNING and BEFORE/AFTER UPDATE triggers read those values after another row is fetched.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;

CREATE FUNCTION fetch_owned(regclass, tid, tid) RETURNS bool STRICT LANGUAGE C AS 'pg_sift', 'sift_test_fetch_slot_owned';
CREATE TABLE fs (id int PRIMARY KEY, v int, body text, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO fs SELECT i, 0, repeat(md5(i::text), 400), jsonb_build_object('body', repeat(md5(i::text), 400)) FROM generate_series(1, 8) i;
VACUUM fs;

SELECT fetch_owned('fs', a.ctid, b.ctid) AS first_row_kept
FROM fs a, fs b WHERE a.id = 1 AND b.id = 2;

SELECT current_setting('server_version_num')::int >= 180000 AS pg18 \gset
\if :pg18
UPDATE fs SET v = v + 1 WHERE id = 1
\else
UPDATE fs SET v = fs.v + 1 FROM fs AS old WHERE fs.id = 1 AND old.id = fs.id
\endif
RETURNING old.v, length(old.body) AS body_len, (old.doc->>'body' = old.body) AS doc_matches, old.body = repeat(md5('1'), 400) AS body_matches;

CREATE FUNCTION fs_check() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
	IF OLD.body IS DISTINCT FROM repeat(md5(OLD.id::text), 400) OR OLD.doc->>'body' IS DISTINCT FROM OLD.body THEN
		RAISE EXCEPTION 'wrong old payload for %', OLD.id;
	END IF;
	RETURN NEW;
END $$;
CREATE TRIGGER fs_before BEFORE UPDATE ON fs FOR EACH ROW EXECUTE FUNCTION fs_check();
CREATE TRIGGER fs_after AFTER UPDATE ON fs FOR EACH ROW EXECUTE FUNCTION fs_check();

\if :pg18
UPDATE fs SET v = v + 1 WHERE id = 2
\else
UPDATE fs SET v = fs.v + 1 FROM fs AS old WHERE fs.id = 2 AND old.id = fs.id
\endif
RETURNING old.v, length(old.body) AS body_len, (old.doc->>'body' = old.body) AS doc_matches, old.body = repeat(md5('2'), 400) AS body_matches;

SELECT id, v, length(body) AS body_len, doc->>'body' = body AS doc_matches FROM fs WHERE id IN (1, 2) ORDER BY id;

DROP TABLE fs;
DROP FUNCTION fs_check(), fetch_owned(regclass, tid, tid);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
