-- Runtime optional-parameter guard specialization in partition pruning before child initialization.
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';
SET plan_cache_mode = force_generic_plan;

CREATE TEMP TABLE probes (seq int, rack int, tick int, amplitude int) PARTITION BY RANGE (tick);
DO $$
BEGIN
	FOR i IN 0..7 LOOP
		EXECUTE format('CREATE TEMP TABLE wire%s PARTITION OF probes FOR VALUES FROM (%s) TO (%s)', i, i * 8, (i + 1) * 8);
	END LOOP;
END $$;
INSERT INTO probes
SELECT i, CASE WHEN i % 19 <> 0 THEN i % 9 END, i / 512, CASE WHEN i % 23 <> 0 THEN i % 50 END
FROM generate_series(0, 32767) i;
VACUUM (ANALYZE, FREEZE) probes;
DO $$
BEGIN
	FOR i IN 0..7 LOOP
		EXECUTE format('CREATE INDEX wire%s_col ON wire%s USING sift_col (seq, rack, tick, amplitude)', i, i);
	END LOOP;
END $$;

PREPARE optional_mixed(int) AS
	SELECT rack, count(*) AS n, sum(amplitude) FROM probes WHERE $1 IS NULL OR tick = $1 OR rack = 3 GROUP BY rack;
PREPARE optional_key(int) AS
	SELECT rack, count(*) AS n, sum(amplitude) FROM probes WHERE $1 IS NULL OR tick = $1 GROUP BY rack;
PREPARE optional_list(int[]) AS
	SELECT rack, count(*) AS n, sum(amplitude) FROM probes WHERE $1 IS NULL OR tick = ANY($1) GROUP BY rack;
PREPARE plain_key(int) AS
	SELECT rack, count(*) AS n, sum(amplitude) FROM probes WHERE tick = $1 GROUP BY rack;
PREPARE plain_list(int[]) AS
	SELECT rack, count(*) AS n, sum(amplitude) FROM probes WHERE tick = ANY($1) GROUP BY rack;

CREATE TEMP TABLE work (label text, mode text, eh int, er int, children int, n bigint);

DO $$
DECLARE
	c record;
	cmd text;
	pred text;
	j jsonb;
	a jsonb;
	m text;
BEGIN
	FOR c IN SELECT * FROM (VALUES
		('first', 'key', '2'), ('null', 'key', NULL), ('absent', 'key', '99'), ('last', 'key', '63'),
		('edges', 'list', '{2,63,NULL,2}'), ('unfiltered', 'list', NULL), ('empty', 'list', '{}'),
		('null_only', 'list', '{NULL}'), ('single', 'list', '{9}'), ('mixed', 'mixed', '1'), ('again', 'key', '2')
	) v(label, kind, arg) LOOP
		pred := CASE
			WHEN c.kind = 'mixed' THEN 'tick = 1 OR rack = 3'
			WHEN c.arg IS NULL THEN 'TRUE'
			WHEN c.kind = 'key' THEN format('tick = %L::int', c.arg)
			ELSE format('tick = ANY(%L::int[])', c.arg)
		END;
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL sift.enable_scan = off;
		EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS
			SELECT rack, count(*) AS n, sum(amplitude) FROM probes WHERE ' || pred || ' GROUP BY rack' INTO j;
		IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" like_regex "^wire")') THEN
			RAISE EXCEPTION 'invalid reference %', c.label;
		END IF;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.enable_col_scan = on;
		SET LOCAL sift.enable_scan = on;
		FOREACH m IN ARRAY ARRAY['optional', 'plain'] LOOP
			CONTINUE WHEN m = 'plain' AND (c.arg IS NULL OR c.kind = 'mixed');
			cmd := format('EXECUTE %s_%s(%L)', m, c.kind, c.arg);
			FOR i IN 1..2 LOOP
				EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || cmd INTO j;
			END LOOP;
			a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
			IF a IS NULL THEN
				RAISE EXCEPTION 'missing aggregate % %', c.label, m;
			END IF;
			EXECUTE 'CREATE TEMP TABLE got AS ' || cmd;
			IF EXISTS ((TABLE got EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE got)) THEN
				RAISE EXCEPTION 'parity % %', c.label, m;
			END IF;
			INSERT INTO work
			SELECT c.label, m,
				(j #>> '{0,Plan,Shared Hit Blocks}')::int + (j #>> '{0,Plan,Local Hit Blocks}')::int,
				(j #>> '{0,Plan,Shared Read Blocks}')::int + (j #>> '{0,Plan,Local Read Blocks}')::int,
				coalesce((a ->> 'Partitions Considered')::int, 0),
				sum(n)
			FROM got;
			DROP TABLE got;
		END LOOP;
		DROP TABLE wanted;
	END LOOP;
END $$;

DO $$
DECLARE
	excess text;
BEGIN
	IF (SELECT count(*) FROM work) <> 19 OR
		EXISTS (SELECT FROM work WHERE eh + er IS NULL OR
			(label IN ('null', 'unfiltered') AND (n <> 32768 OR children <> 8)) OR
			(label IN ('empty', 'null_only', 'absent') AND n IS NOT NULL) OR
			(label = 'mixed' AND (n <= 512 OR children <> 8)) OR
			(mode = 'plain' AND children <> CASE
				WHEN label IN ('empty', 'null_only', 'absent') THEN 0
				WHEN label = 'edges' THEN 2
				ELSE 1
			END)) OR
		(SELECT count(*) FROM pg_prepared_statements
		 WHERE name IN ('optional_key', 'optional_list', 'plain_key', 'plain_list')
		   AND generic_plans > 4 AND custom_plans = 0) <> 4 THEN
		RAISE EXCEPTION 'invalid runtime pruning or bind controls';
	END IF;
	SELECT string_agg(a.label, ', ' ORDER BY a.label) INTO excess
	FROM work a JOIN work b USING (label)
	WHERE a.mode = 'optional' AND b.mode = 'plain'
	  AND (a.children > b.children OR a.eh + a.er > b.eh + b.er + 4);
	IF excess IS NOT NULL THEN
		RAISE EXCEPTION 'excess optional partition traffic: %', excess;
	END IF;
END $$;

SELECT label, mode, children, n FROM work ORDER BY label, mode;

-- Dual optional range guards and IS NOT NULL guard across rebinds.
PREPARE optional_range(int, int) AS
	SELECT count(*) FROM probes WHERE ($1 IS NULL OR tick >= $1) AND ($2 IS NULL OR tick <= $2);
PREPARE optional_not_null(int) AS
	SELECT count(*) FROM probes WHERE $1 IS NOT NULL OR tick = $1;

CREATE TEMP TABLE extra_checks (label text, children int, got bigint, wanted bigint);
DO $$
DECLARE
	c record;
	j jsonb;
	a jsonb;
	g bigint;
	w bigint;
BEGIN
	FOR c IN SELECT * FROM (VALUES
		('range_hi', 'optional_range(NULL, 7)', 'tick <= 7'),
		('range_lo', 'optional_range(56, NULL)', 'tick >= 56'),
		('range_mid', 'optional_range(16, 23)', 'tick >= 16 AND tick <= 23'),
		('range_all', 'optional_range(NULL, NULL)', 'TRUE'),
		('range_empty', 'optional_range(50, 10)', 'FALSE'),
		('notnull_null', 'optional_not_null(NULL)', 'FALSE'),
		('notnull_val', 'optional_not_null(2)', 'TRUE')
	) v(label, call, pred) LOOP
		SET LOCAL sift.enable_agg = off;
		EXECUTE 'SELECT count(*) FROM probes WHERE ' || c.pred INTO w;
		SET LOCAL sift.enable_agg = on;
		EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) EXECUTE ' || c.call INTO j;
		a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
		IF a IS NULL THEN
			RAISE EXCEPTION 'missing aggregate for %', c.label;
		END IF;
		EXECUTE 'EXECUTE ' || c.call INTO g;
		INSERT INTO extra_checks VALUES (c.label, coalesce((a ->> 'Partitions Considered')::int, 0), g, w);
	END LOOP;
END $$;

SELECT label, children, got = wanted AS parity FROM extra_checks ORDER BY label;

-- Error-order (22012): raising arm in 3-way OR and raising qual before optional array must match PostgreSQL.
PREPARE raise_3way(int[]) AS
	SELECT count(*) FROM probes WHERE $1 IS NULL OR tick = ANY($1) OR 1 / (tick - tick) > 0;
PREPARE raise_before(int[]) AS
	SELECT count(*) FROM probes WHERE (1 / (rack - rack) > 0) AND ($1 IS NULL OR tick = ANY($1));

CREATE TEMP TABLE err_checks (label text, pg_state text, sift_state text);
DO $$
DECLARE
	c record;
	ps text;
	ss text;
	n bigint;
BEGIN
	FOR c IN SELECT * FROM (VALUES
		('3way_null', 'raise_3way(NULL)'),
		('3way_empty', 'raise_3way(''{}'')'),
		('3way_val', 'raise_3way(''{2}'')'),
		('before_empty', 'raise_before(''{}'')'),
		('before_null', 'raise_before(NULL)')
	) v(label, call) LOOP
		ps := '00000';
		BEGIN
			SET LOCAL sift.enable_agg = off;
			EXECUTE 'EXECUTE ' || c.call INTO n;
		EXCEPTION WHEN division_by_zero THEN
			ps := SQLSTATE;
		END;
		ss := '00000';
		BEGIN
			SET LOCAL sift.enable_agg = on;
			EXECUTE 'EXECUTE ' || c.call INTO n;
		EXCEPTION WHEN division_by_zero THEN
			ss := SQLSTATE;
		END;
		INSERT INTO err_checks VALUES (c.label, ps, ss);
	END LOOP;
END $$;

SELECT label, pg_state, sift_state, pg_state = sift_state AS parity FROM err_checks ORDER BY label;

DEALLOCATE optional_mixed;
DEALLOCATE optional_key;
DEALLOCATE optional_list;
DEALLOCATE plain_key;
DEALLOCATE plain_list;
DEALLOCATE optional_range;
DEALLOCATE optional_not_null;
DEALLOCATE raise_3way;
DEALLOCATE raise_before;
DROP TABLE probes, work, extra_checks, err_checks;
RESET plan_cache_mode;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET jit;
RESET client_min_messages;
