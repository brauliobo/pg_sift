\set ECHO none
-- Regression test: lookup-dirty sift.maintain() on a bypass-only list_lookup
-- sift_preagg must re-certify lookup stamps and clear maint_due = 'derived_refresh',
-- while < 2.4 relations preserve their persisted format_minor.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA lk_bypass_maint;
SET search_path = lk_bypass_maint, public;

CREATE TABLE dim_ents (
	id   int PRIMARY KEY,
	kind text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dim_ents (id, kind)
SELECT g, 'k' || (g % 3)
FROM generate_series(1, 20) g;

CREATE INDEX dim_ents_col ON dim_ents USING sift_col (id, kind);

CREATE TABLE map_tbl (
	id       serial PRIMARY KEY,
	ent_kind text NOT NULL,
	raw_a    text NOT NULL,
	raw_b    text NOT NULL,
	mapped_a text,
	mapped_b text,
	acl_ids  int[]
) WITH (autovacuum_enabled = false);

INSERT INTO map_tbl (ent_kind, raw_a, raw_b, mapped_a, mapped_b, acl_ids)
VALUES
	('k0', 'a1', 'b1', 'm1', 's1', '{}'),
	('k1', 'a2', 'b2', 'm2', 's2', NULL);

CREATE INDEX map_tbl_col ON map_tbl
	USING sift_col (id, ent_kind, raw_a, raw_b, mapped_a, mapped_b, acl_ids);

CREATE TABLE facts (
	id         int NOT NULL,
	ent_id     int NOT NULL,
	d          date NOT NULL,
	deleted_at timestamptz,
	payload    jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, d, deleted_at, payload)
SELECT g,
	   1 + (g % 20),
	   DATE '2026-01-01' + (g % 30),
	   NULL,
	   jsonb_build_object(
		   'mapped', false,
		   'items', jsonb_build_array(
			   jsonb_build_object(
				   'raw_a', 'a' || (1 + (g % 2)),
				   'raw_b', 'b' || (1 + (g % 2)),
				   'tag',   'p' || (g % 3),
				   'val',   (1 + (g % 10))::double precision
			   )
		   )
	   )
FROM generate_series(1, 1000) g;

CREATE INDEX col_a ON facts USING sift_col (id, ent_id, d, deleted_at, payload)
WITH (key_order = 'ent_id, d');

CREATE INDEX preagg_a ON facts USING sift_preagg (
	ent_id,
	date_trunc('month', d::timestamp without time zone)
)
WITH (
	base = col_a,
	unnest = 'payload.items',
	dims = 'mapped_a, mapped_b',
	measures = 'avg(val), count(val), buckets(val, 4.0, 8.0), per_fact',
	element_enum = tag,
	list_lookup = 'ent_id -> dim_ents(id, kind) | map_tbl(ent_kind, raw_a=raw_a, raw_b=raw_b) -> (mapped_a, mapped_b) where COALESCE(acl_ids, ''{}''::int[]) = ''{}''::int[] AND mapped_a IS NOT NULL bypass payload.mapped',
	granularity = part
) WHERE deleted_at IS NULL;

-- Also build a Format 2.3 preagg to verify < 2.4 minor preservation
SET sift.format_version = '2.3';
CREATE INDEX preagg_23 ON facts USING sift_preagg (
	ent_id,
	date_trunc('month', d::timestamp without time zone)
)
WITH (
	base = col_a,
	unnest = 'payload.items',
	dims = 'mapped_a, mapped_b',
	measures = 'avg(val), count(val), per_fact',
	element_enum = tag,
	list_lookup = 'ent_id -> dim_ents(id, kind) | map_tbl(ent_kind, raw_a=raw_a, raw_b=raw_b) -> (mapped_a, mapped_b) where COALESCE(acl_ids, ''{}''::int[]) = ''{}''::int[] AND mapped_a IS NOT NULL bypass payload.mapped',
	granularity = part
) WHERE deleted_at IS NULL;
RESET sift.format_version;

VACUUM ANALYZE dim_ents, map_tbl, facts;

-- Dirty lookup table and maintain its journal
UPDATE map_tbl SET mapped_b = 's1_v2' WHERE id = 1;
SELECT 'map_maint', (sift.maintain('lk_bypass_maint.map_tbl_col')).status;

-- Before preagg maintain, maint_due must report derived_refresh
SELECT 'before_maint', state, maint_due
FROM sift.status('lk_bypass_maint.preagg_a');

-- Maintaining preagg_a must re-certify lookup stamps and clear maint_due
SELECT 'preagg_maint', (sift.maintain('lk_bypass_maint.preagg_a')).status;
SELECT 'after_lookup_maint', state, maint_due IS NULL, format_major, format_minor >= 4
FROM sift.status('lk_bypass_maint.preagg_a');

-- Maintaining preagg_23 must also clear maint_due while preserving minor <= 4 (never 2.5)
SELECT 'preagg_23_maint', (sift.maintain('lk_bypass_maint.preagg_23')).status;
SELECT 'after_23_maint', state, maint_due IS NULL, format_major, format_minor < 5
FROM sift.status('lk_bypass_maint.preagg_23');

-- Subsequent fact insert + maintain keeps maint_due clear and check clean
INSERT INTO facts (id, ent_id, d, deleted_at, payload)
VALUES (
	90001, 1, DATE '2026-02-05', NULL,
	'{"mapped":false,"items":[{"raw_a":"a1","raw_b":"b1","tag":"p0","val":7.0}]}'::jsonb
);
SELECT 'col_maint', (sift.maintain('lk_bypass_maint.col_a')).status;
SELECT 'preagg_maint_2', (sift.maintain('lk_bypass_maint.preagg_a')).status;

SELECT 'final_status', state, maint_due IS NULL
FROM sift.status('lk_bypass_maint.preagg_a');

SELECT 'final_health', health
FROM sift.indexes
WHERE relation = 'lk_bypass_maint.preagg_a'::regclass;

SELECT 'check_ok', count(*) = 0
FROM sift.check('lk_bypass_maint.preagg_a', true);

DROP SCHEMA lk_bypass_maint CASCADE;
DROP EXTENSION pg_sift;
