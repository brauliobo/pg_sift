-- Sift Projection Scan answers a row from the cells of the projection, without the relation, only for a row of a base part the visibility map may answer for
-- (col/f2/agg/proj/sort_ios.c): a part with no column delta, current for the statement, and a page all visible. The rows of the slab are of no base part, and the
-- relation decides them even on pages a VACUUM that left the index alone (INDEX_CLEANUP off) made all visible. The node runs again for each outer row of a LATERAL.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE pv (id int, k int4, v int4);
CREATE INDEX pv_idx ON pv USING sift_col (id, k, v) WITH (key_order = 'id');
INSERT INTO pv SELECT i, ((i::int8 * 7919) % 100003)::int, i % 50 FROM generate_series(1, 4000) i;
VACUUM pv;
CREATE INDEX by_k ON pv USING sift_proj (k, id) WITH (base = 'pv_idx');
-- rows in the slab, with the least keys: the first rows of the order
INSERT INTO pv SELECT 30000 + i, -i, 1 FROM generate_series(1, 40) i;
VACUUM (INDEX_CLEANUP off) pv;
ANALYZE pv;

-- the rows through the projection against the relation's, and what the plan read: the node, whether it ran without the relation and fetched rows of it
CREATE FUNCTION pv_run(q text, h text, OUT rows bigint, OUT agree bool, OUT node text, OUT index_only bool, OUT heap_fetches bigint, OUT source text) LANGUAGE plpgsql AS $$
DECLARE line text; a record; b record;
BEGIN
	index_only := false;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	PERFORM set_config('enable_seqscan', 'false', true);
	PERFORM set_config('enable_bitmapscan', 'false', true);
	PERFORM set_config('enable_material', 'false', true);
	PERFORM set_config('enable_memoize', 'false', true);
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS OFF, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF line ~ 'Sift Projection Scan' THEN node := 'Sift Projection Scan'; END IF;
		IF line ~ '^ *Source: ' THEN source := substring(line FROM 'Source: (.*)'); END IF;
		IF line ~ '^ *Index Only: true' THEN index_only := true; END IF;
		IF line ~ '^ *Heap Fetches: ' THEN heap_fetches := substr(line, position('Heap Fetches: ' IN line) + 14)::bigint; END IF;
	END LOOP;
	EXECUTE 'SELECT count(*), md5(string_agg(w::text, ''|'')) FROM (' || q || ') w' INTO a;
	PERFORM set_config('enable_seqscan', 'true', true);
	PERFORM set_config('enable_indexscan', 'false', true);
	PERFORM set_config('enable_indexonlyscan', 'false', true);
	EXECUTE 'SELECT count(*), md5(string_agg(w::text, ''|'')) FROM (' || h || ') w' INTO b;
	rows := b.count;
	agree := a.count = b.count AND a.md5 IS NOT DISTINCT FROM b.md5;
END $$;

-- the slab rows come first: the relation is read for them, on every run of the LATERAL
SELECT (pv_run('SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k, id LIMIT g) x',
			   'SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k + 0, id LIMIT g) x')).*;
-- rows of the base part only: the cells answer, the relation is not read
SELECT (pv_run('SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv WHERE k >= 0 ORDER BY k, id LIMIT g) x',
			   'SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv WHERE k >= 0 ORDER BY k + 0, id LIMIT g) x')).*;
-- rows deleted and updated since: the order is too far from the projection's, and the relation is sorted for it
DELETE FROM pv WHERE id % 10 = 3;
UPDATE pv SET k = -k - 1000 WHERE id % 10 = 4 AND k < 30000;
VACUUM (INDEX_CLEANUP off) pv;
SELECT (pv_run('SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k, id LIMIT g * 20) x',
			   'SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k + 0, id LIMIT g * 20) x')).*;
-- after a vacuum of the index too: the parts are rebuilt and the cells answer again
VACUUM pv;
SELECT (pv_run('SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k, id LIMIT g * 20) x',
			   'SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k + 0, id LIMIT g * 20) x')).*;

VACUUM FULL pv;
SELECT (pv_run('SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k, id LIMIT g * 20) x',
			   'SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k + 0, id LIMIT g * 20) x')).*;
VACUUM pv;
SELECT (pv_run('SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k, id LIMIT g * 20) x',
			   'SELECT g, x.* FROM generate_series(1, 6) g, LATERAL (SELECT id, k FROM pv ORDER BY k + 0, id LIMIT g * 20) x')).*;

DROP FUNCTION pv_run(text, text);
DROP TABLE pv;
