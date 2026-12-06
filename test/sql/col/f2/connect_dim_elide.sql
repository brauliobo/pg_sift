-- A Format 2.0 child connected to its parent (connect = 'fk -> parent(pk)'): a join that only asks for the parent's key leaves the parent out, and a column of the parent's sift_col
-- index is read from its leaves, not its heap, also under unnest. Results match those without Sift Aggregate after updates and deletes of the parent.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO ents SELECT g, 'k' || (g % 5) FROM generate_series(1, 2000) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = 'auto');
CREATE TABLE efacts (id int PRIMARY KEY, entity_id int NOT NULL REFERENCES ents, v int NOT NULL, tags int[] NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO efacts SELECT g, 1 + g % 2000, g % 100, ARRAY[g % 3, g % 7] FROM generate_series(1, 50000) g;
CREATE INDEX efacts_col ON efacts USING sift_col (id, entity_id, v, tags) WITH (connect = 'entity_id -> ents(id)');
VACUUM (FREEZE, ANALYZE) ents, efacts;

CREATE FUNCTION elide_check(q text)
RETURNS TABLE (sift bool, parent_heap_skipped bool, parity_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	diff bigint;
BEGIN
	sift := false;
	parent_heap_skipped := true;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift ' THEN sift := true; END IF;
		IF l ~ 'Scan on ents e' AND l !~ 'never executed' THEN parent_heap_skipped := false; END IF;
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) d;
	DROP TABLE r_on, r_off;
	parity_ok := diff = 0;
	RETURN NEXT;
END $$;

-- the key only: the parent is not read
SELECT * FROM elide_check('SELECT count(*), sum(f.v) FROM efacts f JOIN ents e ON e.id = f.entity_id');
-- a column of the parent: from the leaves of ents_col (Parent Index Leaf Reads), then from the dimension the statement after it keeps
SELECT * FROM elide_check('SELECT e.kind, count(*), sum(f.v) FROM efacts f JOIN ents e ON e.id = f.entity_id GROUP BY e.kind');
SELECT * FROM elide_check('SELECT e.kind, count(*) FROM efacts f JOIN ents e ON e.id = f.entity_id WHERE f.v < 10 GROUP BY e.kind');
SELECT sift, parity_ok FROM elide_check('SELECT e.kind, t, count(*) FROM efacts f JOIN ents e ON e.id = f.entity_id, unnest(f.tags) t GROUP BY e.kind, t');

-- the parent's own updates and deletes, of the transaction and committed
BEGIN;
UPDATE ents SET kind = 'moved' WHERE id % 50 = 0;
DELETE FROM efacts WHERE entity_id % 97 = 0;
DELETE FROM ents WHERE id % 97 = 0;
SELECT * FROM elide_check('SELECT e.kind, count(*), sum(f.v) FROM efacts f JOIN ents e ON e.id = f.entity_id GROUP BY e.kind');
SELECT * FROM elide_check('SELECT count(*), sum(f.v) FROM efacts f JOIN ents e ON e.id = f.entity_id');
COMMIT;
SELECT sift, parity_ok FROM elide_check('SELECT e.kind, count(*), sum(f.v) FROM efacts f JOIN ents e ON e.id = f.entity_id GROUP BY e.kind');
SELECT sift, parity_ok FROM elide_check('SELECT e.kind, t, count(*) FROM efacts f JOIN ents e ON e.id = f.entity_id, unnest(f.tags) t GROUP BY e.kind, t');

DROP TABLE efacts, ents;
DROP FUNCTION elide_check(text);
