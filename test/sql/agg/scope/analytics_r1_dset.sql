-- Format 2.0 Scope Summary COUNT(DISTINCT member_col) via SiftScopeDSet (dset[0]):
-- verifies B0 + T1_shape_b_dist_entity plan hit ("Scope Source: Stored summary") and
-- exact PG-vs-Sift parity across settled rows, live L0 INSERT/UPDATE/DELETE, NULL
-- member_col rows, empty scopes, and multi-key merged scopes.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_clusters (
	id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	entity_id bigint NOT NULL,
	cluster_id bigint NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_clusters_active_pairs
	ON entity_clusters (entity_id, cluster_id)
	WHERE deleted_at IS NULL;

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	entity_id bigint,
	src_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO entity_clusters (entity_id, cluster_id) VALUES (1, 1), (2, 1), (2, 2), (3, 2);

-- 6,144 rows aligned with key_order = 'entity_id, event_date', plus NULL entity_id rows and ~0.4% soft deletes
INSERT INTO facts
SELECT
	g,
	CASE WHEN g % 300 = 0 THEN NULL ELSE ((g - 1) / 2048) + 1 END,
	((g - 1) % 4) + 1,
	CASE ((g - 1) / 2048) + 1
		WHEN 1 THEN DATE '2025-01-01' + ((g - 1) % 365)
		WHEN 2 THEN DATE '2024-01-01' + ((g - 1) % 365)
		ELSE DATE '2024-01-01' + ((g - 1) % 730)
	END,
	CASE WHEN g % 256 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00Z' ELSE NULL END,
	format('{"overall":%s,"overall_sub":%s}',
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 6144) g;

VACUUM (FREEZE, ANALYZE) facts, entity_clusters;

CREATE INDEX facts_cluster_col ON facts USING sift_col (
	id, entity_id, src_id, event_date, deleted_at, doc
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(3)'
);

-- Verify SIFT_SMETA_DSETS flag (1 << 19 = 524288) is set on summary header
SELECT (('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_cluster_col', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 524288) <> 0 AS has_dsets_flag;

CREATE FUNCTION pg_temp.check_scope(label text, q text, want_summary boolean DEFAULT true)
RETURNS TABLE(test_name text, parity_ok boolean, summary_hit boolean)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	plan_text text := '';
	sift_rows jsonb;
	pg_rows jsonb;
	hit boolean;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);

	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		plan_text := plan_text || l || E'\n';
	END LOOP;
	hit := plan_text ~ 'Custom Scan \(Sift Scope Summary\)' AND plan_text ~ 'Scope Source: Stored summary';

	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_rows;
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_rows;
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);

	IF sift_rows IS DISTINCT FROM pg_rows THEN
		RAISE EXCEPTION '% mismatch: sift=% pg=%', label, sift_rows, pg_rows;
	END IF;
	IF want_summary AND NOT hit THEN
		RAISE EXCEPTION '% missed Stored summary: %', label, plan_text;
	END IF;
	RETURN QUERY SELECT label, true, hit;
END $$;

CREATE FUNCTION pg_temp.run_suite(phase text, allow_by_key_join boolean DEFAULT false)
RETURNS TABLE(test_name text, parity_ok boolean, summary_hit boolean)
LANGUAGE sql AS $suite$
	SELECT * FROM pg_temp.check_scope(phase || '_B0_ctrl_scope_summary',
		$$SELECT round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
		         count(DISTINCT f.id) AS n_rows,
		         count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi,
		         count(*) FILTER (WHERE (f.doc->>'overall')::float8 < 6.0) AS n_lt6,
		         count(*) FILTER (WHERE (f.doc->>'overall')::float8 > 6.0 AND (f.doc->>'overall')::float8 < 8.0) AS n_mid,
		         count(*) FILTER (WHERE (f.doc->>'overall')::float8 <= 6.0) AS n_le6
		  FROM facts f
		  WHERE f.deleted_at IS NULL
		    AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
		    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)$$)
	UNION ALL
	SELECT * FROM pg_temp.check_scope(phase || '_T1_shape_b_dist_entity',
		$$SELECT round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
		         count(DISTINCT f.id) AS n_rows,
		         count(DISTINCT f.entity_id) AS n_ent,
		         count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi,
		         count(*) FILTER (WHERE (f.doc->>'overall')::float8 <= 6.0) AS n_le6,
		         count(*) FILTER (WHERE (f.doc->>'overall')::float8 > 6.0 AND (f.doc->>'overall')::float8 < 8.0) AS n_mid
		  FROM facts f
		  WHERE f.deleted_at IS NULL
		    AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
		    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)$$)
	UNION ALL
	SELECT * FROM pg_temp.check_scope(phase || '_by_key_dist_entity',
		$$SELECT ec.cluster_id, count(*)::bigint AS n_rows, count(DISTINCT f.entity_id) AS n_ent
		  FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
		  WHERE ec.deleted_at IS NULL AND f.deleted_at IS NULL
		  GROUP BY ec.cluster_id ORDER BY ec.cluster_id$$, NOT allow_by_key_join)
	UNION ALL
	SELECT * FROM pg_temp.check_scope(phase || '_multi_key_merge',
		$$SELECT count(*) AS n_rows, count(DISTINCT f.entity_id) AS n_ent
		  FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
		  WHERE ec.deleted_at IS NULL AND f.deleted_at IS NULL AND ec.cluster_id IN (1, 2)$$)
	UNION ALL
	SELECT * FROM pg_temp.check_scope(phase || '_by_month_dist_entity',
		$$SELECT date_trunc('month', f.event_date) AS mo, count(DISTINCT f.entity_id) AS n_ent, count(*) AS n_rows
		  FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
		  WHERE ec.deleted_at IS NULL AND f.deleted_at IS NULL AND ec.cluster_id = 1
		  GROUP BY 1 ORDER BY 1$$)
	UNION ALL
	SELECT * FROM pg_temp.check_scope(phase || '_empty_scope',
		$$SELECT count(DISTINCT f.entity_id) AS n_ent, count(*) AS n_rows
		  FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
		  WHERE ec.deleted_at IS NULL AND ec.cluster_id = 999$$);
$suite$;

-- 1. Settled baseline
SELECT * FROM pg_temp.run_suite('settled');

-- 2. Live L0 INSERT (existing entity in 2025 + NULL entity_id)
INSERT INTO facts VALUES
	(10001, 2, 1, DATE '2025-07-15', NULL, '{"overall":9.0,"overall_sub":8.5}'::jsonb),
	(10002, 2, 1, DATE '2025-07-16', NULL, '{"overall":7.0,"overall_sub":6.5}'::jsonb),
	(10003, NULL, 1, DATE '2025-07-17', NULL, '{"overall":5.0,"overall_sub":5.0}'::jsonb);
SELECT * FROM pg_temp.run_suite('l0_insert');

-- 3. Live L0 UPDATE (move row measure + soft delete)
UPDATE facts SET doc = '{"overall":5.5,"overall_sub":5.5}'::jsonb WHERE id = 10001;
UPDATE facts SET deleted_at = TIMESTAMPTZ '2025-08-01 00:00:00Z' WHERE id = 10002;
SELECT * FROM pg_temp.run_suite('l0_update');

-- 4. Live DELETE (completely delete entity 2 in 2025 and in 2024-01; tests SIFT_SUB_DSETS exact rebuild)
DELETE FROM facts WHERE id = 10001;
DELETE FROM facts WHERE entity_id = 2 AND event_date >= DATE '2024-01-01' AND event_date <= DATE '2024-02-01';
SELECT * FROM pg_temp.run_suite('l0_delete');

-- 5. Live pair edit (new entity 4 added to cluster 1 + L0 fact row)
INSERT INTO entity_clusters (entity_id, cluster_id) VALUES (4, 1);
INSERT INTO facts VALUES (10004, 4, 1, DATE '2025-09-01', NULL, '{"overall":9.2,"overall_sub":9.0}'::jsonb);
SELECT * FROM pg_temp.run_suite('pair_edit', true);

-- 6. Settled VACUUM + deletion vector parity
VACUUM facts;
SELECT * FROM pg_temp.run_suite('post_vacuum');

-- 7. Live settled-member pair-add (already-settled entity 3 added to cluster 1)
INSERT INTO entity_clusters (entity_id, cluster_id) VALUES (3, 1);
SELECT * FROM pg_temp.run_suite('settled_pair_add', true);

-- 8. Live settled-member pair soft-delete (entity 2 soft-deleted from cluster 1)
UPDATE entity_clusters SET deleted_at = TIMESTAMPTZ '2025-10-01 00:00:00Z'
WHERE entity_id = 2 AND cluster_id = 1 AND deleted_at IS NULL;
SELECT * FROM pg_temp.run_suite('settled_pair_softdel', true);

-- 9. Live settled-member pair DELETE (entity 3 hard-deleted from cluster 1)
DELETE FROM entity_clusters WHERE entity_id = 3 AND cluster_id = 1;
SELECT * FROM pg_temp.run_suite('settled_pair_delete', true);

DROP TABLE facts, entity_clusters;

-- 10. Settled-member live pair-add, pair soft-delete, and pair DELETE across int4 / int8 / text / uuid
CREATE FUNCTION pg_temp.setup_member_type(typ text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
	m1 text;
	m2 text;
	m3 text;
BEGIN
	m1 := CASE typ
		WHEN 'int4' THEN '1'
		WHEN 'int8' THEN '1'
		WHEN 'text' THEN '''ent-1'''
		ELSE '''00000000-0000-4000-8000-000000000001''::uuid'
	END;
	m2 := CASE typ
		WHEN 'int4' THEN '2'
		WHEN 'int8' THEN '2'
		WHEN 'text' THEN '''ent-2'''
		ELSE '''00000000-0000-4000-8000-000000000002''::uuid'
	END;
	m3 := CASE typ
		WHEN 'int4' THEN '3'
		WHEN 'int8' THEN '3'
		WHEN 'text' THEN '''ent-3'''
		ELSE '''00000000-0000-4000-8000-000000000003''::uuid'
	END;

	EXECUTE format(
		'CREATE TABLE ec_%1$s (
			id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
			entity_id %1$s NOT NULL,
			cluster_id bigint NOT NULL,
			deleted_at timestamptz
		) WITH (autovacuum_enabled = false)', typ);
	EXECUTE format(
		'CREATE UNIQUE INDEX ec_%1$s_active ON ec_%1$s (entity_id, cluster_id) WHERE deleted_at IS NULL',
		typ);
	EXECUTE format(
		'CREATE TABLE f_%1$s (
			id bigint PRIMARY KEY,
			entity_id %1$s,
			event_date date NOT NULL,
			deleted_at timestamptz,
			doc jsonb NOT NULL
		) WITH (autovacuum_enabled = false)', typ);

	EXECUTE format('INSERT INTO ec_%1$s (entity_id, cluster_id) VALUES (%2$s, 1), (%3$s, 1), (%3$s, 2), (%4$s, 2)',
		typ, m1, m2, m3);
	EXECUTE format(
		'INSERT INTO f_%1$s
		 SELECT g,
		        CASE WHEN g %% 300 = 0 THEN NULL
		             ELSE (ARRAY[%2$s, %3$s, %4$s])[1 + ((g - 1) / 512)]
		        END,
		        DATE ''2025-01-01'' + ((g - 1) %% 365),
		        CASE WHEN g %% 256 = 0 THEN TIMESTAMPTZ ''2025-06-01 00:00:00Z'' ELSE NULL END,
		        format(''{"overall":%%s}'', round((4.0 + (g %% 61) * 0.1)::numeric, 1))::jsonb
		 FROM generate_series(1, 1536) g',
		typ, m1, m2, m3);
END $$;

SELECT pg_temp.setup_member_type(t) FROM unnest(ARRAY['int4', 'int8', 'text', 'uuid']) t;
INSERT INTO ec_int8 (entity_id, cluster_id) VALUES (5000000001, 3), (1, 3);
INSERT INTO f_int8
SELECT 2000 + g, 5000000001, DATE '2025-01-01' + ((g - 1) % 365), NULL,
       format('{"overall":%s}', round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 64) g;

VACUUM (FREEZE, ANALYZE) f_int4, ec_int4, f_int8, ec_int8, f_text, ec_text, f_uuid, ec_uuid;

SELECT format(
	'CREATE INDEX f_%1$s_col ON f_%1$s USING sift_col (id, entity_id, event_date, deleted_at, doc)
	 WITH (
		key_order = ''entity_id, event_date'',
		paths = ''doc.* float8'',
		buckets = ''doc.*: [6.0, 8.0]'',
		track_changes = ''ctid'',
		scope = ''cluster_id: entity_id -> ec_%1$s(entity_id, cluster_id) using ec_%1$s_active max_multiplicity(3)''
	 )', t)
FROM unnest(ARRAY['int4', 'int8', 'text', 'uuid']) t \gexec

CREATE FUNCTION pg_temp.check_member_type(typ text)
RETURNS TABLE(test_name text, parity_ok boolean, summary_hit boolean)
LANGUAGE plpgsql AS $$
DECLARE
	m2 text;
	m3 text;
	q_c1 text;
	q_merge text;
BEGIN
	m2 := CASE typ
		WHEN 'int4' THEN '2'
		WHEN 'int8' THEN '2'
		WHEN 'text' THEN '''ent-2'''
		ELSE '''00000000-0000-4000-8000-000000000002''::uuid'
	END;
	m3 := CASE typ
		WHEN 'int4' THEN '3'
		WHEN 'int8' THEN '3'
		WHEN 'text' THEN '''ent-3'''
		ELSE '''00000000-0000-4000-8000-000000000003''::uuid'
	END;
	q_c1 := format(
		'SELECT round(avg((f.doc->>''overall'')::float8)::numeric, 6) AS avg_v,
		        count(DISTINCT f.entity_id) AS n_ent,
		        count(*) AS n_rows
		 FROM f_%1$s f
		 WHERE f.deleted_at IS NULL
		   AND f.event_date >= DATE ''2025-01-01'' AND f.event_date <= DATE ''2025-12-31''
		   AND f.entity_id IN (SELECT entity_id FROM ec_%1$s WHERE deleted_at IS NULL AND cluster_id = 1)', typ);
	q_merge := format(
		'SELECT count(*) AS n_rows, count(DISTINCT f.entity_id) AS n_ent
		 FROM f_%1$s f JOIN ec_%1$s ec ON ec.entity_id = f.entity_id
		 WHERE ec.deleted_at IS NULL AND f.deleted_at IS NULL AND ec.cluster_id IN (1, 2)', typ);

	RETURN QUERY SELECT * FROM pg_temp.check_scope(typ || '_settled_c1', q_c1);
	RETURN QUERY SELECT * FROM pg_temp.check_scope(typ || '_settled_merge', q_merge);

	EXECUTE format('INSERT INTO ec_%1$s (entity_id, cluster_id) VALUES (%2$s, 1)', typ, m3);
	RETURN QUERY SELECT * FROM pg_temp.check_scope(typ || '_pair_add_c1', q_c1);
	RETURN QUERY SELECT * FROM pg_temp.check_scope(typ || '_pair_add_merge', q_merge);

	EXECUTE format(
		'UPDATE ec_%1$s SET deleted_at = TIMESTAMPTZ ''2025-10-01 00:00:00Z''
		 WHERE entity_id = %2$s AND cluster_id = 1 AND deleted_at IS NULL', typ, m2);
	RETURN QUERY SELECT * FROM pg_temp.check_scope(typ || '_pair_softdel_c1', q_c1);
	RETURN QUERY SELECT * FROM pg_temp.check_scope(typ || '_pair_softdel_merge', q_merge);

	EXECUTE format('DELETE FROM ec_%1$s WHERE entity_id = %2$s AND cluster_id = 1', typ, m3);
	RETURN QUERY SELECT * FROM pg_temp.check_scope(typ || '_pair_delete_c1', q_c1);
	RETURN QUERY SELECT * FROM pg_temp.check_scope(typ || '_pair_delete_merge', q_merge);
END $$;

SELECT c.* FROM unnest(ARRAY['int4', 'int8', 'text', 'uuid']) t, LATERAL pg_temp.check_member_type(t) c;

-- Verify overflowed (> UINT32_MAX) settled-member pair-delete parity on int8
DELETE FROM ec_int8 WHERE entity_id = 5000000001 AND cluster_id = 3;
SELECT * FROM pg_temp.check_scope('int8_overflow_pair_delete',
	$$SELECT count(*) AS n_rows, count(DISTINCT f.entity_id) AS n_ent
	  FROM f_int8 f
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id IN (SELECT entity_id FROM ec_int8 WHERE deleted_at IS NULL AND cluster_id = 3)$$, true);

DROP TABLE f_int4, ec_int4, f_int8, ec_int8, f_text, ec_text, f_uuid, ec_uuid;

RESET TimeZone;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
