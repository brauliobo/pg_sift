# A REPEATABLE READ transaction of a Format 2 sift_col index with a scope and a projection, and a cursor WITH HOLD that streams an index only scan of it, are held open while another
# session deletes, updates and inserts facts, changes the pairs of the scope, and runs the maintenance: VACUUM (compaction), a forced merge and a refresh of the scope. Every read of the
# transaction after the maintenance (the heap, the scope aggregate, the index only scan) answers what its snapshot answered first, the cursor returns the rows of its snapshot exactly once,
# in the transaction and after its COMMIT, a statement after the transaction sees the changes, and the check of the index finds nothing.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_ch_p (dim_a_id int, group_id int, PRIMARY KEY (dim_a_id, group_id));
	INSERT INTO iso_ch_p SELECT m, 1 + m % 4 FROM generate_series(1, 200) m;
	CREATE INDEX iso_ch_p_j ON iso_ch_p USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid');
	CREATE TABLE iso_ch_f (id int PRIMARY KEY, dim_a_id int, v int, pad text) WITH (autovacuum_enabled = off);
	COPY iso_ch_f FROM PROGRAM 'seq 1 20000 | while read -r g; do printf "%s\t%s\t%s\t%032d\n" "$g" "$((1 + g % 200))" "$((g % 10))" "$g"; done' WITH (FREEZE);
	CREATE INDEX iso_ch_f_c ON iso_ch_f USING sift_col (id, dim_a_id, v) WITH (scope = 'group_id: dim_a_id -> iso_ch_p(dim_a_id, group_id)', key_order = 'id');
	-- the answer of one plan: heap (no index), agg (the scope aggregate forced), ios (the index only scan)
	CREATE FUNCTION iso_ch_q(mode text) RETURNS text LANGUAGE plpgsql AS $$
	DECLARE a text; b text;
	BEGIN
		PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		PERFORM set_config('sift.enable_agg', CASE WHEN mode = 'agg' THEN 'on' ELSE 'off' END, true);
		PERFORM set_config('sift.agg_force', CASE WHEN mode = 'agg' THEN 'on' ELSE 'off' END, true);
		PERFORM set_config('enable_indexscan', CASE WHEN mode = 'heap' THEN 'off' ELSE 'on' END, true);
		PERFORM set_config('enable_indexonlyscan', CASE WHEN mode = 'heap' THEN 'off' ELSE 'on' END, true);
		PERFORM set_config('enable_bitmapscan', 'off', true);
		PERFORM set_config('enable_seqscan', CASE WHEN mode = 'heap' THEN 'on' ELSE 'off' END, true);
		SELECT string_agg(v || ':' || n || ':' || s, ',' ORDER BY v) INTO a FROM (SELECT f.v, count(*) AS n, sum(f.id) AS s FROM iso_ch_f f JOIN iso_ch_p p ON p.dim_a_id = f.dim_a_id
			WHERE p.group_id = 2 GROUP BY f.v) q;
		SELECT count(*) || ':' || sum(id) INTO b FROM iso_ch_f WHERE dim_a_id < 100;
		RETURN a || '|' || b;
	END $$;
	-- fetch n rows of the cursor: how many came and the sum of their ids
	CREATE FUNCTION iso_ch_fetch(n int, OUT got int, OUT ids bigint) LANGUAGE plpgsql AS $$
	DECLARE c refcursor := 'iso_ch_cur'; r record;
	BEGIN
		got := 0;
		ids := 0;
		FOR i IN 1..n LOOP
			FETCH c INTO r;
			EXIT WHEN NOT FOUND;
			got := got + 1;
			ids := ids + r.id;
		END LOOP;
	END $$;
}

setup
{
	VACUUM (FREEZE, ANALYZE) iso_ch_f, iso_ch_p;
}

setup
{
	CREATE INDEX by_v ON iso_ch_f USING sift_proj (v, id) WITH (base = 'iso_ch_f_c');
}

teardown
{
	DROP TABLE iso_ch_f, iso_ch_p;
	DROP FUNCTION iso_ch_q(text);
	DROP FUNCTION iso_ch_fetch(int);
}

session r
setup		{ CREATE TEMP TABLE iso_ch_seen (step text, mode text, answer text); }
step rbegin	{
	BEGIN ISOLATION LEVEL REPEATABLE READ;
	INSERT INTO iso_ch_seen SELECT 'first', m, iso_ch_q(m) FROM unnest(ARRAY['heap', 'agg', 'ios']) m;
	SELECT count(DISTINCT answer) AS answers FROM iso_ch_seen;
}
step rcursor	{
	SET enable_seqscan = off;
	SET enable_bitmapscan = off;
	SET max_parallel_workers_per_gather = 0;
	DECLARE iso_ch_cur CURSOR WITH HOLD FOR SELECT id FROM iso_ch_f WHERE dim_a_id < 100;
	RESET enable_seqscan;
	RESET enable_bitmapscan;
	RESET max_parallel_workers_per_gather;
	INSERT INTO iso_ch_seen SELECT 'fetch', NULL, got || ':' || ids FROM iso_ch_fetch(2500);
}
step rplan	{
	SET enable_seqscan = off;
	SET enable_bitmapscan = off;
	SET max_parallel_workers_per_gather = 0;
	EXPLAIN (COSTS OFF) SELECT id FROM iso_ch_f WHERE dim_a_id < 100;
	RESET enable_seqscan;
	RESET enable_bitmapscan;
	RESET max_parallel_workers_per_gather;
}
step rsame	{ SELECT m AS mode, iso_ch_q(m) = (SELECT answer FROM iso_ch_seen WHERE step = 'first' AND mode = m) AS as_first FROM unnest(ARRAY['heap', 'agg', 'ios']) m; }
step rfetch	{ INSERT INTO iso_ch_seen SELECT 'fetch', NULL, got || ':' || ids FROM iso_ch_fetch(2500); }
step rcommit	{ COMMIT; }
step rrest	{
	INSERT INTO iso_ch_seen SELECT 'fetch', NULL, got || ':' || ids FROM iso_ch_fetch(1000000);
	CLOSE iso_ch_cur;
	SELECT sum(split_part(answer, ':', 1)::int) || ':' || sum(split_part(answer, ':', 2)::bigint) = (SELECT split_part(answer, '|', 2) FROM iso_ch_seen WHERE step = 'first' AND mode = 'heap')
		AS cursor_as_snapshot FROM iso_ch_seen WHERE step = 'fetch';
}
step rnew	{ SELECT m AS mode, iso_ch_q(m) = (SELECT answer FROM iso_ch_seen WHERE step = 'first' AND mode = m) AS as_first FROM unnest(ARRAY['heap', 'agg', 'ios']) m; }
step ragree	{ SELECT count(DISTINCT iso_ch_q(m)) AS answers FROM unnest(ARRAY['heap', 'agg', 'ios']) m; }

session w
step wdml	{
	DELETE FROM iso_ch_f WHERE id % 7 = 0;
	UPDATE iso_ch_f SET v = v + 1, dim_a_id = 1 + (dim_a_id + 50) % 200 WHERE id % 11 = 0;
	INSERT INTO iso_ch_f SELECT g, 1 + g % 200, g % 10, md5(g::text) FROM generate_series(20001, 21000) g;
	DELETE FROM iso_ch_p WHERE group_id = 2 AND dim_a_id % 3 = 0;
	INSERT INTO iso_ch_p SELECT m, 2 FROM generate_series(1, 200, 5) m ON CONFLICT DO NOTHING;
}
step wvacuum	{ VACUUM iso_ch_f, iso_ch_p; }
step wmerge	{ SELECT sift.merge('iso_ch_f_c', true) >= 0 AS merged; }
step wrefresh	{ SELECT remaining FROM sift.col_refresh('iso_ch_f_c'); }
step wcheck	{ SELECT count(*) AS problems FROM sift.check('iso_ch_f_c', true); }

permutation rbegin rcursor rplan wdml wvacuum rsame rfetch wmerge wrefresh wvacuum rsame rfetch wcheck rcommit wvacuum rrest rnew ragree wcheck
