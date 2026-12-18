# Concurrent journal writes must invalidate per-scan MVCC verdicts on stored list-lookup
# two-level preaggregates across segments and stored indexes, while preserving exact MVCC
# snapshot visibility for in-flight, committed, rolled-back, and repeatable-read sessions.
# requires: build col

setup
{
	CREATE UNLOGGED TABLE iso_lk_entities (
		id int PRIMARY KEY,
		kind text NOT NULL
	) WITH (autovacuum_enabled = off);
	INSERT INTO iso_lk_entities SELECT i, 'k' || (i % 3) FROM generate_series(1, 24) i;

	CREATE UNLOGGED TABLE iso_lk_rules (
		id int PRIMARY KEY,
		kind text NOT NULL,
		tag text NOT NULL,
		code text NOT NULL,
		label text,
		band text
	) WITH (autovacuum_enabled = off);
	INSERT INTO iso_lk_rules
	SELECT row_number() OVER (), k, t, c, 'L_' || t, 'B_' || c
	FROM unnest(ARRAY['k0', 'k1', 'k2']) k
	CROSS JOIN unnest(ARRAY['t1', 't2', 't3', 't4']) t
	CROSS JOIN unnest(ARRAY['c1', 'c2']) c;
	CREATE UNIQUE INDEX iso_lk_rules_lookup_idx ON iso_lk_rules (kind, tag, code);

	CREATE UNLOGGED TABLE iso_lk_facts (
		id int PRIMARY KEY,
		entity_id int NOT NULL,
		event_date date NOT NULL,
		doc jsonb NOT NULL
	) WITH (autovacuum_enabled = off);

	CREATE INDEX iso_lk_entities_col ON iso_lk_entities USING sift_col (id, kind)
		WITH (track_changes = 'id');
	CREATE INDEX iso_lk_rules_col ON iso_lk_rules USING sift_col (id)
		WITH (track_changes = 'id');
	CREATE INDEX iso_lk_facts_col ON iso_lk_facts USING sift_col (id, entity_id, event_date, doc)
		WITH (key_order = 'entity_id, event_date',
		      paths = 'doc.fixed astext, doc.items[].tag astext, doc.items[].code astext, doc.items[].val float8',
		      preagg = 'off');

	INSERT INTO iso_lk_facts
	SELECT i, 1 + (i % 24), date '2025-01-01' + ((i * 5) % 90),
	       jsonb_build_object('items', jsonb_build_array(
	         jsonb_build_object('tag', 't' || (1 + (i % 4)), 'code', 'c' || (1 + (i % 2)), 'val', (1 + (i % 9))::float8)))
	       || CASE WHEN i % 2048 = 0 THEN jsonb_build_object('fixed', true) ELSE jsonb_build_object() END
	FROM generate_series(1, 8192) i;
	SELECT sift.col_promote('iso_lk_facts_col');

	CREATE INDEX iso_lk_facts_full_preagg ON iso_lk_facts
		USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
		WITH (base = iso_lk_facts_col,
		      unnest = 'doc.items',
		      dims = 'label, band',
		      measures = 'avg(val), count(val), per_fact',
		      list_lookup = 'entity_id -> iso_lk_entities(id, kind) | iso_lk_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed',
		      granularity = part);

	CREATE INDEX iso_lk_facts_lbl_preagg ON iso_lk_facts
		USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
		WITH (base = iso_lk_facts_col,
		      unnest = 'doc.items',
		      dims = 'label',
		      measures = 'avg(val), count(val), per_fact',
		      list_lookup = 'entity_id -> iso_lk_entities(id, kind) | iso_lk_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed',
		      granularity = part);

	INSERT INTO iso_lk_facts
	SELECT i, 1 + (i % 24), date '2025-01-01' + ((i * 5) % 90),
	       jsonb_build_object('items', jsonb_build_array(
	         jsonb_build_object('tag', 't' || (1 + (i % 4)), 'code', 'c' || (1 + (i % 2)), 'val', (1 + (i % 9))::float8)))
	       || CASE WHEN i % 2048 = 0 THEN jsonb_build_object('fixed', true) ELSE jsonb_build_object() END
	FROM generate_series(8193, 16384) i;
	SELECT sift.col_promote('iso_lk_facts_col');
	SELECT sift.col_maintain('iso_lk_facts_col');
}

setup { VACUUM (ANALYZE) iso_lk_entities, iso_lk_rules, iso_lk_facts; }

setup
{
	CREATE FUNCTION iso_lk_check() RETURNS text LANGUAGE plpgsql AS $$
	DECLARE
		q constant text := $q$
			WITH expanded AS (
				SELECT f.id, f.entity_id,
				       CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.tag ELSE r.label END AS label,
				       it.val
				FROM iso_lk_facts f
				JOIN iso_lk_entities e ON e.id = f.entity_id
				CROSS JOIN LATERAL (
					SELECT tag, code, val
					FROM jsonb_to_recordset(f.doc['items']) AS it(tag text, code text, val float8)
					WHERE val IS NOT NULL
				) it
				LEFT JOIN LATERAL (
					SELECT m.label
					FROM iso_lk_rules m
					WHERE m.label IS NOT NULL AND m.kind = e.kind AND m.tag = it.tag AND m.code = it.code
					  AND NOT jsonb_exists(f.doc, 'fixed')
					LIMIT 1
				) r ON true
				WHERE f.event_date BETWEEN date '2025-02-01' AND date '2025-02-28'
			),
			per_fact AS (
				SELECT id, entity_id, label, avg(val) AS v, count(id) AS n
				FROM expanded
				WHERE label IS NOT NULL
				GROUP BY 1, 2, 3
			)
			SELECT label, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn,
			       count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne
			FROM per_fact
			GROUP BY 1
			ORDER BY 1
		$q$;
		v_ab int;
		v_ba int;
		v_has_upd bool;
	BEGIN
		PERFORM set_config('sift.enable_agg', 'on', true);
		PERFORM set_config('sift.enable_scan', 'on', true);
		PERFORM set_config('sift.enable_col_scan', 'on', true);
		EXECUTE 'CREATE TEMP TABLE iso_lk_on AS ' || q;
		PERFORM set_config('sift.enable_agg', 'off', true);
		PERFORM set_config('sift.enable_scan', 'off', true);
		PERFORM set_config('sift.enable_col_scan', 'off', true);
		EXECUTE 'CREATE TEMP TABLE iso_lk_off AS ' || q;
		PERFORM set_config('sift.enable_agg', 'on', true);
		PERFORM set_config('sift.enable_scan', 'on', true);
		PERFORM set_config('sift.enable_col_scan', 'on', true);
		SELECT count(*) INTO v_ab FROM (TABLE iso_lk_on EXCEPT ALL TABLE iso_lk_off) d;
		SELECT count(*) INTO v_ba FROM (TABLE iso_lk_off EXCEPT ALL TABLE iso_lk_on) d;
		SELECT EXISTS (SELECT 1 FROM iso_lk_on WHERE label = 'L_changed') INTO v_has_upd;
		DROP TABLE iso_lk_on, iso_lk_off;
		RETURN format('diff=%s/%s changed=%s', v_ab, v_ba, v_has_upd);
	END $$;
}

teardown
{
	DROP FUNCTION iso_lk_check();
	DROP TABLE iso_lk_facts, iso_lk_rules, iso_lk_entities;
}

session s1
setup { SET max_parallel_workers_per_gather = 0; SET jit = off; SET sift.async_maintenance = off; }
step s1run { SELECT iso_lk_check(); }

session s2
setup { SET max_parallel_workers_per_gather = 0; SET jit = off; SET sift.async_maintenance = off; }
step s2rr { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) > 0 AS snap_ready FROM iso_lk_rules; }
step s2run { SELECT iso_lk_check(); }
step s2end { COMMIT; }

session s3
step s3begin { BEGIN; }
step s3upd { UPDATE iso_lk_rules SET label = 'L_changed' WHERE kind = 'k0' AND tag = 't1' AND code = 'c1'; }
step s3reset { UPDATE iso_lk_rules SET label = 'L_t1' WHERE kind = 'k0' AND tag = 't1' AND code = 'c1'; }
step s3commit { COMMIT; }
step s3abort { ROLLBACK; }
step s3vacuum { VACUUM iso_lk_rules; }

# In-flight write does not leak, committed write invalidates stored preagg verdict, repeatable-read keeps its snapshot
permutation s1run s2rr s3begin s3upd s1run s3commit s1run s2run s2end s2run s3reset s3vacuum s1run
# Rolled-back write trimmed by vacuum leaves stored preagg parity intact
permutation s1run s3begin s3upd s3abort s3vacuum s1run
