\set ECHO none
-- Shared by the scope tests that run a query with the scope node and with the heap (sift.enable_agg): scope_same(q) says whether the answers agree, whether the plan
-- is the node's, where it read (Scope Source) and how the summary was served (Summary Coverage).
CREATE FUNCTION scope_same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; plan text := ''; l text; read text := '-'; cube text := '-';
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		plan := plan || l;
		IF l LIKE '%Scope Source: %' THEN read := split_part(trim(substr(l, position('Scope Source: ' in l) + 14)), ' (', 1); END IF;
		IF l LIKE '%Summary Coverage: %' THEN cube := split_part(l, 'Summary Coverage: ', 2); END IF;
	END LOOP;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO b;
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' ||
		(CASE WHEN plan ~ 'Custom Scan \(Sift (Scope (Scan|Summary)|Aggregate)\)' THEN 'sift' ELSE 'normal' END) || ' ' || read || ' ' || cube;
END $$;
\set ECHO all
