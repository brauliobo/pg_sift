-- Regression test for ANY(NULL) crash and PARAM_EXEC ANY(ARRAY(SELECT ...)) / OR zone pruning.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE items (id int NOT NULL, k int NOT NULL, v int NOT NULL);
INSERT INTO items SELECT g, g, g % 97 FROM generate_series(1, 25000) g;
CREATE INDEX items_col ON items USING sift_col (id, k, v) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) items;

CREATE TABLE keys (x int);
INSERT INTO keys VALUES (12000), (20000), (NULL);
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
PREPARE q_topn(int[]) AS SELECT id, k FROM items WHERE k = ANY($1) ORDER BY k, id LIMIT 5;
PREPARE q_stream(int[]) AS SELECT id, count(*) FROM items WHERE k = ANY($1) GROUP BY id;
PREPARE q_win(int[]) AS SELECT id, sum(k) OVER (ORDER BY id) FROM items WHERE k = ANY($1);
PREPARE q_agg(int[]) AS SELECT count(*), sum(v) FROM items WHERE k = ANY($1);
PREPARE q_or(int[]) AS SELECT count(*), sum(v) FROM items WHERE k = ANY($1) OR k = 1;

SELECT arg, same_exec('q_topn', arg) AS same
FROM (VALUES ('NULL'), ('''{}'''), ('ARRAY[10, 20, 30]'), ('ARRAY[NULL, 12000, 20000]')) t(arg)
ORDER BY arg;

SELECT arg, same_exec('q_stream', arg) AS same
FROM (VALUES ('NULL'), ('''{}'''), ('ARRAY[10, 20, 30]'), ('ARRAY[NULL, 12000, 20000]')) t(arg)
ORDER BY arg;

SELECT arg, same_exec('q_win', arg) AS same
FROM (VALUES ('NULL'), ('''{}'''), ('ARRAY[10, 20, 30]'), ('ARRAY[NULL, 12000, 20000]')) t(arg)
ORDER BY arg;

SELECT arg, same_exec('q_agg', arg) AS same
FROM (VALUES ('NULL'), ('''{}'''), ('ARRAY[1, 12000, 20000]')) t(arg)
ORDER BY arg;

SELECT arg, same_exec('q_or', arg) AS same
FROM (VALUES ('NULL'), ('''{}'''), ('ARRAY[12000, 20000]')) t(arg)
ORDER BY arg;

RESET plan_cache_mode;

SELECT name, same_rows(q) AS same
FROM (VALUES
	('param_exec_topn',   'SELECT id, k FROM items WHERE k = ANY(ARRAY(SELECT x FROM keys)) ORDER BY k, id LIMIT 5'),
	('param_exec_stream', 'SELECT id, count(*) FROM items WHERE k = ANY(ARRAY(SELECT x FROM keys)) GROUP BY id'),
	('param_exec_win',    'SELECT id, sum(k) OVER (ORDER BY id) FROM items WHERE k = ANY(ARRAY(SELECT x FROM keys))'),
	('param_exec_agg',    'SELECT count(*), sum(v) FROM items WHERE k = ANY(ARRAY(SELECT x FROM keys))'),
	('param_exec_or',     'SELECT count(*), sum(v) FROM items WHERE k = ANY(ARRAY(SELECT x FROM keys)) OR k = 1')
) t(name, q)
ORDER BY name;

DELETE FROM keys;
SELECT name, same_rows(q) AS same
FROM (VALUES
	('empty_keys_topn',   'SELECT id, k FROM items WHERE k = ANY(ARRAY(SELECT x FROM keys)) ORDER BY k, id LIMIT 5'),
	('empty_keys_stream', 'SELECT id, count(*) FROM items WHERE k = ANY(ARRAY(SELECT x FROM keys)) GROUP BY id'),
	('empty_keys_or',     'SELECT count(*), sum(v) FROM items WHERE k = ANY(ARRAY(SELECT x FROM keys)) OR k = 1')
) t(name, q)
ORDER BY name;

DEALLOCATE ALL;
DROP FUNCTION same_rows(text), same_exec(text, text);
DROP TABLE items, keys;
DROP EXTENSION pg_sift;
