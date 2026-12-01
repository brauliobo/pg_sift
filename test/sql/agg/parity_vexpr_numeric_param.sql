-- Regression test for numeric column vs $1 or InitPlan PARAM_EXEC plan/exec type invariance.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE items (id int NOT NULL, k int NOT NULL, v numeric, vf numeric(10,2));
INSERT INTO items VALUES
	(1, 0, 50.25, 50.25),
	(2, 0, 100.50, 100.50),
	(3, 1, 200.75, 200.75),
	(4, 1, 'NaN', 'NaN'),
	(5, 2, NULL, NULL),
	(6, 2, -10.00, -10.00);
INSERT INTO items
SELECT g, g % 3, (g % 250) + 0.5, ((g % 250) + 0.5)::numeric(10,2)
FROM generate_series(7, 3000) g;
CREATE INDEX items_col ON items USING sift_col (id, k, v, vf) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) items;

CREATE TABLE keys (k int PRIMARY KEY, v numeric, vf numeric(10,2));
INSERT INTO keys VALUES (1, 100.5, 100.50), (2, 'NaN', 'NaN'), (3, NULL, NULL);
ANALYZE keys;

CREATE FUNCTION same_rows(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_sort', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''') FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.agg_force', 'off', true);
	PERFORM set_config('enable_seqscan', 'on', true);
	PERFORM set_config('enable_sort', 'on', true);
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''') FROM (' || q || ') r' INTO b;
	RETURN a = b;
END $$;

CREATE FUNCTION same_exec(stmt text, arg text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_sort', 'off', true);
	EXECUTE format('CREATE TEMP TABLE r_on ON COMMIT DROP AS EXECUTE %s(%s)', stmt, arg);
	SELECT coalesce(string_agg(r::text, '|' ORDER BY r::text), '') INTO a FROM r_on r;
	DROP TABLE r_on;

	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.agg_force', 'off', true);
	PERFORM set_config('enable_seqscan', 'on', true);
	PERFORM set_config('enable_sort', 'on', true);
	EXECUTE format('CREATE TEMP TABLE r_off ON COMMIT DROP AS EXECUTE %s(%s)', stmt, arg);
	SELECT coalesce(string_agg(r::text, '|' ORDER BY r::text), '') INTO b FROM r_off r;
	DROP TABLE r_off;
	RETURN a = b;
END $$;

SET plan_cache_mode = force_generic_plan;
PREPARE q_topn_v(numeric) AS SELECT id, v FROM items WHERE v > $1 ORDER BY id LIMIT 5;
PREPARE q_topn_vf(numeric) AS SELECT id, vf FROM items WHERE vf > $1 ORDER BY id LIMIT 5;
PREPARE q_win_v(numeric) AS SELECT id, sum(k) OVER (ORDER BY id) FROM items WHERE v > $1;
PREPARE q_win_vf(numeric) AS SELECT id, sum(k) OVER (ORDER BY id) FROM items WHERE vf > $1;
PREPARE q_stream_v(numeric) AS SELECT id, count(*) FROM items WHERE v > $1 GROUP BY id;
PREPARE q_agg_v(numeric) AS SELECT k, count(*), sum(v) FROM items WHERE v > $1 GROUP BY k ORDER BY k;
PREPARE q_eq_v(numeric) AS SELECT id, v FROM items WHERE v = $1 ORDER BY id LIMIT 5;

SELECT stmt, arg, same_exec(stmt, arg) AS same
FROM (VALUES ('q_topn_v'), ('q_topn_vf'), ('q_win_v'), ('q_win_vf'), ('q_stream_v'), ('q_agg_v'), ('q_eq_v')) s(stmt),
     (VALUES ('100.5'), ('''NaN'''), ('NULL')) a(arg)
ORDER BY stmt, arg;

RESET plan_cache_mode;

SELECT name, same_rows(q) AS same
FROM (VALUES
	('initplan_v_num',     'SELECT id, v FROM items WHERE v > (SELECT v FROM keys WHERE k = 1) ORDER BY id LIMIT 5'),
	('initplan_v_nan',     'SELECT id, v FROM items WHERE v > (SELECT v FROM keys WHERE k = 2) ORDER BY id LIMIT 5'),
	('initplan_v_eq_nan',  'SELECT id, v FROM items WHERE v = (SELECT v FROM keys WHERE k = 2) ORDER BY id LIMIT 5'),
	('initplan_v_null',    'SELECT id, v FROM items WHERE v > (SELECT v FROM keys WHERE k = 3) ORDER BY id LIMIT 5'),
	('initplan_win_v',     'SELECT id, sum(k) OVER (ORDER BY id) FROM items WHERE v > (SELECT v FROM keys WHERE k = 1) LIMIT 5'),
	('initplan_win_vf_nan','SELECT id, sum(k) OVER (ORDER BY id) FROM items WHERE vf > (SELECT vf FROM keys WHERE k = 2) LIMIT 5'),
	('initplan_vf_num',    'SELECT id, vf FROM items WHERE vf > (SELECT vf FROM keys WHERE k = 1) ORDER BY id LIMIT 5'),
	('initplan_vf_nan',    'SELECT id, vf FROM items WHERE vf > (SELECT vf FROM keys WHERE k = 2) ORDER BY id LIMIT 5'),
	('initplan_vf_eq_nan', 'SELECT id, vf FROM items WHERE vf = (SELECT vf FROM keys WHERE k = 2) ORDER BY id LIMIT 5'),
	('initplan_vf_null',   'SELECT id, vf FROM items WHERE vf > (SELECT vf FROM keys WHERE k = 3) ORDER BY id LIMIT 5')
) t(name, q)
ORDER BY name;

DEALLOCATE ALL;
DROP FUNCTION same_rows(text), same_exec(text, text);
DROP TABLE items, keys;
DROP EXTENSION pg_sift;
