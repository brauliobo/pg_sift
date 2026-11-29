\set ECHO none
CREATE FUNCTION par_rows(q text, enabled bool) RETURNS text[] LANGUAGE plpgsql AS $$
DECLARE rows text[];
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	EXECUTE format('SELECT coalesce(array_agg(t::text ORDER BY t::text), ''{}'') FROM (%s) t', q) INTO rows;
	RETURN rows;
EXCEPTION WHEN others THEN RETURN ARRAY['ERR ' || SQLSTATE || ' ' || SQLERRM];
END $$;

CREATE FUNCTION check_par(name text, q text) RETURNS TABLE (label text, same bool, node bool, nonempty bool) LANGUAGE plpgsql AS $$
DECLARE a text[] := par_rows(q, true); b text[] := par_rows(q, false); line text; pushed bool := false;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN pushed := true; EXIT; END IF;
	END LOOP;
	RETURN QUERY SELECT name, a = b, pushed, b <> '{}' AND b[1] NOT LIKE 'ERR %';
END $$;
\set ECHO all
