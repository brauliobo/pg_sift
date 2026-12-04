-- The dimension a statement keeps is the rows its scan chose: a filter of a parameter of a generic plan, or of a function that is not immutable, gives other rows to the next execution, so
-- each execution reads its own (sift.enable_agg = off gives the answer of the heap).
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE dcf_dim (k int PRIMARY KEY, code text NOT NULL, a int) WITH (autovacuum_enabled = false);
INSERT INTO dcf_dim SELECT i, CASE WHEN i % 2 = 0 THEN 'A' ELSE 'B' END, i % 7 FROM generate_series(0, 199) i;
CREATE TABLE dcf_ev (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = false);
INSERT INTO dcf_ev SELECT i, i % 200, i % 11 FROM generate_series(1, 3000) i;
CREATE INDEX dcf_dim_col ON dcf_dim USING sift_col (k, code, a);
CREATE INDEX dcf_dim_code ON dcf_dim (code, k, a);
CREATE INDEX dcf_ev_col ON dcf_ev USING sift_col (id, k, v) WITH (connect = 'k -> dcf_dim(k)');
VACUUM (FREEZE, ANALYZE) dcf_dim, dcf_ev;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;

CREATE FUNCTION answer(sql text, scan bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text; BEGIN
	PERFORM set_config('sift.enable_agg', scan::text, true);
	EXECUTE 'CREATE TEMP TABLE got ON COMMIT DROP AS ' || sql;
	SELECT string_agg(t::text, ';' ORDER BY t::text) INTO r FROM got t;
	DROP TABLE got;
	RETURN r;
END $$;
CREATE FUNCTION lookup_joined(sql text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; BEGIN
	PERFORM set_config('sift.enable_agg', 'true', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql LOOP
		IF l ~ 'Lookup Joins: dcf_dim' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;

SET plan_cache_mode = force_generic_plan;
PREPARE dcf_q(text) AS SELECT dcf_dim.a, count(*), sum(v) FROM dcf_ev JOIN dcf_dim ON dcf_dim.k = dcf_ev.k WHERE dcf_dim.code = $1 GROUP BY 1;
SELECT lookup_joined('EXECUTE dcf_q(''A'')') AS joined;
SELECT code, n, answer(format('EXECUTE dcf_q(%L)', code), true) = answer(format('EXECUTE dcf_q(%L)', code), false) AS same
FROM (VALUES ('A', 1), ('B', 2), ('A', 3), ('B', 4)) v(code, n) ORDER BY n;
DEALLOCATE dcf_q;
RESET plan_cache_mode;

-- a filter of a stable function: the rows of the dimension follow the setting it reads
SELECT setting, answer(q, true) = answer(q, false) AS same
FROM (VALUES ('A'), ('B'), ('A')) v(setting),
	LATERAL (SELECT set_config('dcf.code', setting, false)) s,
	LATERAL (SELECT $$SELECT dcf_dim.a, count(*) FROM dcf_ev JOIN dcf_dim ON dcf_dim.k = dcf_ev.k WHERE dcf_dim.code = current_setting('dcf.code') GROUP BY 1$$ AS q) x;

RESET enable_seqscan;
RESET enable_bitmapscan;
RESET enable_indexscan;
DROP FUNCTION answer(text, bool), lookup_joined(text);
DROP TABLE dcf_ev, dcf_dim;
