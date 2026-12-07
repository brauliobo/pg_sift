-- A small list LEFT JOINed to a sub-select of the facts and grouped by its key aggregates the facts by that key first, which the aggregate scan answers (the plan as written
-- pulls the facts up to the nullable side of the join). Every answer is the normal plan's: unmatched keys, count(*) against count(col), FILTER, HAVING, duplicate and NULL keys.
-- The scan of the facts of a scope group is priced by the granules of its members that the range on the next key column keeps, as the range join of a list of periods is.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=256';

CREATE TABLE grp (entity_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (entity_id, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO grp SELECT e, 1 + e % 10 FROM generate_series(1, 30) e;
CREATE TABLE facts (id bigint PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, deleted_at timestamptz, amount numeric(12,2) NOT NULL, qty int,
                    metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, 1 + i % 30, DATE '2025-01-01' + (i / 30) % 720, CASE WHEN i % 31 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00+00' END, (i % 100) * 0.5,
       CASE WHEN i % 7 <> 0 THEN i % 13 END, jsonb_build_object('main', i % 7, 'x' || (i % 3), 1.5)
FROM generate_series(1, 43200) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, deleted_at, amount, qty, metrics)
WITH (key_order = 'entity_id, event_date', paths = 'metrics.* float8', scope = 'grp_id: entity_id -> grp(entity_id, grp_id)', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) facts, grp;

CREATE DOMAIN pos_int AS int CHECK (VALUE > 0);
CREATE DOMAIN pos_int_nn AS int NOT NULL CHECK (VALUE > 0);
CREATE SEQUENCE ljoin_seq;

-- the statement of a list of periods (keys) LEFT JOINed to the facts of a scope group in the ranges of the periods; the floats of period p4, which no list holds, overflow a sum
CREATE FUNCTION ljoin_sql(keys text, sel text, tail text DEFAULT '', cond text DEFAULT '') RETURNS text LANGUAGE sql AS $$
SELECT format($q$WITH all_dates(period, flag) AS (VALUES %s),
periods(period, rng) AS (VALUES ('p1', daterange('2026-09-01', '2026-10-01')), ('p2', daterange('2026-10-01', '2026-11-01')), ('p4', daterange('2026-11-01', '2026-12-01'))),
filtered AS (
  SELECT p.period, f.id, f.entity_id, f.amount, f.qty, CASE WHEN p.period = 'p4' THEN 1e308 ELSE f.amount::float8 END AS big8,
         CASE WHEN p.period = 'p4' THEN 1e38::float4 ELSE f.amount::float4 END AS big4, f.amount::float4 AS amt4, upper(p.period) AS up, 1 AS one,
         (mod(f.id, 5) + 1)::int::pos_int AS pos, (mod(f.id, 5) + 1)::int::pos_int_nn AS pos_nn, JSON_VALUE('{"a": 1}'::jsonb, '$.a' PASSING f.qty AS x) AS jv,
         NULLIF(f.qty, (mod(f.id, 5) + 1)::int::pos_int_nn) AS nullif_dom, NULLIF(f.qty, 1 / COALESCE(f.id, 0)) AS nullif_div
  FROM facts f INNER JOIN periods p ON f.event_date <@ p.rng
  WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM grp WHERE grp_id = 3))
SELECT d.period, %s FROM all_dates d LEFT JOIN filtered ON d.period = filtered.period %s GROUP BY d.period %s$q$, keys, sel, cond, tail) $$;

-- the rows of the statement run as it is (not as a sub-select, which the rewrite of a LEFT JOINed sub-select leaves alone)
CREATE FUNCTION rows_of(sql text, enable_agg text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r record; rows text[] := '{}';
BEGIN
	PERFORM set_config('sift.enable_agg', enable_agg, false);
	FOR r IN EXECUTE sql LOOP
		rows := rows || r::text;
	END LOOP;
	PERFORM set_config('sift.enable_agg', 'on', false);
	RETURN (SELECT string_agg(t, ' | ' ORDER BY t) FROM unnest(rows) t);
END $$;

-- where the plan aggregates the facts: by the aggregate scan below the join, by the scan above the join, or by the normal plan
CREATE FUNCTION plan_of(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; p text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql LOOP
		p := p || l || E'\n';
	END LOOP;
	RETURN CASE WHEN p !~ 'Sift (Aggregate|Scope Summary)' THEN 'normal plan'
				WHEN p ~ ' Join' AND strpos(p, ' Join') < LEAST(COALESCE(NULLIF(strpos(p, 'Sift Aggregate'), 0), length(p) + 1), COALESCE(NULLIF(strpos(p, 'Sift Scope Summary'), 0), length(p) + 1))
				THEN 'scan below the join' ELSE 'scan above the join' END;
END $$;

SELECT label, plan_of(ljoin_sql(keys, sel, tail, cond)) AS plan, rows_of(ljoin_sql(keys, sel, tail, cond), 'on') = rows_of(ljoin_sql(keys, sel, tail, cond), 'off') AS same_rows
FROM (VALUES
	('count and sum', $$('p1', true), ('p2', true)$$, 'count(filtered.id), sum(filtered.amount)', '', ''),
	('unmatched key', $$('p1', true), ('p3', true)$$, 'count(*), count(filtered.id), sum(filtered.amount), coalesce(sum(filtered.amount), 0), avg(filtered.amount)', '', ''),
	('min max avg of int', $$('p1', true), ('p2', true), ('p3', true)$$, 'min(filtered.amount), max(filtered.qty), avg(filtered.qty), sum(filtered.qty), count(filtered.qty)', '', ''),
	('FILTER', $$('p1', true), ('p3', true)$$,
	 'count(*) FILTER (WHERE filtered.amount > 10), sum(filtered.amount) FILTER (WHERE filtered.qty > 3), count(*)', '', ''),
	('count DISTINCT', $$('p1', true), ('p2', true), ('p3', true)$$, 'count(DISTINCT filtered.entity_id), count(DISTINCT filtered.qty)', '', ''),
	('HAVING and ORDER BY', $$('p1', true), ('p2', true), ('p3', true)$$, 'count(*) AS n, sum(filtered.amount) AS s', 'HAVING count(*) > 1 ORDER BY s DESC NULLS FIRST', ''),
	('HAVING keeps an unmatched key', $$('p1', true), ('p3', true)$$, 'count(*)', 'HAVING coalesce(sum(filtered.amount), 0) = 0', ''),
	('duplicate keys', $$('p1', true), ('p1', true), ('p2', true), ('p3', true), ('p3', true)$$,
	 'count(*), count(filtered.id), sum(filtered.amount), avg(filtered.amount), min(filtered.qty), count(DISTINCT filtered.qty)', '', ''),
	('NULL key', $$('p1', true), (NULL, true), (NULL, true), ('p3', true)$$, 'count(*), count(filtered.id), sum(filtered.qty)', '', ''),
	('ON a condition of the list', $$('p1', true), ('p2', false), ('p2', true)$$, 'count(*), sum(filtered.amount)', '', 'AND d.flag'),
	('ON a condition of the facts', $$('p1', true), ('p2', true), ('p3', true)$$, 'count(*), sum(filtered.amount)', '', 'AND filtered.qty > 5'),
	('an argument not NULL for a missing row', $$('p1', true), ('p3', true)$$, 'sum(coalesce(filtered.amount, 0)), count(*)', '', ''),
	('an aggregate the partials do not give', $$('p1', true), ('p3', true)$$, 'count(*), bool_or(filtered.qty > 3)', '', ''),
	('a WHERE condition on the facts', $$('p1', true), ('p3', true)$$, 'count(*), sum(filtered.amount)', '', 'WHERE filtered.qty IS DISTINCT FROM 3'),
	('the whole row of the facts', $$('p1', true), ('p3', true)$$, 'count(filtered), count(*)', '', ''),
	-- the whole row holds 1 / COALESCE(f.id, 0), a domain coercion and a JSON query, which may raise: in ON it is a raising condition beside the joins of periods and grp that drop fact rows,
	-- which PostgreSQL may run before or after it, so the normal plan stays
	('ON the whole row of the facts', $$('p1', true), ('p3', true)$$, 'count(*), sum(filtered.amount)', '', 'AND filtered IS NOT NULL'),
	('a volatile FILTER', $$('p1', true), ('p3', true)$$, 'avg(filtered.qty) FILTER (WHERE random() < 2), count(*)', '', ''),
	('a volatile ON condition', $$('p1', true), ('p3', true)$$, 'count(*), sum(filtered.amount)', '', 'AND random() < 2'),
	('float sums of a key no list holds', $$('p1', true), ('p3', true)$$, 'sum(filtered.big8), sum(filtered.big4), avg(filtered.big8), count(*)', '', ''),
	('float sums of a key ON drops', $$('p1', true), ('p4', false)$$, 'sum(filtered.big8), sum(filtered.big4), avg(filtered.big8), count(*)', '', 'AND d.flag'),
	('float sums of duplicate keys', $$('p1', true), ('p1', true), ('p2', true)$$, 'sum(filtered.big8), avg(filtered.big8), sum(filtered.big4)', '', ''),
	('computed columns of the facts', $$('p1', true), ('p3', true)$$, 'sum(filtered.amt4), count(filtered.up), count(filtered.one), string_agg(filtered.up, '','')', '', ''),
	('a constant column of the facts', $$('p1', true), ('p3', true)$$, 'array_agg(DISTINCT filtered.one), count(*)', '', ''),
	('a JSON query passing a column', $$('p1', true), ('p3', true)$$,
	 $$array_agg(DISTINCT filtered.jv), count(JSON_VALUE('{"a": 1}'::jsonb, '$.a' PASSING filtered.qty AS x)), count(*)$$, '', ''),
	('a JSON query passing a nullable expression', $$('p1', true), ('p3', true)$$,
	 $$array_agg(DISTINCT JSON_VALUE('{"a": 1}'::jsonb, '$.a' PASSING ((filtered.id IS NOT NULL)::int + filtered.qty) AS x))$$, '', ''),
	('a domain coercion of a column', $$('p1', true), ('p3', true)$$, 'array_agg(DISTINCT filtered.pos), count(filtered.pos), count(*)', '', ''),
	('a volatile WHERE', $$('p1', true), ('p3', true)$$, 'count(*), sum(filtered.amount)', '', $$WHERE nextval('ljoin_seq') > 0$$)
) AS v(label, keys, sel, tail, cond);

-- a NOT NULL domain coercion of a column: PostgreSQL takes it for strict and coerces the NULL of a key without rows, which raises in both plans
CREATE FUNCTION error_of(sql text, enable_agg text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	RETURN rows_of(sql, enable_agg);
EXCEPTION WHEN not_null_violation THEN
	RETURN SQLERRM;
END $$;
SELECT error_of(q, 'on') AS on_answer, error_of(q, 'on') = error_of(q, 'off') AS same_answer
FROM ljoin_sql($$('p1', true), ('p3', true)$$, 'array_agg(DISTINCT filtered.pos_nn), count(filtered.pos_nn), count(*)') q;

-- a volatile WHERE runs once for every joined row, the rows of the facts of a key not collapsed into one
CREATE FUNCTION seq_calls(sql text, enable_agg text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	PERFORM setval('ljoin_seq', 1, false);
	RETURN rows_of(sql, enable_agg) || ' calls ' || currval('ljoin_seq');
END $$;
SELECT seq_calls(q, 'on') = seq_calls(q, 'off') AS same_calls, seq_calls(q2, 'on') = seq_calls(q2, 'off') AS same_first_rows
FROM ljoin_sql($$('p1', true), ('p3', true)$$, 'count(*), sum(filtered.amount)', '', $$WHERE nextval('ljoin_seq') > 0$$) q,
     ljoin_sql($$('p1', true)$$, 'count(*)', '', $$WHERE nextval('ljoin_seq') <= 2$$) q2;

-- a volatile group key runs once for every joined row too: the same rows and calls
SELECT seq_calls(q, 'on') = seq_calls(q, 'off') AS same_calls_and_rows
FROM ljoin_sql($$('p1', true), ('p3', true)$$, 'count(*), sum(filtered.amount)', $$, nextval('ljoin_seq')$$) q;

-- a JSON query of a constant document gives 1 for a key without rows; a NOT NULL domain raises for it in both plans
SELECT rows_of(q, 'on') AS rows, rows_of(q, 'on') = rows_of(q, 'off') AS same_rows
FROM ljoin_sql($$('p3', true)$$, 'count(filtered.jv), count(*)') q;
SELECT error_of(q, 'on') AS on_answer, error_of(q, 'on') = error_of(q, 'off') AS same_answer
FROM ljoin_sql($$('p1', true), ('p3', true)$$, 'count(filtered.pos_nn), count(*)') q;

-- NULLIF runs its second argument too: a NOT NULL domain or a division by zero of it, NULL for a key without rows
SELECT label, plan_of(q) AS plan, rows_of(q, 'on') AS rows, rows_of(q, 'on') = rows_of(q, 'off') AS same_rows
FROM (VALUES ('NULLIF of a domain', 'nullif_dom'), ('NULLIF of a division', 'nullif_div')) AS v(label, col),
     ljoin_sql($$('p1', true), ('p3', true)$$, format('array_agg(DISTINCT filtered.%1$s), count(filtered.%1$s), count(*)', col)) q;

-- NULLIF runs its first argument before it sees a NULL column: a division by zero or a missing setting there raises in neither plan for a fact row without a match
SELECT label, plan_of(q) AS plan, rows_of(q, 'on') AS rows, rows_of(q, 'on') = rows_of(q, 'off') AS same_rows
FROM (VALUES ('NULLIF of a division', '1 / (pg_backend_pid() - pg_backend_pid())'), ('NULLIF of a missing setting', $$current_setting('ljoin.missing')::int$$)) AS v(label, e),
	format($q$SELECT f.entity_id %% 3 AS k, array_agg(DISTINCT g.nl), count(g.nl), count(*) FROM facts f
	LEFT JOIN (SELECT entity_id, NULLIF(grp_id + %s, 0) AS nl FROM grp WHERE grp_id = 99) g ON g.entity_id = f.entity_id GROUP BY 1$q$, e) q;
-- a part without columns that PostgreSQL does not fold raises the same way: a setting read as text, an integer overflow, a date out of range
SELECT label, plan_of(q) AS plan, rows_of(q, 'on') AS rows, rows_of(q, 'on') = rows_of(q, 'off') AS same_rows
FROM (VALUES ('missing setting as text', $$NULLIF(grp_id::text || current_setting('ljoin.missing'), '')$$),
	('integer overflow', 'NULLIF(grp_id + (2147483647 + pg_backend_pid()), 0)'),
	('date out of range', 'NULLIF(grp_id + extract(day FROM make_date(pg_backend_pid(), 2, 30))::int, 0)')) AS v(label, e),
	format($q$SELECT f.entity_id %% 3 AS k, array_agg(DISTINCT g.nl), count(g.nl), count(*) FROM facts f
	LEFT JOIN (SELECT entity_id, %s AS nl FROM grp WHERE grp_id = 99) g ON g.entity_id = f.entity_id GROUP BY 1$q$, e) q;

-- the facts read through a sub-select of a sub-select or of a view: a JSON query of a constant document is not NULL for a key without rows, and a NOT NULL domain raises for it
CREATE VIEW ljoin_v AS SELECT f.event_date, f.qty, JSON_VALUE('{"a": 1}'::jsonb, '$.a' PASSING f.qty AS x) AS jv, (mod(f.id, 5) + 1)::int::pos_int_nn AS pos_nn
	FROM facts f WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM grp WHERE grp_id = 3);
CREATE VIEW ljoin_vo AS SELECT * FROM ljoin_v ORDER BY event_date;
SELECT label, plan_of(q) AS plan, error_of(q, 'on') AS on_answer, error_of(q, 'on') = error_of(q, 'off') AS same_answer
FROM (VALUES
	('nested sub-select, JSON query', 'count(filtered.jv), count(*)', '(SELECT * FROM (SELECT * FROM filtered) s) filtered'),
	('nested sub-select, NOT NULL domain', 'count(filtered.pos_nn), count(*)', '(SELECT * FROM (SELECT * FROM filtered) s) filtered'),
	('view, JSON query', 'count(filtered.jv), count(*)', $$(SELECT p.period, v.* FROM ljoin_v v JOIN periods p ON v.event_date <@ p.rng) filtered$$),
	('view, NOT NULL domain', 'count(filtered.pos_nn), count(*)', $$(SELECT p.period, v.* FROM ljoin_v v JOIN periods p ON v.event_date <@ p.rng) filtered$$),
	('ORDER BY view, JSON query', 'count(filtered.jv), count(*)', $$(SELECT p.period, v.* FROM ljoin_vo v JOIN periods p ON v.event_date <@ p.rng) filtered$$),
	('ORDER BY view, NOT NULL domain', 'count(filtered.pos_nn), count(*)', $$(SELECT p.period, v.* FROM ljoin_vo v JOIN periods p ON v.event_date <@ p.rng) filtered$$),
	('nested LATERAL, JSON query', 'count(filtered.jv), count(*)', '(SELECT l.* FROM (VALUES (1)) o(x), LATERAL (SELECT * FROM filtered WHERE filtered.one = o.x) l) filtered'),
	('nested LATERAL, NOT NULL domain', 'count(filtered.pos_nn), count(*)', '(SELECT l.* FROM (VALUES (1)) o(x), LATERAL (SELECT * FROM filtered WHERE filtered.one = o.x) l) filtered')
) AS v(label, sel, sub),
	replace(ljoin_sql($$('p3', true)$$, sel), 'LEFT JOIN filtered ON', 'LEFT JOIN ' || sub || ' ON') q;
-- a CTE read twice AS NOT MATERIALIZED is inlined at both reads
SELECT label, plan_of(q) AS plan, error_of(q, 'on') AS on_answer, error_of(q, 'on') = error_of(q, 'off') AS same_answer
FROM (VALUES ('NOT MATERIALIZED, JSON query', 'count(filtered.jv), count(*)'), ('NOT MATERIALIZED, NOT NULL domain', 'count(filtered.pos_nn), count(*)')) AS v(label, sel),
	replace(replace(ljoin_sql($$('p3', true)$$, sel), 'filtered AS (', 'filtered AS NOT MATERIALIZED ('), 'LEFT JOIN filtered ON',
		'LEFT JOIN (SELECT a.* FROM filtered a JOIN filtered b ON b.id = a.id AND b.period = a.period) filtered ON') q;
-- a CTE AS NOT MATERIALIZED with a volatile condition
SELECT label, plan_of(q) AS plan, error_of(q, 'on') AS on_answer, error_of(q, 'on') = error_of(q, 'off') AS same_answer
FROM (VALUES ('volatile NOT MATERIALIZED, JSON query', 'count(filtered.jv), count(*)'), ('volatile NOT MATERIALIZED, NOT NULL domain', 'count(filtered.pos_nn), count(*)')) AS v(label, sel),
	replace(replace(ljoin_sql($$('p3', true)$$, sel), 'filtered AS (', 'filtered AS NOT MATERIALIZED ('), 'grp_id = 3))', 'grp_id = 3) AND random() < 2)') q;
DROP VIEW ljoin_vo, ljoin_v;

-- a placeholder over a placeholder of a constant: outer_sub.two is NULL for a key without rows, not the 2 of its stripped expression
CREATE FUNCTION nested_sql(sel text) RETURNS text LANGUAGE sql AS $$
SELECT format($q$WITH all_dates(period) AS (VALUES ('p1'), ('p3')),
periods(period, rng) AS (VALUES ('p1', daterange('2026-09-01', '2026-10-01')), ('p2', daterange('2026-10-01', '2026-11-01'))),
inner_sub AS (SELECT v.period, 1 AS one FROM (VALUES ('p1'), ('p2')) v(period)),
facts_of AS (SELECT p.period, f.id, f.qty FROM facts f INNER JOIN periods p ON f.event_date <@ p.rng
  WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM grp WHERE grp_id = 3)),
outer_sub AS (SELECT facts_of.period, facts_of.qty, inner_sub.one + 1 AS two FROM facts_of LEFT JOIN inner_sub ON inner_sub.period = facts_of.period)
SELECT d.period, %s FROM all_dates d LEFT JOIN outer_sub ON d.period = outer_sub.period GROUP BY d.period$q$, sel) $$;
SELECT label, rows_of(nested_sql(sel), 'on') AS rows, rows_of(nested_sql(sel), 'on') = rows_of(nested_sql(sel), 'off') AS same_rows
FROM (VALUES
	('nested placeholder', 'array_agg(DISTINCT outer_sub.two)'),
	('nested placeholder with a column', 'array_agg(DISTINCT outer_sub.two), sum(outer_sub.qty), count(*)')
) AS v(label, sel);

-- a FILTER and an ON condition that keep about half the rows at random: the statement runs (no division by zero of mismatched partials)
SELECT rows_of(ljoin_sql($$('p1', true), ('p2', true)$$, 'avg(filtered.qty) FILTER (WHERE random() < 0.5), sum(filtered.amount) FILTER (WHERE random() < 0.5)'), 'on')
         IS NOT NULL AS filter_runs,
       rows_of(ljoin_sql($$('p1', true), ('p2', true)$$, 'count(*), avg(filtered.qty)', '', 'AND random() < 0.5'), 'on') IS NOT NULL AS on_runs;

-- the scan of the facts as the plan of the aggregate scan alone prices it: of one entity, of the three entities of a scope group, with a range on the
-- next key column written as bounds or as the range join of a list of periods, and with a test of a document field on the rows (one that cannot raise: PostgreSQL probes the facts of each
-- entity of the group by the index, so a cast of the field that may raise keeps the normal plan)
CREATE FUNCTION single_cost(sql text) RETURNS float8 LANGUAGE sql AS $$ SELECT scan_cost FROM sift.explain_why(sql) WHERE arm = 'single' $$;
CREATE FUNCTION range_sql(scope text, extra text DEFAULT '') RETURNS text LANGUAGE sql AS $$
SELECT format('SELECT f.deleted_at IS NULL, count(f.id), sum(f.amount) FROM facts f WHERE f.deleted_at IS NULL AND %s
               AND f.event_date >= DATE ''2026-10-01'' AND f.event_date <= DATE ''2026-10-31'' %s GROUP BY 1', scope, extra) $$;

WITH c AS (
	SELECT single_cost(range_sql('f.entity_id = 3')) AS entity,
	       single_cost(range_sql('f.entity_id IN (SELECT entity_id FROM grp WHERE grp_id = 3)')) AS grp,
	       single_cost(range_sql('f.entity_id IN (SELECT entity_id FROM grp WHERE grp_id = 3)', $$AND f.metrics ->> 'main' IS NOT NULL$$)) AS grp_field,
	       single_cost($$WITH periods(period, rng) AS (VALUES ('p2', daterange('2026-10-01', '2026-11-01')))
	                     SELECT p.period, count(f.id), sum(f.amount) FROM facts f INNER JOIN periods p ON f.event_date <@ p.rng
	                     WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM grp WHERE grp_id = 3) GROUP BY p.period$$) AS grp_values)
SELECT grp < 8 * entity AS group_near_its_three_entities, grp < 2 * grp_values AND grp_values < 2 * grp AS bounds_near_range_join,
       grp_field < 2 * grp AS field_test_near_plain
FROM c;

RESET sift.test_limits;
DROP FUNCTION ljoin_sql(text, text, text, text), rows_of(text, text), seq_calls(text, text), error_of(text, text), nested_sql(text), plan_of(text), single_cost(text), range_sql(text, text);
DROP TABLE facts, grp;
DROP SEQUENCE ljoin_seq;
DROP DOMAIN pos_int, pos_int_nn;
