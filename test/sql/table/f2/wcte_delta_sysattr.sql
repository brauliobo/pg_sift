-- A reader of the command that writes a column delta follows its snapshot, as in heap: the outer query of a wCTE and the other side of a self-join UPDATE read the version before the
-- change, values and system columns alike, and only the row the UPDATE returns names the running command.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE wds (id int, v int) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO wds SELECT g, g * 10 FROM generate_series(1, 3) g;
BEGIN;
WITH u AS (UPDATE wds SET v = v + 1 WHERE id = 1 RETURNING v, xmin = pg_current_xact_id()::xid AS own)
SELECT u.v AS returned_v, u.own AS returned_own, w.v AS read_v, w.xmin = pg_current_xact_id()::xid AS read_own, w.xmax = pg_current_xact_id()::xid AS read_xmax_own
FROM u, wds w WHERE w.id = 1;
UPDATE wds SET v = wds.v + 1 FROM wds w2 WHERE wds.id = 3 AND w2.id = 3
RETURNING wds.v AS new_v, w2.v AS joined_v, w2.xmin = pg_current_xact_id()::xid AS joined_own, wds.xmin = pg_current_xact_id()::xid AS returned_own;
SELECT id, v, xmin = pg_current_xact_id()::xid AS own FROM wds ORDER BY id;
COMMIT;
SELECT id, v FROM wds ORDER BY id;
DROP TABLE wds;
