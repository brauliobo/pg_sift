-- Sift Ordered Scan with shredded JSONB filters:
-- (a) jsonb_path_exists on shredded array paths (single-table and with semi-join)
-- (b) 2 semi-joins (including UNION scope) with a raising float8 JSONB range filter and LIMIT
-- (c) error-order parity when a fact row holds a non-numeric float string: empty semi-join
--     and non-matching semi-join must not raise; matching semi-join must raise the same SQLSTATE.
CREATE EXTENSION IF NOT EXISTS pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET client_min_messages = warning;

CREATE TABLE osjf_access (
	id int PRIMARY KEY,
	tenant_id int NOT NULL,
	entity_id int NOT NULL,
	inactive timestamp
);
INSERT INTO osjf_access
SELECT i, 1 + (i % 2), i, NULL
FROM generate_series(1, 40) i;
INSERT INTO osjf_access VALUES (100, 1, 99, NULL);
CREATE INDEX osjf_access_tenant_idx ON osjf_access (tenant_id, entity_id) WHERE inactive IS NULL;

CREATE TABLE osjf_group_members (
	gid int NOT NULL,
	entity_id int NOT NULL,
	inactive timestamp,
	PRIMARY KEY (gid, entity_id)
);
INSERT INTO osjf_group_members
SELECT 1 + (i % 4), i, NULL
FROM generate_series(1, 40) i;
INSERT INTO osjf_group_members VALUES (9, 99, NULL);

CREATE TABLE osjf_facts (
	id bigint PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	inactive timestamp,
	payload text NOT NULL,
	metrics jsonb NOT NULL,
	items jsonb NOT NULL
);
INSERT INTO osjf_facts
SELECT
	i,
	1 + (i % 40),
	(date '2025-01-01' + ((i * 7) % 365))::date,
	NULL,
	repeat(md5(i::text), 4),
	jsonb_build_object('v1', ((i % 10) + 1)::float8),
	CASE
		WHEN i % 3 = 0 THEN jsonb_build_array(jsonb_build_object('kind', 'a'), jsonb_build_object('kind', 'b'))
		ELSE jsonb_build_array(jsonb_build_object('kind', 'a'))
	END
FROM generate_series(1, 12000) i;
-- Row with an invalid float8 string for error-order parity (entity_id = 99 is in gid = 9, not gid = 1)
INSERT INTO osjf_facts VALUES (
	99999, 99, date '2025-06-15', NULL, repeat('x', 128),
	'{"v1": "bad_float"}'::jsonb,
	'[{"kind": "a"}, {"kind": "b"}]'::jsonb
);
CREATE INDEX osjf_facts_gen_idx ON osjf_facts (entity_id, event_date) WHERE inactive IS NULL;
CREATE INDEX osjf_facts_col ON osjf_facts USING sift_col (id, entity_id, event_date, inactive, metrics, items)
	WITH (
		key_order = 'entity_id, event_date',
		paths = 'metrics.* float8, items[]{kind text}'
	);
VACUUM (ANALYZE) osjf_access, osjf_group_members, osjf_facts;

CREATE FUNCTION osjf_run(q text, pushed bool, force bool, OUT rows text, OUT state text) LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.enable_scan', CASE WHEN pushed THEN 'on' ELSE 'off' END, true);
	PERFORM set_config('sift.enable_agg', CASE WHEN pushed THEN 'on' ELSE 'off' END, true);
	PERFORM set_config('sift.agg_force', CASE WHEN pushed AND force THEN 'on' ELSE 'off' END, true);
	EXECUTE 'SELECT coalesce(string_agg(id::text, '',''), '''') FROM (' || q || ') x' INTO rows;
EXCEPTION WHEN OTHERS THEN
	state := SQLSTATE;
END $$;

CREATE FUNCTION osjf_check(tag text, q text, force bool DEFAULT false)
RETURNS TABLE (name text, ordered_scan bool, parity text, nrows int) LANGUAGE plpgsql AS $$
DECLARE
	a record;
	b record;
	line text;
	has_os bool := false;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', CASE WHEN force THEN 'on' ELSE 'off' END, true);
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line ~ 'Custom Scan \(Sift Ordered Scan\)' THEN
			has_os := true;
		END IF;
	END LOOP;
	SELECT * INTO a FROM osjf_run(q, true, force);
	SELECT * INTO b FROM osjf_run(q, false, false);
	name := tag;
	ordered_scan := has_os;
	IF a.state IS DISTINCT FROM b.state THEN
		parity := 'DIFF_ERR ' || coalesce(a.state, 'ok') || ' vs ' || coalesce(b.state, 'ok');
		nrows := -1;
	ELSIF a.state IS NOT NULL THEN
		parity := 'same_err:' || a.state;
		nrows := 0;
	ELSIF a.rows IS DISTINCT FROM b.rows THEN
		parity := 'DIFF_ROWS';
		nrows := -1;
	ELSE
		parity := 'same';
		nrows := CASE WHEN b.rows = '' THEN 0 ELSE array_length(string_to_array(b.rows, ','), 1) END;
	END IF;
	RETURN NEXT;
END $$;

-- 1. Single-table jsonb_path_exists + LIMIT
SELECT * FROM osjf_check('single_exists', $q$
SELECT f.id
FROM osjf_facts f
WHERE f.inactive IS NULL
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
  AND jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")')
ORDER BY f.event_date DESC, f.id DESC
LIMIT 20
$q$);

-- 2. Semi-join + jsonb_path_exists + LIMIT
SELECT * FROM osjf_check('semi_exists', $q$
SELECT f.id
FROM osjf_facts f
WHERE f.inactive IS NULL
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
  AND jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")')
  AND f.entity_id IN (SELECT entity_id FROM osjf_group_members WHERE inactive IS NULL AND gid = 1)
ORDER BY f.event_date DESC, f.id DESC
LIMIT 20
$q$);

-- 3. 2 semi-joins (with UNION scope) + raising float8 range + LIMIT
SELECT * FROM osjf_check('two_semi_range', $q$
SELECT f.id
FROM osjf_facts f
WHERE f.inactive IS NULL
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
  AND (f.metrics->>'v1')::float8 >= 8.0
  AND (f.metrics->>'v1')::float8 <= 10.0
  AND f.entity_id IN (
    SELECT entity_id FROM osjf_access WHERE inactive IS NULL AND tenant_id = 1
    UNION
    SELECT gm.entity_id FROM osjf_access a JOIN osjf_group_members gm ON gm.gid = a.tenant_id AND gm.inactive IS NULL WHERE a.inactive IS NULL AND a.tenant_id = 1
  )
  AND f.entity_id IN (SELECT entity_id FROM osjf_group_members WHERE inactive IS NULL AND gid = 1)
ORDER BY f.event_date DESC, f.id DESC
LIMIT 20
$q$);

-- 4. Error parity: empty semi-join must NOT raise despite bad_float row in facts
SELECT * FROM osjf_check('err_empty_semi', $q$
SELECT f.id
FROM osjf_facts f
WHERE f.inactive IS NULL
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
  AND (f.metrics->>'v1')::float8 >= 8.0
  AND (f.metrics->>'v1')::float8 <= 10.0
  AND f.entity_id IN (
    SELECT entity_id FROM osjf_access WHERE inactive IS NULL AND tenant_id = 1
    UNION
    SELECT gm.entity_id FROM osjf_access a JOIN osjf_group_members gm ON gm.gid = a.tenant_id AND gm.inactive IS NULL WHERE a.inactive IS NULL AND a.tenant_id = 1
  )
  AND f.entity_id IN (SELECT entity_id FROM osjf_group_members WHERE inactive IS NULL AND gid = 999)
ORDER BY f.event_date DESC, f.id DESC
LIMIT 20
$q$, true);

-- 5. Error parity: matching semi-join covering entity_id = 99 MUST raise 22P02
SELECT * FROM osjf_check('err_matching_semi', $q$
SELECT f.id
FROM osjf_facts f
WHERE f.inactive IS NULL
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
  AND (f.metrics->>'v1')::float8 >= 8.0
  AND (f.metrics->>'v1')::float8 <= 10.0
  AND f.entity_id IN (
    SELECT entity_id FROM osjf_access WHERE inactive IS NULL AND tenant_id = 1
    UNION
    SELECT gm.entity_id FROM osjf_access a JOIN osjf_group_members gm ON gm.gid = a.tenant_id AND gm.inactive IS NULL WHERE a.inactive IS NULL AND a.tenant_id = 1
  )
  AND f.entity_id IN (SELECT entity_id FROM osjf_group_members WHERE inactive IS NULL AND gid = 9)
ORDER BY f.event_date DESC, f.id DESC
LIMIT 20
$q$, true);

-- 6. Post-build write-buffer rows (slab/heap fallback) with jsonb_path_exists
INSERT INTO osjf_facts VALUES
	(100001, 1, date '2025-12-31', NULL, repeat('w', 128), '{"v1": 9.5}'::jsonb, '[{"kind": "a"}, {"kind": "b"}]'::jsonb),
	(100002, 1, date '2025-12-31', NULL, repeat('w', 128), '{"v1": 9.5}'::jsonb, '[{"kind": "a"}]'::jsonb);
DELETE FROM osjf_facts WHERE id IN (SELECT id FROM osjf_facts WHERE event_date = date '2025-12-31' AND id < 100000 ORDER BY id DESC LIMIT 2);
SELECT * FROM osjf_check('semi_exists_after_dml', $q$
SELECT f.id
FROM osjf_facts f
WHERE f.inactive IS NULL
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
  AND jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")')
  AND f.entity_id IN (SELECT entity_id FROM osjf_group_members WHERE inactive IS NULL AND gid = 1)
ORDER BY f.event_date DESC, f.id DESC
LIMIT 20
$q$);

DROP FUNCTION osjf_check(text, text, bool), osjf_run(text, bool, bool);
DROP TABLE osjf_facts, osjf_group_members, osjf_access;
DROP EXTENSION pg_sift;
