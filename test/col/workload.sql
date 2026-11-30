-- A synthetic event analytics workload for the column index (docs/AGG.md, "Workload shapes"): a fact table of event items with jsonb metrics
-- (numbers, and dirty values: numbers as strings, JSON nulls, text), a jsonb notes array and a document with a nested array of parts and the flags
-- of a mapping, dimension tables of entities (typed), sources and mappings, dates and a soft-delete column. Included by fixture.sql (small) and
-- usable alone for a larger table:
--
--   psql -v n=300000 -f workload.sql      then  CREATE INDEX ... (scripts/run/coldiff.sh col_index t_work, bench/sql/workload/run.sh)
--
-- Every draw is a hash of (item id, draw number, seed): the same arguments give the same rows on every run.
\set ON_ERROR_STOP on
\if :{?n}
\else
\set n 4000
\endif
CREATE SCHEMA IF NOT EXISTS coldiff;
CREATE OR REPLACE FUNCTION coldiff.u(id bigint, draw int, seed int DEFAULT 0) RETURNS float8 LANGUAGE sql IMMUTABLE PARALLEL SAFE
	AS $$ SELECT (hashint8extended(id, draw * 1000003::bigint + seed) & 16777215)::float8 / 16777216 $$;

DROP TABLE IF EXISTS t_work, t_work_dim, t_work_src, t_work_map CASCADE;

-- the document with its dirty scores repaired and the documents that are not objects NULL: the form an index of typed leaves reads
CREATE OR REPLACE FUNCTION coldiff.doc_norm(doc jsonb) RETURNS jsonb LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
	SELECT CASE
		WHEN jsonb_typeof(doc) <> 'object' THEN NULL
		WHEN jsonb_typeof(doc -> 'parts') <> 'array' THEN doc - 'parts'
		ELSE jsonb_set(doc, '{parts}', (
			SELECT coalesce(jsonb_agg(CASE
				WHEN jsonb_typeof(o) = 'object' AND jsonb_typeof(o -> 'score') = 'string'
				THEN jsonb_set(o, '{score}', CASE WHEN o ->> 'score' ~ '^-?[0-9]+(\.[0-9]+)?$' THEN to_jsonb((o ->> 'score')::numeric) ELSE 'null'::jsonb END)
				ELSE o END ORDER BY ord), '[]')
			FROM jsonb_array_elements(doc -> 'parts') WITH ORDINALITY t(o, ord)))
		END $$;

-- the parts' scores as text (what a client that keeps the dirty values reads): numbers, numbers as strings and text alike
CREATE OR REPLACE FUNCTION coldiff.wl_txt(doc jsonb) RETURNS jsonb LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
	SELECT CASE WHEN jsonb_typeof(doc) = 'object' AND jsonb_typeof(doc -> 'parts') = 'array' THEN jsonb_set(doc, '{parts}', (
		SELECT coalesce(jsonb_agg(CASE WHEN jsonb_typeof(o) = 'object' THEN o || jsonb_build_object('score', o ->> 'score') ELSE o END ORDER BY ord), '[]')
		FROM jsonb_array_elements(doc -> 'parts') WITH ORDINALITY t(o, ord))) END $$;

CREATE TABLE t_work_dim (id integer PRIMARY KEY, type text NOT NULL, name text);
CREATE TABLE t_work_src (id integer PRIMARY KEY, name text NOT NULL, kind text);
-- a mapping of (entity type, category, val) to a normalized pair; NULL type rows apply to every type
CREATE TABLE t_work_map (id integer PRIMARY KEY, entity_type text, category text NOT NULL, val text NOT NULL, derived_category text, derived_val text);
INSERT INTO t_work_dim SELECT i, (ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + i % 4], 'entity ' || i
FROM generate_series(1, greatest(40, least(1000, :n / 300))) i;
INSERT INTO t_work_src SELECT i, 'source ' || i, (ARRAY['web', 'app', 'partner'])[1 + i % 3] FROM generate_series(1, 12) i;
INSERT INTO t_work_map SELECT row_number() OVER (), t, c, s,
	CASE WHEN c = 'misc' AND t = 'cat_d' THEN NULL ELSE 'group_' || (ascii(c) % 5) END, CASE WHEN s = '' THEN '' ELSE 'sub_' || s END
FROM unnest(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d']) t, unnest(ARRAY['catg_b', 'catg_j', 'catg_e', 'value', 'catg_c', 'catg_d', 'catg_k', 'misc']) c,
	 unnest(ARRAY['', 'catg_n', 'catg_g']) s
WHERE NOT (t = 'cat_b' AND c = 'catg_d' AND s = 'catg_g');
INSERT INTO t_work_map SELECT 1000 + row_number() OVER (), NULL, c, '', 'any_' || c, '' FROM unnest(ARRAY['catg_b', 'catg_j']) c;

CREATE TABLE t_work (
	id integer PRIMARY KEY, dim_a_id integer NOT NULL, foreign_id integer, foreign_id_b integer, item_date date, updated_at timestamp, deleted_at timestamp,
	country_code varchar(2), mix text, segment text, metrics jsonb DEFAULT '{}', tags_a jsonb DEFAULT '[]', doc jsonb DEFAULT '{}', title text
) WITH (fillfactor = 90);

-- Build each document once from the generated fields. The inline SQL helper serves both the insert batch and the DML scenarios.
CREATE OR REPLACE FUNCTION coldiff.wl_docs(i int, seed int) RETURNS TABLE(metrics jsonb, notes jsonb, doc jsonb)
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
	SELECT metrics.doc, notes.doc,
	   CASE WHEN coldiff.u(i, 170, seed) < 0.003 THEN
		   (ARRAY['[]', '"text"', '12', 'null'])[1 + floor(coldiff.u(i, 171, seed) * 4)::int]::jsonb
	   ELSE ('{"lang":"' || (ARRAY['en', 'de', 'fr', 'es', 'it'])[1 + floor(coldiff.u(i, 172, seed) * 5)::int] || '"' ||
		   CASE WHEN coldiff.u(i, 173, seed) < 0.4 THEN '' ELSE ',"flag_a":' || (coldiff.u(i, 174, seed) < 0.7)::text END ||
		   CASE WHEN coldiff.u(i, 175, seed) < 0.015 THEN '' WHEN coldiff.u(i, 175, seed) < 0.02 THEN ',"parts":null'
			   ELSE ',"parts":[' || parts.items || ']' END || '}')::jsonb END
	FROM (
		SELECT ('{' || coalesce(string_agg('"' || k || '":' ||
			CASE WHEN x < 0.04 THEN '"' || d::text || '"' WHEN x < 0.06 THEN 'null'
				WHEN x < 0.08 THEN (ARRAY['"n/a"', '"none"'])[1 + i % 2]
				WHEN x < 0.10 THEN (d < 5)::text WHEN x < 0.20 THEN d::int::text ELSE d::float8::text END, ','), '') || '}')::jsonb AS doc
		FROM unnest(ARRAY['m_total', 'catg_j', 'catg_b', 'catg_e', 'value', 'unmapped_key'],
					ARRAY[0.95, 0.7, 0.7, 0.6, 0.4, 0.1]) WITH ORDINALITY t(k, p, n)
		CROSS JOIN LATERAL (SELECT coldiff.u(i, 100 + n::int, seed) AS x, round((coldiff.u(i, 600 + n::int, seed) * 10)::numeric, 1) AS d) v
		WHERE coldiff.u(i, 90 + n::int, seed) < p
	) metrics
	CROSS JOIN LATERAL (
		SELECT ('[' || coalesce(string_agg('{"type":"' ||
			(ARRAY['general', 'type_a', 'type_b'])[1 + floor(coldiff.u(i, 110 + j, seed) * 3)::int] ||
			'","kind_b":"c' || j::text || '"}', ',' ORDER BY j), '') || ']')::jsonb AS doc
		FROM generate_series(1, floor(coldiff.u(i, 109, seed) * 3)::int) j
	) notes
	CROSS JOIN LATERAL (
		SELECT coalesce(string_agg('{"category":"' ||
			(ARRAY['catg_b', 'catg_j', 'catg_e', 'value', 'catg_c', 'catg_d', 'catg_k', 'misc'])[1 + floor(coldiff.u(i, 120 + j, seed) ^ 1.5 * 8)::int] ||
			'","val":' || (ARRAY['"catg_n"', '"catg_g"', 'null', '""', '""', '""'])[1 + floor(coldiff.u(i, 130 + j, seed) * 6)::int] ||
			',"dir_a":' || CASE WHEN coldiff.u(i, 141 + j, seed) < 0.004 THEN 'null' WHEN coldiff.u(i, 141 + j, seed) < 0.007 THEN '1'
				WHEN coldiff.u(i, 141 + j, seed) < 0.009 THEN 'true'
				ELSE (ARRAY['"up"', '"down"', '"flat"'])[1 + floor(coldiff.u(i, 140 + j, seed) * 3)::int] END ||
			',"score":' || CASE WHEN x < 0.03 THEN '"' || score::text || '"' WHEN x < 0.035 THEN '"n/a"' ELSE score::float8::text END ||
			',"words":["w"]}', ',' ORDER BY j), '') AS items
		FROM generate_series(1, floor(coldiff.u(i, 176, seed) ^ 1.3 * 6)::int) j
		CROSS JOIN LATERAL (SELECT coldiff.u(i, 150 + j, seed) AS x, round((coldiff.u(i, 160 + j, seed) * 10)::numeric, 1) AS score) v
	) parts $$;

-- items first_id .. last_id: entity ~ u^2 over the entities, 3% without a source, 60% without a product, dates 2022-01-01 .. 2025-10-31 (1% NULL), 3% soft-deleted
CREATE OR REPLACE FUNCTION coldiff.fx_wl(first_id int, last_id int, seed int DEFAULT 0) RETURNS bigint LANGUAGE sql AS $$
	WITH ins AS (
		INSERT INTO t_work
		SELECT i, 1 + floor(coldiff.u(i, 1, seed) ^ 2 * (SELECT max(id) FROM t_work_dim))::int,
			   CASE WHEN coldiff.u(i, 2, seed) < 0.03 THEN NULL ELSE 1 + floor(coldiff.u(i, 3, seed) * 12)::int END,
			   CASE WHEN coldiff.u(i, 4, seed) < 0.6 THEN NULL ELSE 1 + floor(coldiff.u(i, 5, seed) * 200)::int END,
			   CASE WHEN coldiff.u(i, 6, seed) < 0.01 THEN NULL ELSE date '2022-01-01' + floor(coldiff.u(i, 7, seed) * 1400)::int END,
			   timestamp '2022-01-01' + floor(coldiff.u(i, 8, seed) * 1400) * interval '1 day' + floor(coldiff.u(i, 9, seed) * 86400) * interval '1 second',
			   CASE WHEN coldiff.u(i, 10, seed) < 0.03 THEN timestamp '2025-11-02' + floor(coldiff.u(i, 11, seed) * 60) * interval '1 day' END,
			   CASE WHEN coldiff.u(i, 12, seed) < 0.05 THEN NULL ELSE (ARRAY['US', 'GB', 'DE', 'FR', 'ES', 'IT', 'NL', 'BR', 'JP', 'CA'])[1 + floor(coldiff.u(i, 13, seed) ^ 2 * 10)::int] END,
			   CASE WHEN coldiff.u(i, 14, seed) < 0.1 THEN NULL ELSE (ARRAY['solo', 'couple', 'family', 'group', 'business', 'other'])[1 + floor(coldiff.u(i, 15, seed) * 6)::int] END,
			   CASE WHEN coldiff.u(i, 16, seed) < 0.2 THEN NULL ELSE (ARRAY['leisure', 'work', 'event', 'transit', 'other'])[1 + floor(coldiff.u(i, 17, seed) * 5)::int] END,
			   payload.metrics, payload.notes, payload.doc, 't' || i % 50
		FROM generate_series(first_id, last_id) i CROSS JOIN LATERAL coldiff.wl_docs(i, seed) payload RETURNING 1)
	SELECT count(*) FROM ins $$;
SELECT coldiff.fx_wl(1, :n);
