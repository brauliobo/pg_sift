-- Shared join/anti-join parity, lookup existence-proof checks and dimension setup for col/conn/relocate and col/wbuf/arena/relocate.
CREATE FUNCTION found_run(q text, OUT same boolean, OUT proofs int) LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	a text;
	b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT coalesce(json_agg(t)::text, '''') FROM (' || q || ') t' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(json_agg(t)::text, '''') FROM (' || q || ') t' INTO b;
	SET LOCAL sift.enable_agg = on;
	same := a = b;
	proofs := coalesce(jsonb_path_query_first(p, '$.**."Lookup Existence Proofs"')::text::int, 0);
END $$;

CREATE FUNCTION check_all() RETURNS TABLE (joined boolean, anti boolean, flags_used boolean) LANGUAGE sql AS $$
	SELECT (SELECT same FROM found_run('SELECT count(*), sum(e.amount) FROM ev e JOIN dim d ON d.id = e.dim_id')),
		   (SELECT same FROM found_run('SELECT count(*) FROM ev e WHERE NOT EXISTS (SELECT 1 FROM dim d WHERE d.id = e.dim_id)')),
		   (SELECT proofs > 0 FROM found_run('SELECT count(*), sum(e.amount) FROM ev e JOIN dim d ON d.id = e.dim_id'))
$$;

CREATE TABLE dim (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
INSERT INTO dim SELECT i, 'l' || i FROM generate_series(1, 500) i;
CREATE INDEX dim_col ON dim USING sift_col (id, label);
