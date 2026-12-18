-- Self-checking helpers for the isolation specs, loaded by scripts/run/isolation.sh
-- after test/sql/bm25/reference.sql. Steps print only booleans, so the expected
-- output does not depend on sift internals.

-- Drains up to n rows of cursor cur (columns id [, score]) into the session's
-- temp table fetched(n serial, id int, score real); returns the rows read
CREATE FUNCTION iso_fetch(cur refcursor, n int) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
	r record;
	i int := 0;
BEGIN
	WHILE i < n LOOP
		FETCH cur INTO r;
		EXIT WHEN NOT FOUND;
		INSERT INTO pg_temp.fetched (id, score) VALUES (r.id, (to_jsonb(r) ->> 'score')::real);
		i := i + 1;
	END LOOP;
	RETURN i;
END $$;

-- The drained rows are exactly the reference matches under the current
-- snapshot, without duplicates, in non-increasing score order
CREATE FUNCTION iso_cursor_ok(tbl regclass, q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	ref int[];
BEGIN
	EXECUTE format('SELECT array_agg(id ORDER BY id) FROM %s WHERE sift_ref.match(body, %L)', tbl, q) INTO ref;
	RETURN (SELECT array_agg(id ORDER BY id) FROM pg_temp.fetched) IS NOT DISTINCT FROM ref
		AND NOT EXISTS (SELECT 1 FROM pg_temp.fetched a JOIN pg_temp.fetched b ON b.n = a.n + 1 WHERE b.score > a.score);
END $$;

-- An index scan (seq scan disabled) returns exactly the reference matches
CREATE FUNCTION iso_agree(tbl regclass, q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	plan text;
	got tid[];
	ref tid[];
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	EXECUTE format('EXPLAIN SELECT ctid FROM %s WHERE body @@> %L', tbl, q) INTO plan;
	IF current_setting('iso.mode', true) = 'sift' AND plan LIKE 'Seq Scan%' THEN
		RAISE EXCEPTION 'sift index not used: %', plan;
	END IF;
	EXECUTE format('SELECT array_agg(ctid ORDER BY ctid) FROM %s WHERE body @@> %L', tbl, q) INTO got;
	PERFORM set_config('enable_seqscan', 'on', true);
	EXECUTE format('SELECT array_agg(ctid ORDER BY ctid) FROM %s WHERE sift_ref.match(body, %L)', tbl, q) INTO ref;
	RETURN got IS NOT DISTINCT FROM ref;
END $$;

CREATE FUNCTION iso_verify(idx regclass) RETURNS bool LANGUAGE plpgsql AS $$
BEGIN
	PERFORM sift.verify(idx, true);
	RETURN true;
END $$;

-- Sift Aggregate nodes in the plan of q, and row differences against the normal
-- plan in the statement's snapshot
CREATE FUNCTION iso_dm_check(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	l text;
	nodes int := 0;
	differences bigint;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l LIKE '%Custom Scan (Sift Aggregate)%' THEN nodes := nodes + 1; END IF;
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE iso_dm_on AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE iso_dm_off AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	differences := (SELECT count(*) FROM ((TABLE iso_dm_on EXCEPT TABLE iso_dm_off) UNION ALL (TABLE iso_dm_off EXCEPT TABLE iso_dm_on)) d);
	DROP TABLE iso_dm_on, iso_dm_off;
	RETURN format('%s SiftAgg nodes, %s differences from the normal plan', nodes, differences);
END $$;

-- Sorted row projection of q with aggregate pushdown toggled
CREATE FUNCTION iso_pa_rows(q text, pre bool, push bool) RETURNS text LANGUAGE plpgsql AS $f$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', push::text, true);
	PERFORM set_config('cpu_tuple_cost', '0.5', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE format('SELECT string_agg(x::text, E''\n'' ORDER BY x::text) FROM (%s) x', q) INTO r;
	RETURN r;
END $f$;

-- Classification of how many granules q answered from stored pre-aggregates
CREATE FUNCTION iso_pa_units(q text) RETURNS text LANGUAGE plpgsql AS $f$
DECLARE l text; scanned int; pre int;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('cpu_tuple_cost', '0.5', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		scanned := coalesce(substring(l from 'Granules: (\d+) scanned')::int, scanned);
		pre := coalesce(substring(l from ' (\d+) answered from stored aggregates')::int, pre);
	END LOOP;
	RETURN CASE WHEN pre IS NULL THEN 'no SiftAgg' WHEN pre = 0 THEN 'none' WHEN scanned = 0 THEN 'all' ELSE 'some' END;
END $f$;
