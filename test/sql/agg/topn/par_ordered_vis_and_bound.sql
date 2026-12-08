-- ORDER BY .. LIMIT over a sift_col index with parallel workers (Parallel Custom Scan (Sift Ordered Scan)): each participant reads the granules it claims as the serial scan reads
-- its parts. A part whose inserts settled before the snapshot, or whose heap pages are all-visible, needs no look at the heap for its rows, and a granule whose zone of the first sort
-- column holds no row better than the K-th best the participant has is not read. The rows are those of the serial scan and of the plan without the extension, with deleted, updated
-- and inserted rows (not yet vacuumed), NULLs first and last, ASC and DESC, and an OFFSET; the heap is looked at for the changed rows only, and granules are left out.
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE events (id int, entity_id int, event_date int, pad text) WITH (autovacuum_enabled = false);
-- each granule holds a narrow range of event_date, the granules in no order of it; 400000 rows are 49 granules: enough for four workers to claim several each and leave most out
INSERT INTO events SELECT i, i % 97, CASE WHEN i % 49999 = 0 THEN NULL ELSE ((i / 8192) * 31 % 49) * 20000 + (hashint4(i) & 2147483647) % 20000 END, repeat('x', 64) FROM generate_series(1, 400000) i;
CREATE INDEX events_i ON events USING sift_col (id, entity_id, event_date);
VACUUM (FREEZE, ANALYZE) events;

SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

CREATE FUNCTION par_chk(q text, max_vet int) RETURNS TABLE (same bool, node text, vet_ok bool, pruned bool, workers_launched bool) LANGUAGE plpgsql AS $$
DECLARE pl text; par text; ser text; off text; vet bigint := 0; scanned bigint;
	rows text := 'SELECT string_agg(x::text, '','' ORDER BY ord) FROM (SELECT row_number() OVER () AS ord, * FROM (%s) r) x';
	explain text := 'EXPLAIN (ANALYZE, VERBOSE, COSTS off, TIMING off, SUMMARY off) ' || q;
	total bigint := (SELECT ceil(count(*) / 8192.0) FROM events);
	worker_limit text := current_setting('max_parallel_workers');
BEGIN
	node := 'none';
	workers_launched := false;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL max_parallel_workers_per_gather = 4;
	FOR pl IN EXECUTE explain LOOP
		IF pl ~ 'Custom Scan \(Sift' THEN node := substring(pl from '(Parallel Custom Scan \(Sift [A-Za-z -]+\)|Custom Scan \(Sift [A-Za-z -]+\))'); END IF;
		IF pl ~ 'Workers Launched: [1-9]' THEN workers_launched := true; END IF;
		IF pl ~ 'rows checked against heap' THEN vet := vet + substring(pl from '([0-9]+) rows checked against heap')::bigint; END IF;
	END LOOP;
	EXECUTE format(rows, q) INTO par;
	-- Each participant builds its own bound, so granule claims make the pruning count schedule-dependent.
	SET LOCAL max_parallel_workers = 0;
	FOR pl IN EXECUTE explain LOOP
		IF pl ~ 'Granules: [0-9]+ scanned' THEN scanned := substring(pl from 'Granules: ([0-9]+) scanned')::bigint; END IF;
	END LOOP;
	PERFORM set_config('max_parallel_workers', worker_limit, true);
	SET LOCAL max_parallel_workers_per_gather = 0;
	EXECUTE format(rows, q) INTO ser;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format(rows, q) INTO off;
	same := par IS NOT DISTINCT FROM ser AND ser IS NOT DISTINCT FROM off;
	vet_ok := vet <= max_vet;
	pruned := scanned * 2 < total;
	RETURN NEXT;
END $$;

CREATE TABLE shapes (n serial, q text);
INSERT INTO shapes (q) VALUES
	('SELECT id, event_date FROM events ORDER BY event_date DESC, id DESC LIMIT 20'),
	('SELECT id, event_date FROM events ORDER BY event_date DESC NULLS LAST, id DESC LIMIT 20'),
	('SELECT id, event_date FROM events ORDER BY event_date, id LIMIT 20'),
	('SELECT id, event_date FROM events ORDER BY event_date NULLS FIRST, id LIMIT 20'),
	('SELECT id, event_date FROM events ORDER BY event_date DESC, id DESC LIMIT 20 OFFSET 15'),
	('SELECT id, entity_id, event_date FROM events WHERE entity_id = 5 ORDER BY event_date DESC, id DESC LIMIT 20');

-- frozen: no row needs the heap
SELECT s.n, c.* FROM shapes s, par_chk(s.q, 0) c ORDER BY s.n;

-- deleted, updated and inserted rows the scan has not folded: the best rows change, and only the changed rows are looked at in the heap
DELETE FROM events WHERE id IN (2, 3, 5, 399990, 399991);
UPDATE events SET event_date = event_date + 1000000 WHERE id IN (200000, 300000);
UPDATE events SET event_date = -1000000 - id WHERE id IN (150000, 250000);
INSERT INTO events SELECT 400000 + i, i % 97, CASE WHEN i % 7 = 0 THEN NULL ELSE 2000000 + i END, 'new' FROM generate_series(1, 30) i;
SELECT s.n, c.* FROM shapes s, par_chk(s.q, 64) c ORDER BY s.n;

-- an open transaction sees its own changes
BEGIN;
DELETE FROM events WHERE id IN (400001, 400002, 200000);
INSERT INTO events VALUES (500000, 1, 3000000, 'mine'), (500001, 1, NULL, 'mine');
SELECT s.n, c.* FROM shapes s, par_chk(s.q, 64) c ORDER BY s.n;
ROLLBACK;

SELECT id, event_date FROM events ORDER BY event_date DESC, id DESC LIMIT 12;

DROP FUNCTION par_chk(text, int);
DROP TABLE events, shapes;
DROP EXTENSION pg_sift_helpers;
