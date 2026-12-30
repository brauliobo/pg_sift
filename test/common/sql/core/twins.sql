\set ECHO none
-- Shared by the tests that ask the same query of a heap table and of its sift copies (\ir test/common/sql/core/twins.sql). A query names its table NAME@; twin_make(name, options) copies the heap
-- table NAME to NAME_f1 and NAME_f2 (a heap under a sift_col index of Format 1 and of Format 2). twin(q, kinds) runs q on the heap with sift off and on each copy with sift on:
-- same(rows) or same(SQLSTATE), with a * when sift served the plan, else both answers. The rows compare in the order they come, so a query without ORDER BY sorts itself with sorted := true.
CREATE FUNCTION twin_sift(enabled bool) RETURNS void LANGUAGE sql AS $$
	SELECT set_config(s, enabled::text, true) FROM unnest(ARRAY['sift.enable_agg', 'sift.enable_scan', 'sift.enable_col_scan', 'sift.agg_force']) s
	UNION ALL SELECT set_config('enable_seqscan', (NOT enabled)::text, true) $$;
CREATE FUNCTION twin_name(q text, suffix text) RETURNS text LANGUAGE sql AS $$ SELECT regexp_replace(q, '(\w)@', '\1' || suffix, 'g') $$;
CREATE FUNCTION twin_make(name text, options text, columns text DEFAULT NULL) RETURNS void LANGUAGE plpgsql AS $$
DECLARE fmt int; cols text := coalesce(columns, (SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = name::regclass AND attnum > 0));
BEGIN
	FOREACH fmt IN ARRAY ARRAY[1, 2] LOOP
		PERFORM set_config('sift.test_create_format1', (fmt = 1)::text, true);
		EXECUTE format('CREATE TABLE %1$s_f%2$s (LIKE %1$s) WITH (autovacuum_enabled = false)', name, fmt);
		EXECUTE format('INSERT INTO %1$s_f%2$s SELECT * FROM %1$s', name, fmt);
		EXECUTE format('CREATE INDEX %1$s_f%2$s_col ON %1$s_f%2$s USING sift_col (%3$s) %4$s', name, fmt, cols, CASE WHEN options <> '' AND fmt = 2 THEN 'WITH (' || options || ')' ELSE '' END);
		EXECUTE format('ANALYZE %1$s_f%2$s', name, fmt);
	END LOOP;
END $$;
CREATE FUNCTION twin_answer(q text, sorted bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text[];
BEGIN
	EXECUTE format('SELECT array_agg(t::text %s) FROM (%s) t', CASE WHEN sorted THEN 'ORDER BY t::text COLLATE "C"' ELSE '' END, q) INTO r;
	RETURN coalesce(cardinality(r), 0) || ':' || coalesce(r::text, '');
EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE || ':' || SQLERRM;
END $$;
CREATE FUNCTION twin(q text, sorted bool DEFAULT false, kinds text[] DEFAULT '{f1,f2}') RETURNS text LANGUAGE plpgsql AS $$
DECLARE want text; got text; kind text; out text := '';
BEGIN
	PERFORM twin_sift(false);
	want := twin_answer(twin_name(q, ''), sorted);
	PERFORM twin_sift(true);
	FOREACH kind IN ARRAY kinds LOOP
		got := twin_answer(twin_name(q, '_' || kind), sorted);
		out := out || ' ' || kind || '=' || CASE WHEN got IS NOT DISTINCT FROM want THEN 'same(' || split_part(want, ':', 1) || ')'
				ELSE 'DIFFERENT(want ' || left(want, 300) || ' got ' || left(got, 300) || ')' END
			|| CASE WHEN sift_helpers.plan_text(twin_name(q, '_' || kind)) ~ 'Custom Scan \(Sift|_col' THEN '*' ELSE '' END;
	END LOOP;
	RETURN ltrim(out);
END $$;
-- twin_changed: how many of the queries of the table cases (n, q) no longer have the answer of the heap, after a write or a rebuild; the kinds as above
CREATE FUNCTION twin_changed(kinds text[] DEFAULT '{f1,f2}') RETURNS text LANGUAGE plpgsql AS $$
DECLARE c record; kind text; total int := 0; bad text := ''; want text;
BEGIN
	FOR c IN SELECT n, q FROM cases ORDER BY n LOOP
		PERFORM twin_sift(false);
		want := twin_answer(twin_name(c.q, ''), true);
		PERFORM twin_sift(true);
		FOREACH kind IN ARRAY kinds LOOP
			total := total + 1;
			IF twin_answer(twin_name(c.q, '_' || kind), true) IS DISTINCT FROM want THEN bad := bad || ' ' || kind || ':' || c.n; END IF;
		END LOOP;
	END LOOP;
	RETURN total || ' answers, different:' || coalesce(nullif(bad, ''), ' none');
END $$;
-- twin_run: a statement on the heap and on each copy
CREATE FUNCTION twin_run(stmt text, kinds text[] DEFAULT '{f1,f2}') RETURNS void LANGUAGE plpgsql AS $$
DECLARE s text;
BEGIN FOREACH s IN ARRAY '{""}'::text[] || kinds LOOP EXECUTE twin_name(stmt, CASE WHEN s = '' THEN '' ELSE '_' || s END); END LOOP; END $$;
\set ECHO all
