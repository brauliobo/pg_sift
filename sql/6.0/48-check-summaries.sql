CREATE OR REPLACE FUNCTION sift._check_scopes(idx regclass, lim int)
RETURNS TABLE (problem text, detail text)
LANGUAGE plpgsql STABLE SET search_path = pg_catalog, pg_temp SET timezone = 'UTC'
SET sift.enable_agg = off AS $$
DECLARE
	tbl regclass;
	ns text;
	index_name text;
	derived bool;
	measures text;
	label text;
	declaration text;
	fact_pred text;
	time_col text;
	sums text;
	path record;
	k text;
	metrics text;
	source text;
	buckets text;
	ref jsonb;
	bucket jsonb;
	level int;
	mo date;
	dy date;
	days date[];
	day_plan jsonb;
	day_values jsonb;
	stmt text;
	plan jsonb;
	stored record;
	expected jsonb;
	actual jsonb;
	metric text;
	reported int := 0;
BEGIN
	SELECT x.indrelid, n.nspname, c.relname, am.amname = 'sift_scope',
		   (SELECT option_value FROM pg_options_to_table(c.reloptions) WHERE option_name = 'measures'),
		   pg_get_expr(x.indpred, x.indrelid),
		   CASE WHEN am.amname = 'sift_scope' THEN
			   format('_scope: %I -> %s', a.attname, opt.option_value)
		   ELSE opt.option_value END
	INTO tbl, ns, index_name, derived, measures, fact_pred, declaration
	FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid JOIN pg_am am ON am.oid = c.relam
	JOIN pg_class t ON t.oid = x.indrelid JOIN pg_namespace n ON n.oid = t.relnamespace
	JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = x.indkey[0]
	CROSS JOIN LATERAL pg_options_to_table(c.reloptions) opt
	WHERE x.indexrelid = idx AND ((am.amname = 'sift_col' AND opt.option_name = 'scope')
		OR (am.amname = 'sift_scope' AND opt.option_name = 'pairs'));
	IF declaration IS NULL OR declaration = 'off' OR lim <= 0 THEN RETURN; END IF;

	FOR path IN SELECT * FROM sift._scope_paths(idx, ns, declaration) LOOP
		SELECT (array_agg(quote_ident(a.attname) ORDER BY u.pos)
					FILTER (WHERE a.atttypid IN ('date'::regtype, 'timestamp'::regtype, 'timestamptz'::regtype)))[1],
			   string_agg(format(', sum(f.%I) AS sum_%s', a.attname, a.attnum), '' ORDER BY a.attnum)
					FILTER (WHERE a.atttypid IN ('int2'::regtype, 'int4'::regtype, 'int8'::regtype, 'numeric'::regtype))
		INTO time_col, sums
		FROM pg_index x JOIN pg_attribute a ON a.attrelid = x.indrelid
		LEFT JOIN LATERAL unnest(x.indkey) WITH ORDINALITY u(num,pos) ON u.num = a.attnum
		WHERE x.indexrelid = idx AND a.attnum > 0 AND NOT a.attisdropped AND a.attname <> (parse_ident(path.member_col))[1]
		  AND (u.pos IS NOT NULL OR (derived AND EXISTS (
				SELECT FROM regexp_matches(measures, '(?:^|[,;])\s*("(?:[^"]|"")+"|[\w$]+)\s*(?=[:,;]|$)', 'g') m
				WHERE (parse_ident(m[1]))[1] = a.attname)));

		metrics := format('count(*) AS rows, count(DISTINCT f.%s) AS members%s', path.member_col, sums);
		source := format(' FROM %s f WHERE (%s) AND f.%s IN (%s)', tbl, coalesce(fact_pred, 'true'), path.member_col, path.pair_sql);
		buckets := CASE WHEN time_col IS NULL THEN 'SELECT 3 AS level, NULL::date AS mo, NULL::date AS dy, ' || metrics || source
			ELSE format('SELECT grouping(date_trunc(''month'', f.%1$s)::date, f.%1$s::date) AS level,
				date_trunc(''month'', f.%1$s)::date AS mo, f.%1$s::date AS dy, %2$s %3$s
				GROUP BY GROUPING SETS ((), (date_trunc(''month'', f.%1$s)::date), (f.%1$s::date))
				ORDER BY 1 DESC, 2, 3', time_col, metrics, source) END;
		FOR k IN EXECUTE format('SELECT DISTINCT key FROM (%s) pool(key) WHERE key IS NOT NULL ORDER BY key', path.pool_sql) LOOP
			EXECUTE format('SELECT jsonb_agg(to_jsonb(b) ORDER BY b.level DESC, b.mo, b.dy) FROM (%s) b', buckets)
				INTO ref USING k;
			-- One statement reads every finite day: the summary cannot group distinct members by day, and planning costs more than a day's read.
			days := ARRAY(SELECT (b->>'dy')::date FROM jsonb_array_elements(ref) b
				WHERE b->>'level' = '2' AND isfinite((b->>'dy')::date));
			day_values := NULL;
			IF days <> '{}' THEN
				stmt := format('SELECT d.dy, s.* FROM unnest(%L::date[]) d(dy) CROSS JOIN LATERAL '
					'(SELECT %s%s AND f.%s >= d.dy AND f.%4$s < d.dy + 1) s', days, metrics, source, time_col);
				PERFORM set_config('sift.enable_agg', 'on', true);
				plan := sift._scope_plan(stmt || ' LIMIT 1', k);
				day_plan := jsonb_path_query_first(plan, 'strict $.** ? (exists(@."Scope Source"))');
				IF day_plan->>'Scope Source' = 'Stored summary' THEN
					EXECUTE format('SELECT jsonb_object_agg(to_jsonb(x.dy) #>> ''{}'', to_jsonb(x) - ''dy'') FROM (%s) x', stmt)
						INTO day_values USING k;
				END IF;
				PERFORM set_config('sift.enable_agg', 'off', true);
			END IF;
			FOR bucket IN SELECT * FROM jsonb_array_elements(ref) LOOP
				level := bucket->>'level';
				mo := bucket->>'mo';
				dy := bucket->>'dy';
				CONTINUE WHEN level = 1 AND mo IS NULL;
				label := format('%s=%s %s', path.scope_name, k, CASE level WHEN 3 THEN 'total'
					WHEN 1 THEN 'month ' || mo ELSE 'day ' || coalesce(dy::text, 'NULL') END);
				expected := bucket - ARRAY['level','mo','dy'];
				IF day_values ? (bucket->>'dy') THEN
					plan := day_plan;
					actual := day_values->(bucket->>'dy');
				ELSE
					stmt := 'SELECT ' || metrics || source;
					IF level <> 3 THEN
						IF coalesce(mo, dy) IS NULL THEN
							stmt := stmt || format(' AND f.%s IS NULL', time_col);
						ELSIF NOT isfinite(coalesce(mo, dy)) THEN
							stmt := stmt || format(' AND f.%s = %L', time_col, coalesce(mo, dy));
						ELSE
							stmt := stmt || format(' AND f.%1$s >= %2$L AND f.%1$s < %3$L', time_col, coalesce(mo, dy),
								coalesce((mo + interval '1 month')::date, dy + 1));
						END IF;
					END IF;
					PERFORM set_config('sift.enable_agg', 'on', true);
					plan := sift._scope_plan(stmt, k)->0->'Plan';
					IF plan->>'Scope Source' = 'Stored summary' THEN
						EXECUTE stmt INTO stored USING k;
						actual := to_jsonb(stored);
					END IF;
					PERFORM set_config('sift.enable_agg', 'off', true);
				END IF;
				IF plan->>'Scope Source' = 'Stored summary'
				   AND plan->>'Scope Index' = format('%s (%s)', index_name, (parse_ident(path.scope_name))[1]) THEN
					FOR metric IN SELECT jsonb_object_keys(expected) LOOP
						IF actual->metric IS DISTINCT FROM expected->metric THEN
							problem := 'scope summary differs';
							detail := format('%s %s stored %s expected %s. REINDEX INDEX %s',
								label, CASE WHEN metric LIKE 'sum_%' THEN
									(SELECT format('sum(%I)', attname) FROM pg_attribute WHERE attrelid = tbl AND attnum = substr(metric, 5)::int)
									ELSE metric END, actual->metric, expected->metric, idx);
							RETURN NEXT;
							reported := reported + 1;
							IF reported >= lim THEN RETURN; END IF;
						END IF;
					END LOOP;
				ELSE
					problem := 'scope summary unverified';
					detail := format('%s expected %s, planner used %s', label, idx,
						coalesce(plan->>'Scope Index' || ' via ' || (plan->>'Scope Source'), plan->>'Custom Plan Provider', plan->>'Node Type'));
					RETURN NEXT;
					reported := reported + 1;
					IF reported >= lim THEN RETURN; END IF;
				END IF;
			END LOOP;
		END LOOP;
	END LOOP;
END $$;

DO $$ BEGIN
	IF to_regprocedure('sift.check(regclass, bool, int)') IS NOT NULL THEN
		ALTER FUNCTION sift.check(regclass, bool, int) RENAME TO _check_storage;
	END IF;
	IF to_regprocedure('sift.verify(regclass, bool)') IS NOT NULL THEN
		ALTER FUNCTION sift.verify(regclass, bool) RENAME TO _verify_storage;
	END IF;
END $$;

CREATE OR REPLACE FUNCTION sift._verify_storage(index regclass, heapallindexed bool DEFAULT false) RETURNS void
	AS 'MODULE_PATHNAME', 'sift_verify' LANGUAGE C STRICT VOLATILE;

CREATE OR REPLACE FUNCTION sift.check(index regclass DEFAULT NULL, heapallindexed bool DEFAULT false, max_problems int DEFAULT 100, summaries bool DEFAULT false)
RETURNS TABLE (index regclass, segment bigint, problem text, detail text) LANGUAGE sql VOLATILE SET search_path = pg_catalog, sift, pg_temp AS $$
	-- $1 index, $2 heapallindexed, $3 max_problems (CHECK is a keyword: no qualifying with the function name)
	SELECT r.index, r.segment, r.problem, r.detail
	FROM (SELECT o.oid
		  FROM pg_catalog.pg_class o
		  JOIN pg_catalog.pg_am a ON a.oid = o.relam
		  LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = o.oid
		  WHERE CASE WHEN o.oid = $1 THEN true -- with $2 a table brings its Sift indexes
				ELSE ($1 IS NULL OR ($2 AND i.indrelid = $1))
					 AND a.amname IN ('sift', 'sift_col', 'sift_table', 'sift_proj', 'sift_preagg', 'sift_scope') AND o.relkind IN ('i', 'r', 'm')
					 AND (i.indexrelid IS NULL OR (i.indisvalid AND i.indisready))
					 AND (o.relpersistence <> 't' OR o.relnamespace = pg_catalog.pg_my_temp_schema())
					 AND (o.relpersistence <> 'u' OR NOT pg_catalog.pg_is_in_recovery())
					 AND pg_catalog.has_table_privilege(coalesce(i.indrelid, o.oid), 'MAINTAIN')
				END
		  ORDER BY o.oid) c,
		 LATERAL (
		     SELECT * FROM sift._check(c.oid, $2, $3)
		     UNION ALL
		     SELECT c.oid::regclass, NULL::bigint, s.problem, s.detail
		     FROM sift._check_scopes(c.oid, $3) s WHERE $4
		 ) r
	LIMIT $3
$$;

-- @deprecated sift.check
CREATE OR REPLACE FUNCTION sift.verify(index regclass, heapallindexed bool DEFAULT false, summaries bool DEFAULT false)
RETURNS void LANGUAGE plpgsql STRICT VOLATILE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
	issue record;
BEGIN
	PERFORM sift._verify_storage($1, $2);
	IF summaries THEN
		SELECT * INTO issue FROM sift._check_scopes($1, 1);
		IF FOUND THEN
			RAISE EXCEPTION '%', issue.problem USING DETAIL = issue.detail,
				ERRCODE = CASE WHEN issue.problem = 'scope summary differs' THEN 'XX002' ELSE '55000' END;
		END IF;
	END IF;
END $$;

COMMENT ON FUNCTION sift.check(regclass, bool, int, bool) IS 'Checks Sift objects up to max_problems. heapallindexed checks heap row addresses. summaries compares scope counts, sums and distinct members by visible key, UTC month and day. Needs SELECT on facts and pairs. Reports unverified if the planner skips the summary. Excludes floating sums, list or map measures, groups only in the summary, sift_preagg and embedded preaggregates.';
COMMENT ON FUNCTION sift.verify(regclass, bool, bool) IS 'Deprecated: sift.check. Raises the first problem of the index. summaries also checks scope aggregates against the visible rows.';
