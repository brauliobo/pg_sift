-- Wide multi-string_agg serial spill and parallel export/merge parity.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET hash_mem_multiplier = 1;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE items (
	id int,
	set_id int,
	label_a text,
	label_b text,
	body text,
	title text,
	label text
) WITH (autovacuum_enabled = false);

INSERT INTO items
SELECT i, i % 100,
       'ka_' || (i % 100)::text || '_' || repeat('a', 64),
       'kb_' || (i % 100)::text || '_' || repeat('b', 64),
       repeat('x_' || (i % 100)::text || '_', 60),
       repeat('y_' || (i % 100)::text || '_', 60),
       repeat('z_' || (i % 100)::text || '_', 60)
FROM generate_series(1, 3000) i;

CREATE INDEX items_col ON items USING sift_col (id, set_id, label_a, label_b, body, title, label);
VACUUM (FREEZE, ANALYZE) items;

CREATE FUNCTION wide_case(q text) RETURNS TABLE (spilled bool, rows bigint, differ bigint) LANGUAGE plpgsql AS $$
DECLARE l text; sp bool := false;
BEGIN
	DROP TABLE IF EXISTS got_wide;
	DROP TABLE IF EXISTS want_wide;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		sp := sp OR l ~ 'I/O and Memory: .* [1-9][0-9]* spills?';
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE got_wide AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE want_wide AS ' || q;
	SET LOCAL sift.enable_agg = on;
	RETURN QUERY SELECT sp, (SELECT count(*) FROM got_wide),
		(SELECT count(*) FROM ((TABLE got_wide EXCEPT ALL TABLE want_wide) UNION ALL (TABLE want_wide EXCEPT ALL TABLE got_wide)) d);
END $$;

SET sift.agg_force = on;
SET work_mem = '64kB';

SELECT * FROM wide_case($q$
	SELECT label_a, label_b,
	       md5(string_agg(body, '|')) AS b_md5,
	       md5(string_agg(title, ',')) AS t_md5,
	       md5(string_agg(label, ':')) AS l_md5,
	       length(min(body)) AS min_len,
	       length(max(title)) AS max_len
	FROM items GROUP BY label_a, label_b
$q$);

SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET parallel_leader_participation = off;
SET max_parallel_workers_per_gather = 2;
SET sift.test_agg_par_min_rows = 0;

SELECT (SELECT count(*) FROM items WHERE set_id = 0) AS grp0_rows;
SELECT * FROM wide_case($q$
	SELECT set_id,
	       md5(string_agg(body, '|')) AS b_md5,
	       md5(string_agg(title, ',')) AS t_md5,
	       md5(string_agg(label, ':')) AS l_md5
	FROM items GROUP BY set_id
$q$);

DROP FUNCTION wide_case(text);
DROP TABLE IF EXISTS got_wide, want_wide, items;
DROP EXTENSION pg_sift;
