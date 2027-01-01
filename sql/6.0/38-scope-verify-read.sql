-- sift.col_scope_verify reads each key from the scope summary (EXPLAIN "Scope Source"): the count of the key's facts and the sum of the first column of the index, against the join.
-- sift.agg_force stays off and sift.agg_scope on where a test build defines them (a release build has neither, and reads as they are set here): agg_force prices the plain aggregate scan below the scope read, and that scan reads the pairs through its own dimension cache, not the scope index.
CREATE OR REPLACE FUNCTION sift._scope_plan(stmt text, k text) RETURNS jsonb LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
	plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || stmt INTO plan USING k;
	RETURN plan;
END $$;

CREATE OR REPLACE FUNCTION sift._col_scope_unread(stmt text, k text) RETURNS text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
	read text;
BEGIN
	read := jsonb_path_query_first(sift._scope_plan(stmt, k), '$.**."Scope Source"') #>> '{}';
	IF read = 'Join' THEN RETURN 'the scope read join (the summary is not exact for the snapshot)'; END IF;
	IF read IS NULL THEN RETURN 'the statement was not planned as a scope read'; END IF;
	RETURN NULL;
END $$;

CREATE OR REPLACE FUNCTION sift._scope_paths(idx regclass, schema_name text, declaration text)
RETURNS TABLE (scope_name text, member_col text, pair_sql text, pool_sql text)
LANGUAGE plpgsql STABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
	clause   text;
	tail     text[];
	m        text[];
	leg      text[];
	rels     text[];
	aa       text[];
	bb       text[];
	preds    text[];
	quals    text[];
	cols     text;
	pred     text;
	rel      regclass;
	ix       regclass;
	ktype    text;
	part     text := '(?:"(?:[^"]|"")+"|[\w$]+)';
	ident    text := part || '(?:\.' || part || ')?';
	leg_re   text := '(' || ident || ')\s*\(\s*(' || part || ')\s*,\s*(' || part || ')\s*\)(?:\s+using\s+(' || ident || '))?';
	body     text;
BEGIN
	-- the clauses are separated by ';' outside double quotes
	FOR clause IN SELECT c[1] FROM regexp_matches(declaration, '(?:[^;"]|"(?:[^"]|"")*")+', 'g') c LOOP
		-- cols(...) and max_multiplicity(...) end the clause in either order, after a blank or the ')' of the last leg; the last leg is never one of them (a relation may be called
		-- cols, and the relation after via is a leg)
		body := btrim(clause);
		LOOP
			tail := regexp_match(body, '^(.*->.*' || leg_re || '.*)(?:cols|max_multiplicity)\s*\((?:[^()"]|"(?:[^"]|"")*")*\)$');
			EXIT WHEN tail IS NULL OR tail[1] !~ '[\s)"]$' OR tail[1] ~ '\mvia\s+$';
			body := btrim(tail[1]);
		END LOOP;
		m := regexp_match(body, '^\s*(' || ident || ')\s*:\s*(' || ident || ')\s*->\s*(.+)$');
		IF m IS NULL THEN RAISE EXCEPTION 'col_scope_verify: cannot read the scope declaration "%"', btrim(clause) USING ERRCODE = 'syntax_error'; END IF;
		-- the legs: (a, b) of each relation with the predicate of its recorded btree: (member, key) of the direct path, and of a joined path (via, key) and (via, member)
		quals := ARRAY[]::text[];
		rels := ARRAY[]::text[]; aa := rels; bb := rels; preds := rels;
		FOR leg IN SELECT regexp_matches(m[3], leg_re, 'g') LOOP
			rel := to_regclass(CASE WHEN cardinality(parse_ident(leg[1])) > 1 THEN leg[1] ELSE quote_ident(schema_name) || '.' || leg[1] END);
			ix  := to_regclass(CASE WHEN leg[4] IS NULL THEN NULL WHEN cardinality(parse_ident(leg[4])) > 1 THEN leg[4] ELSE quote_ident(schema_name) || '.' || leg[4] END);
			SELECT pg_get_expr(bx.indpred, bx.indrelid) INTO pred
			FROM pg_depend d JOIN pg_index bx ON bx.indexrelid = d.refobjid
			WHERE d.objid = idx AND d.refclassid = 'pg_class'::regclass AND bx.indrelid = rel AND bx.indnatts = 2
			  AND (ix IS NULL OR bx.indexrelid = ix)
			  AND (SELECT array_agg(attname::text ORDER BY attname) FROM pg_attribute WHERE attrelid = rel AND attnum = ANY (bx.indkey::int2[]))
				  = (SELECT array_agg(u ORDER BY u COLLATE "C") FROM unnest(ARRAY[(parse_ident(leg[2]))[1], (parse_ident(leg[3]))[1]]) u)
			ORDER BY bx.indisunique DESC, bx.indexrelid LIMIT 1;
			rels := rels || rel::text; aa := aa || leg[2]; bb := bb || leg[3];
			preds := preds || coalesce(pred, 'true');
			-- the columns of the predicate carry the alias of their relation, where two relations of the statement may share a name
			cols := (SELECT string_agg(regexp_replace(quote_ident(attname), '([.^$|*+?(){}\[\]\\])', '\\\1', 'g'), '|') FROM pg_attribute WHERE attrelid = rel AND attnum > 0 AND NOT attisdropped);
			quals := quals || regexp_replace(coalesce(pred, 'true'), '(?<![\w."])(' || cols || ')(?![\w"(])', '{alias}.\1', 'g');
		END LOOP;
		SELECT format_type(atttypid, atttypmod) INTO ktype FROM pg_attribute WHERE attrelid = rels[1]::regclass AND attname = (parse_ident(bb[1]))[1];
		IF array_length(rels, 1) = 1 THEN
			pair_sql := format('SELECT p.%s FROM %s p WHERE p.%s = $1::%s AND %s', aa[1], rels[1], bb[1], ktype, replace(quals[1], '{alias}', 'p'));
			pool_sql := format('SELECT %s::text FROM %s WHERE %s', bb[1], rels[1], preds[1]);
		ELSIF array_length(rels, 1) = 3 THEN
			pair_sql := format('SELECT p.%s FROM %s p WHERE p.%s = $1::%s AND %s UNION SELECT v.%s FROM %s g JOIN %s v ON v.%s = g.%s WHERE g.%s = $1::%s AND %s AND %s',
				aa[1], rels[1], bb[1], ktype, replace(quals[1], '{alias}', 'p'), bb[3], rels[2], rels[3], aa[3], aa[2], bb[2], ktype, replace(quals[2], '{alias}', 'g'), replace(quals[3], '{alias}', 'v'));
			pool_sql := format('SELECT %s::text FROM %s WHERE %s UNION SELECT %s::text FROM %s WHERE %s', bb[1], rels[1], preds[1], bb[2], rels[2], preds[2]);
		ELSE
			RAISE EXCEPTION 'col_scope_verify: cannot read the scope declaration "%"', btrim(clause) USING ERRCODE = 'syntax_error';
		END IF;
		scope_name := m[1];
		member_col := m[2];
		RETURN NEXT;
	END LOOP;
END $$;

CREATE OR REPLACE FUNCTION sift.col_scope_verify(index regclass, sample int DEFAULT 10, keys text[] DEFAULT NULL)
RETURNS TABLE (scope text, scope_key text, problem text, scope_rows bigint, join_rows bigint, detail text) LANGUAGE plpgsql STABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
	tbl      regclass;
	schema   text;
	opts     text;
	sig_col  text;
	path record;
	ks       text[];
	k        text;
	stmt     text;
	why      text;
	a        record;
	b        record;
	gucs     text[] := ARRAY['sift.enable_agg', 'sift.agg_force', 'sift.agg_scope'];
	saved    text[];
BEGIN
	-- the first use of the library in a session plans its statement before the planner hook exists: load it first
	PERFORM sift.version();
	saved := ARRAY(SELECT current_setting(g, true) FROM unnest(gucs) WITH ORDINALITY u(g, i) ORDER BY i);
	SELECT x.indrelid::regclass, n.nspname, (SELECT o FROM unnest(c.reloptions) o WHERE o LIKE 'scope=%'),
		   (SELECT quote_ident(attname) FROM pg_attribute WHERE attrelid = x.indrelid AND attnum = x.indkey[0] AND x.indkey[0] > 0 AND atttypid IN ('int2'::regtype, 'int4'::regtype, 'int8'::regtype, 'numeric'::regtype))
	INTO tbl, schema, opts, sig_col
	FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid JOIN pg_am am ON am.oid = c.relam
		 JOIN pg_class t ON t.oid = x.indrelid JOIN pg_namespace n ON n.oid = t.relnamespace
	WHERE x.indexrelid = col_scope_verify.index AND am.amname = 'sift_col';
	IF tbl IS NULL THEN
		RAISE EXCEPTION 'col_scope_verify: % is not a sift_col index', col_scope_verify.index USING ERRCODE = 'wrong_object_type';
	END IF;
	IF opts IS NULL OR substr(opts, 7) = 'off' THEN
		RAISE EXCEPTION 'col_scope_verify: % has no scope', col_scope_verify.index USING ERRCODE = 'object_not_in_prerequisite_state';
	END IF;
	PERFORM set_config(g, v, true) FROM unnest(gucs, ARRAY['on', 'off', 'on'], saved) u(g, v, s) WHERE s IS NOT NULL;
	FOR path IN SELECT * FROM sift._scope_paths(col_scope_verify.index, schema, substr(opts, 7)) LOOP
		IF col_scope_verify.keys IS NOT NULL THEN
			ks := col_scope_verify.keys;
		ELSE
			EXECUTE format('SELECT coalesce(array_agg(k), ''{}'') FROM (SELECT t.k FROM (%s) t(k) WHERE t.k IS NOT NULL GROUP BY t.k ORDER BY random() LIMIT $1) s', path.pool_sql)
				INTO ks USING col_scope_verify.sample;
		END IF;
		stmt := format('SELECT count(*) AS n, %s AS sig FROM %s f WHERE f.%s IN (%s)', coalesce(format('sum(f.%s)', sig_col), '0'), tbl, path.member_col, path.pair_sql);
		FOREACH k IN ARRAY ks LOOP
			PERFORM set_config('sift.enable_agg', 'on', true);
			why := sift._col_scope_unread(stmt, k);
			EXECUTE stmt INTO a USING k;
			PERFORM set_config('sift.enable_agg', 'off', true);
			EXECUTE stmt INTO b USING k;
			scope := path.scope_name; scope_key := k;
			IF (a.n, a.sig) IS DISTINCT FROM (b.n, b.sig) THEN
				problem := 'differs'; scope_rows := a.n; join_rows := b.n;
				detail := CASE WHEN a.sig IS DISTINCT FROM b.sig THEN format('sum(%s): %s, the join %s', sig_col, coalesce(a.sig::text, 'none'), coalesce(b.sig::text, 'none')) END;
				RETURN NEXT;
			END IF;
			IF why IS NOT NULL THEN
				problem := 'unverified'; scope_rows := NULL; join_rows := NULL; detail := why;
				RETURN NEXT;
			END IF;
		END LOOP;
	END LOOP;
	PERFORM set_config(g, s, true) FROM unnest(gucs, saved) u(g, s) WHERE s IS NOT NULL;
END $$;

COMMENT ON FUNCTION sift.col_scope_verify(regclass, int, text[]) IS 'Checks the scope summary of a sift_col index against the plain join for a sample of scope keys (or the keys named), in the snapshot of the caller: the count (and the sum of the first column) of the rows of a key differs (problem differs) or the key was not read from the summary (unverified, with the reason); no row: every sampled key equals the join';
