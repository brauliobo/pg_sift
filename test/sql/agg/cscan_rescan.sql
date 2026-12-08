-- Parameterized LATERAL / Nested Loop ReScan across Sift CustomScan nodes:
-- verifies that ps_ProjInfo, ps_ExprContext, and ss_ScanTupleSlot never leak or return stale rows across rescans
-- (including empty inner runs followed by non-empty runs and projected outer expressions).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET TimeZone = 'UTC';
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;

-- Outer driver: g = 99 produces 0 rows in parameterized scans, followed by g = 3 and g = 1.
CREATE TABLE cr_outer (seq int PRIMARY KEY, g int NOT NULL, bias int NOT NULL, tag text NOT NULL);
INSERT INTO cr_outer VALUES
	(1, 1, 100, 'alpha'),
	(2, 2, 200, 'beta'),
	(3, 99, 300, 'missing'),
	(4, 3, 400, 'gamma'),
	(5, 1, 500, 'alpha');

CREATE TABLE cr_fact (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL, tag text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO cr_fact
SELECT i, 1 + i % 4, (i * 7) % 50, CASE i % 3 WHEN 0 THEN 'alpha' WHEN 1 THEN 'beta' ELSE 'gamma' END
FROM generate_series(1, 2400) i;
CREATE INDEX cr_fact_col ON cr_fact USING sift_col (id, grp, val, tag);

CREATE TABLE cr_stream (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO cr_stream SELECT i, 1 + (i - 1) / 400, (i * 11) % 37 FROM generate_series(1, 2400) i;
CREATE INDEX cr_stream_col ON cr_stream USING sift_col (grp, id, val) WITH (key_order = 'grp, id', preagg = 'off');

CREATE TABLE cr_dim (id int NOT NULL, kind text NOT NULL);
INSERT INTO cr_dim VALUES (1, 'alpha'), (2, 'beta'), (3, 'gamma'), (4, 'delta'), (1, 'alpha');

CREATE TABLE cr_groups (entity_id int NOT NULL, group_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
INSERT INTO cr_groups SELECT e, 1 + e % 3, NULL FROM generate_series(1, 30) e;
CREATE UNIQUE INDEX cr_groups_ix ON cr_groups (entity_id, group_id) WHERE deleted_at IS NULL;

CREATE TABLE cr_scope (id bigint PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, kind text NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO cr_scope SELECT i, 1 + i % 30, date '2025-01-01' + i % 30, 'k' || (i % 3), (i * 5) % 40 FROM generate_series(1, 3000) i;
CREATE INDEX cr_scope_col ON cr_scope USING sift_col (id, entity_id, event_date, kind, amount)
WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> cr_groups(entity_id, group_id)', track_changes = 'ctid');

CREATE TABLE cr_two (id int PRIMARY KEY, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO cr_two
SELECT i, jsonb_build_object('parts', jsonb_build_array(
	jsonb_build_object('k', 'k' || (i % 3), 'n', i % 9),
	jsonb_build_object('k', 'k' || (i % 4), 'n', i % 5)))
FROM generate_series(1, 1200) i;
CREATE INDEX cr_two_col ON cr_two USING sift_col (id, doc) WITH (paths = 'doc.parts[]{k text, n float8}');

CREATE TABLE cr_ad (k int NOT NULL, ts bigint NOT NULL, px int NOT NULL, PRIMARY KEY (k, ts)) USING sift_table;
SELECT sift.table_set_option('cr_ad', 'key_order', 'k, ts');
INSERT INTO cr_ad SELECT 1 + g % 4, g::bigint * 13, (g * 3) % 100 FROM generate_series(1, 800) g;
CREATE TABLE cr_af (k int NOT NULL, ts bigint NOT NULL, id int NOT NULL, PRIMARY KEY (k, ts, id)) USING sift_table;
SELECT sift.table_set_option('cr_af', 'key_order', 'k, ts');
INSERT INTO cr_af SELECT 1 + g % 4, g::bigint * 10 + g % 5, g FROM generate_series(1, 800) g;
SELECT sift.table_maintain(t) IS NOT NULL FROM unnest(ARRAY['cr_af', 'cr_ad']) t;

CREATE TABLE cr_big_d (id int PRIMARY KEY, grp int NOT NULL, w int NOT NULL, pad text NOT NULL);
INSERT INTO cr_big_d SELECT i, 1 + i % 4, i % 19, repeat('p', 80) FROM generate_series(1, 1200) i;

VACUUM (FREEZE, ANALYZE) cr_fact, cr_stream, cr_scope, cr_two, cr_af, cr_ad;
ANALYZE cr_outer, cr_dim, cr_groups, cr_big_d;

CREATE FUNCTION cr_check(label text, q text, want_provider text, force_no_sort bool DEFAULT false, tight_mem bool DEFAULT false)
RETURNS TABLE (name text, provider text, matched bool, nrows bigint, diff bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	name := label;
	provider := 'PG';
	SET LOCAL seq_page_cost = 10000;
	SET LOCAL random_page_cost = 10000;
	SET LOCAL enable_memoize = off;
	SET LOCAL enable_hashjoin = off;
	SET LOCAL enable_mergejoin = off;
	SET LOCAL enable_material = off;
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	IF force_no_sort THEN
		SET LOCAL enable_sort = off;
		SET LOCAL enable_incremental_sort = off;
	END IF;
	IF tight_mem THEN
		SET LOCAL work_mem = '64kB';
		SET LOCAL hash_mem_multiplier = 1;
		SET LOCAL enable_hashjoin = on;
		SET LOCAL sift.agg_force = on;
	END IF;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ ('Custom Scan \(' || want_provider || '\)') THEN
			provider := want_provider;
		END IF;
	END LOOP;
	matched := (provider = want_provider);
	EXECUTE format('CREATE TEMP TABLE cr_on ON COMMIT DROP AS SELECT row_number() OVER () AS rn, x::text AS r FROM (%s) x', q);
	RESET enable_seqscan;
	RESET enable_indexscan;
	RESET enable_bitmapscan;
	RESET enable_indexonlyscan;
	IF force_no_sort THEN
		RESET enable_sort;
		RESET enable_incremental_sort;
	END IF;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE cr_off ON COMMIT DROP AS SELECT row_number() OVER () AS rn, x::text AS r FROM (%s) x', q);
	RESET sift.enable_agg;
	IF tight_mem THEN
		RESET work_mem;
		RESET hash_mem_multiplier;
		RESET sift.agg_force;
	END IF;
	RESET enable_material;
	RESET enable_mergejoin;
	RESET enable_hashjoin;
	RESET enable_memoize;
	RESET random_page_cost;
	RESET seq_page_cost;
	nrows := (SELECT count(*) FROM cr_off);
	diff := (SELECT count(*) FROM ((SELECT r FROM cr_on EXCEPT ALL SELECT r FROM cr_off) UNION ALL (SELECT r FROM cr_off EXCEPT ALL SELECT r FROM cr_on)) d);
	DROP TABLE cr_on, cr_off;
	RETURN NEXT;
END $$;

SELECT * FROM cr_check('agg_grouped',
	'SELECT p.seq, s.grp, s.tot, s.tag_u FROM cr_outer p CROSS JOIN LATERAL (SELECT grp, sum(val) + p.bias AS tot, upper(min(tag)) AS tag_u FROM cr_fact WHERE grp = p.g GROUP BY grp) s ORDER BY p.seq, s.grp',
	'Sift Aggregate');

SELECT * FROM cr_check('agg_ungrouped',
	'SELECT p.seq, s.c, s.tot FROM cr_outer p CROSS JOIN LATERAL (SELECT count(*) AS c, sum(val) + p.bias AS tot FROM cr_fact WHERE grp = p.g) s ORDER BY p.seq',
	'Sift Aggregate');

SELECT * FROM cr_check('stream',
	'SELECT p.seq, s.grp, s.c, s.tot + p.bias AS adj FROM cr_outer p CROSS JOIN (SELECT grp, count(*) AS c, sum(val) AS tot FROM cr_stream GROUP BY grp) s ORDER BY p.seq, s.grp',
	'Sift Streaming Aggregate');

SELECT * FROM cr_check('ordered_param',
	'SELECT p.seq, s.id, s.adj FROM cr_outer p CROSS JOIN LATERAL (SELECT id, val + p.bias AS adj FROM cr_stream WHERE grp = p.g ORDER BY grp DESC, id DESC LIMIT 2) s ORDER BY p.seq, s.id',
	'Sift Ordered Scan');

SELECT * FROM cr_check('topn_rewind',
	'SELECT p.seq, s.id, s.val + p.bias AS adj FROM cr_outer p CROSS JOIN (SELECT id, val FROM cr_fact ORDER BY id DESC LIMIT 2) s ORDER BY p.seq, s.id',
	'Sift Top-N');

SELECT * FROM cr_check('window',
	'SELECT p.seq, s.id, s.run_sum FROM cr_outer p CROSS JOIN LATERAL (SELECT id, sum(val) OVER (PARTITION BY grp ORDER BY id) + p.bias AS run_sum FROM cr_fact WHERE grp = p.g ORDER BY id LIMIT 3) s ORDER BY p.seq, s.id',
	'Sift Window');

SELECT * FROM cr_check('first',
	'SELECT p.seq, s.grp, s.first_v FROM cr_outer p CROSS JOIN LATERAL (SELECT DISTINCT ON (grp) grp, val + p.bias AS first_v FROM cr_fact WHERE grp = p.g ORDER BY grp, id DESC) s ORDER BY p.seq, s.grp',
	'Sift Distinct On', true, false);

SELECT * FROM cr_check('scope_summary',
	'SELECT p.seq, s.kind, s.tot FROM cr_outer p CROSS JOIN LATERAL (SELECT kind, sum(amount) + p.bias AS tot FROM cr_scope f WHERE f.entity_id IN (SELECT entity_id FROM cr_groups g WHERE g.group_id = p.g AND g.deleted_at IS NULL) GROUP BY kind) s ORDER BY p.seq, s.kind',
	'Sift Scope Summary');

SELECT * FROM cr_check('two_level',
	'SELECT p.seq, s.k, round(s.a, 4) + p.bias AS adj, s.ids FROM cr_outer p CROSS JOIN (WITH b AS NOT MATERIALIZED (SELECT t.id rid, p2.k, p2.n FROM cr_two t, jsonb_to_recordset(t.doc -> ''parts'') p2(k text, n float8)) SELECT k, avg(a)::numeric AS a, count(DISTINCT rid) AS ids FROM (SELECT rid, k, avg(n) a FROM b GROUP BY rid, k UNION ALL SELECT rid, NULL::text, avg(n) FROM b GROUP BY rid) x GROUP BY k) s ORDER BY p.seq, s.k NULLS LAST',
	'Sift Two-Level Aggregate');

SELECT * FROM cr_check('hash_join',
	'SELECT p.seq, s.id, s.w + p.bias AS adj FROM cr_outer p CROSS JOIN (SELECT f.id, d.w FROM cr_fact f JOIN cr_big_d d ON d.id = f.id OFFSET 0) s ORDER BY p.seq, s.id',
	'Sift Hash Join', false, true);

SELECT * FROM cr_check('asof_join',
	'SELECT p.seq, s.id, s.adj FROM cr_outer p CROSS JOIN LATERAL (SELECT f.id, x.px + p.bias AS adj FROM cr_af f LEFT JOIN LATERAL (SELECT px FROM cr_ad d WHERE d.k = f.k AND d.ts <= f.ts ORDER BY d.ts DESC LIMIT 1) x ON true WHERE f.k = p.g ORDER BY f.id LIMIT 3) s ORDER BY p.seq, s.id',
	'Sift As-Of Join');

SELECT * FROM cr_check('join_key_push',
	'SELECT p.seq, s.tag, s.tot FROM cr_outer p CROSS JOIN LATERAL (SELECT f.tag, sum(f.val) + p.bias AS tot FROM cr_fact f WHERE EXISTS (SELECT 1 FROM cr_dim d WHERE d.id = f.grp AND d.kind = p.tag) GROUP BY f.tag) s ORDER BY p.seq, s.tag',
	'Sift Join Key Aggregate');

DROP FUNCTION cr_check(text, text, text, bool, bool);
DROP TABLE cr_outer, cr_fact, cr_stream, cr_dim, cr_groups, cr_scope, cr_two, cr_ad, cr_af, cr_big_d;
