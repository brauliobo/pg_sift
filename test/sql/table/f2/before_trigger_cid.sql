-- A BEFORE ROW trigger that writes moves the command counter on: the delete of a row, and the delete an UPDATE that moves a row to a new address leaves behind, belong to the
-- command of the statement, so the trigger of the next row sees the rows the statement already took away as the heap twin does, and a join that reaches a row twice
-- finds it already changed by its own command (skipped, as the heap skips it) rather than by a later one (an error).
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;

CREATE TABLE bt (id int PRIMARY KEY, k int, v int) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE bh (id int PRIMARY KEY, k int, v int);
CREATE TABLE bt_log (tbl text, op text, id int, seen bigint);
INSERT INTO bt SELECT g, g, g FROM generate_series(1, 6) g;
INSERT INTO bh SELECT * FROM bt;
CREATE FUNCTION bt_note() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE format('SELECT count(*) FROM %I WHERE id < 100', TG_TABLE_NAME) INTO n;
	INSERT INTO bt_log VALUES (TG_TABLE_NAME, TG_OP, OLD.id, n);
	RETURN CASE TG_OP WHEN 'DELETE' THEN OLD ELSE NEW END;
END $$;
CREATE TRIGGER bt_before BEFORE UPDATE OR DELETE ON bt FOR EACH ROW EXECUTE FUNCTION bt_note();
CREATE TRIGGER bh_before BEFORE UPDATE OR DELETE ON bh FOR EACH ROW EXECUTE FUNCTION bt_note();

BEGIN;
DELETE FROM bt WHERE id <= 3;
DELETE FROM bh WHERE id <= 3;
UPDATE bt SET id = id + 100 WHERE id >= 4;
UPDATE bh SET id = id + 100 WHERE id >= 4;
SELECT count(*) AS rows, count(*) FILTER (WHERE id > 100) AS moved FROM bt;
SELECT count(*) AS differ FROM ((TABLE bt EXCEPT ALL TABLE bh) UNION ALL (TABLE bh EXCEPT ALL TABLE bt)) d;
COMMIT;
SELECT s.op, s.id, s.seen AS sift_table, h.seen AS heap FROM bt_log s JOIN bt_log h ON h.tbl = 'bh' AND h.op = s.op AND h.id = s.id WHERE s.tbl = 'bt' ORDER BY s.op, s.id;
SELECT count(*) AS differ FROM ((TABLE bt EXCEPT ALL TABLE bh) UNION ALL (TABLE bh EXCEPT ALL TABLE bt)) d;

BEGIN;
DELETE FROM bh USING (VALUES (104), (104), (105)) x(id) WHERE bh.id = x.id;
DELETE FROM bt USING (VALUES (104), (104), (105)) x(id) WHERE bt.id = x.id;
INSERT INTO bt VALUES (7, 7, 7), (8, 8, 8);
INSERT INTO bh VALUES (7, 7, 7), (8, 8, 8);
UPDATE bh SET id = bh.id + 100 FROM (VALUES (7), (7), (8)) x(id) WHERE bh.id = x.id;
UPDATE bt SET id = bt.id + 100 FROM (VALUES (7), (7), (8)) x(id) WHERE bt.id = x.id;
SELECT id FROM bt ORDER BY id;
COMMIT;
SELECT count(*) AS differ FROM ((TABLE bt EXCEPT ALL TABLE bh) UNION ALL (TABLE bh EXCEPT ALL TABLE bt)) d;
SELECT count(*) AS problems FROM sift.check('bt'::regclass, true);
DROP TABLE bt, bh, bt_log;
DROP FUNCTION bt_note();
