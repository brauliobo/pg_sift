-- Lookup-mapped preagg section compression and scaling across the 64 KiB block threshold:
-- verifies compact bytes/cell above the 1-row floor at small (< 64 KiB) and large (> 64 KiB)
-- section sizes, non-growing bytes/cell as sections scale, exact PG parity, and sift.check().
CREATE EXTENSION IF NOT EXISTS pg_sift_test;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE TABLE plc_entities (
	id int PRIMARY KEY,
	kind text NOT NULL
);
INSERT INTO plc_entities
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 512) i;
CREATE INDEX plc_entities_col ON plc_entities USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE plc_rules (
	id int PRIMARY KEY,
	flags int[],
	kind text NOT NULL,
	tag text NOT NULL,
	code text NOT NULL,
	label text,
	band text
);
INSERT INTO plc_rules
SELECT
	i,
	NULL::int[],
	'k' || (i % 4),
	'rule_tag_ns_' || lpad(((i / 4) % 32)::text, 4, '0'),
	'rule_code_id_' || lpad(((i / 128) % 64)::text, 4, '0'),
	'lbl' || ((i / 4) % 32),
	'bnd' || ((i / 128) % 8)
FROM generate_series(1, 8192) i;
CREATE UNIQUE INDEX plc_rules_uniq
	ON plc_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX plc_rules_col
	ON plc_rules USING sift_col (id) WITH (track_changes = id);

-- Small dataset: lookup sections stay under 64 KiB (single frame)
CREATE TABLE plc_small (
	id bigint PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	inactive timestamp,
	doc jsonb NOT NULL
);
INSERT INTO plc_small
SELECT
	i,
	1 + (i % 64),
	date '2025-01-01' + ((i / 64) % 180),
	NULL,
	jsonb_build_object(
		'items',
		jsonb_build_array(
			jsonb_build_object(
				'tag', 'rule_tag_ns_' || lpad(((i * 7 + i / 11520) % 32)::text, 4, '0'),
				'code', 'rule_code_id_' || lpad(((i * 5) % 64)::text, 4, '0'),
				'flag', CASE WHEN i % 3 = 0 THEN 'x' WHEN i % 3 = 1 THEN 'y' ELSE 'z' END,
				'val', (5 + (i % 6))::float8
			),
			jsonb_build_object(
				'tag', 'rule_tag_ns_' || lpad(((i * 7 + i / 11520 + 9) % 32)::text, 4, '0'),
				'code', 'rule_code_id_' || lpad((((i + 13) * 5) % 64)::text, 4, '0'),
				'flag', CASE WHEN i % 2 = 0 THEN 'x' ELSE 'y' END,
				'val', (4 + ((i + 1) % 7))::float8
			)
		)
	)
FROM generate_series(1, 8192) i;

CREATE INDEX plc_small_col ON plc_small USING sift_col (id, entity_id, event_date, inactive, doc)
	WITH (
		key_order = 'entity_id, event_date',
		paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
	);
CREATE INDEX plc_small_pa ON plc_small
	USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
	WITH (
		base = plc_small_col,
		unnest = 'doc.items',
		dims = label,
		measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
		element_enum = flag,
		list_lookup = 'entity_id -> plc_entities(id, kind) | plc_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
		granularity = part
	) WHERE inactive IS NULL;

-- Large dataset: lookup sections exceed 64 KiB
CREATE TABLE plc_large (LIKE plc_small);
INSERT INTO plc_large
SELECT
	i,
	1 + (i % 512),
	date '2025-01-01' + ((i / 512) % 180),
	NULL,
	jsonb_build_object(
		'items',
		jsonb_build_array(
			jsonb_build_object(
				'tag', 'rule_tag_ns_' || lpad(((i * 7 + i / 11520) % 32)::text, 4, '0'),
				'code', 'rule_code_id_' || lpad(((i * 5) % 64)::text, 4, '0'),
				'flag', CASE WHEN i % 3 = 0 THEN 'x' WHEN i % 3 = 1 THEN 'y' ELSE 'z' END,
				'val', (5 + (i % 6))::float8
			),
			jsonb_build_object(
				'tag', 'rule_tag_ns_' || lpad(((i * 7 + i / 11520 + 9) % 32)::text, 4, '0'),
				'code', 'rule_code_id_' || lpad((((i + 13) * 5) % 64)::text, 4, '0'),
				'flag', CASE WHEN i % 2 = 0 THEN 'x' ELSE 'y' END,
				'val', (4 + ((i + 1) % 7))::float8
			)
		)
	)
-- 65536 rows put the lookup deps section far enough past one 64 KiB block that splitting it into blocks shows in bytes/cell
FROM generate_series(1, 65536) i;

CREATE INDEX plc_large_col ON plc_large USING sift_col (id, entity_id, event_date, inactive, doc)
	WITH (
		key_order = 'entity_id, event_date',
		paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
	);
CREATE INDEX plc_large_pa ON plc_large
	USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
	WITH (
		base = plc_large_col,
		unnest = 'doc.items',
		dims = label,
		measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
		element_enum = flag,
		list_lookup = 'entity_id -> plc_entities(id, kind) | plc_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
		granularity = part
	) WHERE inactive IS NULL;

-- 1-row empty-index floor
CREATE TABLE plc_floor (LIKE plc_small);
INSERT INTO plc_floor SELECT * FROM plc_small ORDER BY id LIMIT 1;
CREATE INDEX plc_floor_col ON plc_floor USING sift_col (id, entity_id, event_date, inactive, doc)
	WITH (
		key_order = 'entity_id, event_date',
		paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
	);
CREATE INDEX plc_floor_pa ON plc_floor
	USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
	WITH (
		base = plc_floor_col,
		unnest = 'doc.items',
		dims = label,
		measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
		element_enum = flag,
		list_lookup = 'entity_id -> plc_entities(id, kind) | plc_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
		granularity = part
	) WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) plc_entities, plc_rules, plc_small, plc_large, plc_floor;

SELECT count(*) AS small_check_problems FROM sift.check('plc_small_pa');
SELECT count(*) AS large_check_problems FROM sift.check('plc_large_pa');

-- Read-path parity against stock PostgreSQL at both sizes
CREATE FUNCTION plc_parity_diff(tbl text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	q text := format($q$
		WITH chosen AS MATERIALIZED (
			SELECT id, kind FROM plc_entities WHERE id <= 32
		),
		expanded AS NOT MATERIALIZED (
			SELECT f.id, f.entity_id,
				CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
				i.flag, i.val
			FROM %I f JOIN chosen e ON e.id = f.entity_id
			CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text, flag text, val float8)
			LEFT JOIN LATERAL (
				SELECT m.label FROM plc_rules m
				WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
					AND m.label IS NOT NULL AND m.kind = e.kind AND m.tag = i.tag AND m.code = i.code
					AND NOT jsonb_exists(f.doc, 'fixed')
				LIMIT 1
			) r ON true
			WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-03-01' AND date '2025-05-31'
				AND i.val IS NOT NULL
		),
		cells AS (
			SELECT id, entity_id, label, avg(val) AS v, count(id) AS n
			FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3
		)
		SELECT label, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn, count(DISTINCT id) AS nf
		FROM cells GROUP BY 1 ORDER BY 1
	$q$, tbl);
	d bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _plc_ref ON COMMIT DROP AS ' || q;

	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	EXECUTE 'CREATE TEMP TABLE _plc_sift ON COMMIT DROP AS ' || q;

	SELECT count(*) INTO d FROM (
		(TABLE _plc_ref EXCEPT ALL TABLE _plc_sift)
		UNION ALL
		(TABLE _plc_sift EXCEPT ALL TABLE _plc_ref)
	) x;
	DROP TABLE _plc_ref, _plc_sift;
	RETURN d;
END $$;

SELECT plc_parity_diff('plc_small') AS small_parity_diff,
       plc_parity_diff('plc_large') AS large_parity_diff,
       plc_parity_diff('plc_floor') AS floor_parity_diff;

-- Bytes/cell above the 1-row floor must stay compact and not grow when sections cross 64 KiB
BEGIN;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
SET LOCAL enable_nestloop = off;
WITH fl AS (SELECT sum(bytes)::bigint AS b FROM sift.parts('plc_floor_pa')),
sm AS (
	SELECT (SELECT sum(bytes)::bigint FROM sift.parts('plc_small_pa')) - fl.b AS b,
	       (SELECT count(DISTINCT (f.entity_id, date_trunc('month', f.event_date), r.label))
	        FROM plc_small f JOIN plc_entities e ON e.id = f.entity_id
	        CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text)
	        JOIN plc_rules r ON r.kind = e.kind AND r.tag = i.tag AND r.code = i.code AND r.label IS NOT NULL) AS cells
	FROM fl
),
lg AS (
	SELECT (SELECT sum(bytes)::bigint FROM sift.parts('plc_large_pa')) - fl.b AS b,
	       (SELECT count(DISTINCT (f.entity_id, date_trunc('month', f.event_date), r.label))
	        FROM plc_large f JOIN plc_entities e ON e.id = f.entity_id
	        CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text)
	        JOIN plc_rules r ON r.kind = e.kind AND r.tag = i.tag AND r.code = i.code AND r.label IS NOT NULL) AS cells
	FROM fl
)
SELECT
	sm.cells > 0 AS has_small_cells,
	lg.cells > sm.cells * 8 AS has_large_cells,
	round(sm.b::numeric / sm.cells, 2) <= 18.00 AS small_bpc_ok,
	round(lg.b::numeric / lg.cells, 2) <= 7.60 AS large_bpc_ok,
	round(lg.b::numeric / lg.cells, 2) <= round(sm.b::numeric / sm.cells, 2) AS bpc_non_growing
FROM sm, lg;
COMMIT;

DROP FUNCTION plc_parity_diff(text);
DROP TABLE plc_floor, plc_large, plc_small, plc_rules, plc_entities;

SELECT bool_and(backend_visits > 0) AND count(*) = 8 AS owners
FROM sift._test_phases()
WHERE phase_id = 'col.preagg.soa_codec' AND unit = 'count' AND resource_id IN (
	'unpack_bins.visits',
	'get_meas_head.visits',
	'put_meas_head.visits',
	'pack_fact_cols.visits',
	'unpack_fact_cols.visits',
	'bins_pick_elide.visits',
	'bins_track_elide.visits',
	'pack_bins.visits');
DROP EXTENSION pg_sift_test;
