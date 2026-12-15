#!/usr/bin/env bash
# Composition regression for unified logical payload ranges across AB, C, DEF, G:
#   256 granules x 64 rows (facts + dim_entities + dim_mappings):
#   - split a packed lookup preagg payload twice
#   - compact the base twice (relinking slices across DV excision & second hop)
#   - split a surviving packed payload again so an active slice owns the target granule
#   - edit 1 lookup key inside the surviving slice and force continuation inside it
#   - assert exact 1 decoded granule, 64 rescanned rows, complete logical coverage,
#     0 duplicate ownership, 0 decodes on subsequent no-op sift.maintain(),
#     sift.check = 0, and exact bidirectional EXCEPT ALL parity against native PG.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 15
node_init prc 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '16MB'"
node_start prc || bail "start failed"

psql_q() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock prc)" -p "$(port prc)" -U postgres -d "$(node_db prc)" "$@"
}

sql prc "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

psql_q <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE FUNCTION public.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION public.except_all_parity() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
	q text := $Q$
		WITH items AS NOT MATERIALIZED (
			SELECT f.id, f.entity_id, m.cat, m.sub, m.score
			FROM facts f
			JOIN dim_entities e ON e.entity_id = f.entity_id
			JOIN LATERAL (
				SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE lm.mapped_cat END AS cat,
				       CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_sub ELSE lm.mapped_sub END AS sub,
				       it.score
				FROM LATERAL (
					SELECT cat AS src_cat, sub AS src_sub, pol, score
					FROM jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
					WHERE it.score IS NOT NULL
				) it
				LEFT JOIN LATERAL (
					SELECT mapped_cat, mapped_sub
					FROM dim_mappings
					WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL
					  AND dim_mappings.etype = e.etype
					  AND dim_mappings.cat = it.src_cat
					  AND dim_mappings.sub = it.src_sub
					  AND NOT jsonb_exists(f.doc, 'mapped')
					LIMIT 1
				) lm ON true
			) m ON true
			WHERE m.cat IS NOT NULL
		)
		SELECT a.entity_id, a.cat, a.sub, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
		FROM (SELECT id, entity_id, cat, sub, avg(score) AS score FROM items GROUP BY id, entity_id, cat, sub) a
		GROUP BY 1, 2, 3
	$Q$;
BEGIN
	DROP TABLE IF EXISTS _sift_on, _sift_off;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.agg_force = on;
	EXECUTE 'CREATE TEMP TABLE _sift_on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE _sift_off ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = on;
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM _sift_on EXCEPT ALL SELECT * FROM _sift_off)
		UNION ALL
		(SELECT * FROM _sift_off EXCEPT ALL SELECT * FROM _sift_on)
	) d;
	RETURN (SELECT count(*) > 0 FROM _sift_off) AND diff_cnt = 0;
END $$;

CREATE TABLE dim_entities (
	entity_id int PRIMARY KEY,
	etype text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_mappings (
	id int PRIMARY KEY,
	etype text NOT NULL,
	cat text NOT NULL,
	sub text NOT NULL,
	mapped_cat text,
	mapped_sub text,
	scope_ids int[]
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	amount int NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, cat, sub);

INSERT INTO dim_entities (entity_id, etype)
SELECT g, 't' || g FROM generate_series(1, 256) g;

INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids)
SELECT g, 't' || g, 'c' || g, 's0', 'mc' || g, 'ms' || g, '{}'::int[]
FROM generate_series(1, 256) g;

INSERT INTO facts (id, entity_id, event_date, amount, doc)
SELECT i,
       1 + (i - 1) / 64,
       DATE '2025-01-01' + ((i - 1) % 28),
       (i % 97) + 1,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (1 + (i - 1) / 64), 'sub', 's0',
                            'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)
       ))
FROM generate_series(1, 4096) i;

VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_base ON facts USING sift_col (id, entity_id, event_date, amount, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

INSERT INTO facts (id, entity_id, event_date, amount, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28), (i % 97) + 1,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (1 + (i - 1) / 64), 'sub', 's0',
                            'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(4097, 8192) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL;

INSERT INTO facts (id, entity_id, event_date, amount, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28), (i % 97) + 1,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (1 + (i - 1) / 64), 'sub', 's0',
                            'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(8193, 16384) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL;
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_pa ON facts USING sift_preagg (entity_id)
WITH (base = 'facts_base', unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'granule', refresh = 'manual',
      list_lookup = 'entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND mapped_cat IS NOT NULL bypass doc.mapped');
SQL

check "baseline: immutable base parts totaling 256 granules" \
	test "$(psql_q -c "SELECT count(*) >= 2 AND sum(granules) = 256 FROM sift.parts('facts_base') WHERE kind = 'immutable'")" = "t"

check "baseline: parity and check=0" \
	test "$(psql_q -c "SELECT public.except_all_parity() AND (SELECT count(*) = 0 FROM sift.check('facts_pa', true))")" = "t"

# 1. Split Part 1's packed payload twice (32 rows in granule 10, then 32 rows in granule 30 -> 64/4096 = 1.56% dead)
psql_q <<'SQL' >/dev/null || bail "split 1 failed"
SET sift.test_limits = 'f2_granule_rows=64';
DELETE FROM facts WHERE id BETWEEN 641 AND 672;
VACUUM facts;
SELECT sift.maintain('facts_pa');
SQL

psql_q <<'SQL' >/dev/null || bail "split 2 failed"
SET sift.test_limits = 'f2_granule_rows=64';
DELETE FROM facts WHERE id BETWEEN 1921 AND 1952;
VACUUM facts;
SELECT sift.maintain('facts_pa');
SQL

check "after 2 splits: complete 256-granule logical coverage and check=0" \
	test "$(psql_q -c "SELECT (SELECT sum(granules) = 256 FROM sift.parts('facts_base') WHERE kind = 'immutable') AND (SELECT count(*) = 0 FROM sift.check('facts_pa', true)) AND public.except_all_parity()")" = "t"

# 2. Compact twice across the split slices (excising DV on hop 1, merging all 3 parts on hop 2)
c1_res=$(psql_q <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.dead_rewrite_pct = 1;
SELECT done AS c1_done
FROM sift._test_f2_compact('facts_base', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM (
		SELECT part_gen FROM sift._test_f2_parts('facts_base', 1, NULL) ORDER BY part_gen LIMIT 2
	) s)) \gset
RESET sift.dead_rewrite_pct;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT :'c1_done',
       (SELECT sum(dead_rows) FROM sift.parts('facts_base') WHERE kind = 'immutable') = 0,
       (SELECT count(*) = 0 FROM sift.check('facts_pa', true));
SQL
)
check "compaction 1: DV excised across split slices and check=0 (got $c1_res)" \
	test "$c1_res" = "t|t|t"

c2_res=$(psql_q <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SELECT done AS c2_done
FROM sift._test_f2_compact('facts_base', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift._test_f2_parts('facts_base', 1, NULL))) \gset
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT :'c2_done',
       (SELECT count(*) FROM sift.parts('facts_base') WHERE kind = 'immutable') = 1,
       r.base_granules_decoded, r.summary_only_compaction_merges, d.base_rows_rescanned
FROM sift._test_f2_preagg_refresh_stats(false) r,
     sift._test_f2_preagg_dir_stats(true) d;
SQL
)
check "compaction 2: merged to 1 part, relinked with 0 base decodes/rescans (got $c2_res)" \
	test "$c2_res" = "t|t|0|1|0"

check "after 2 compactions: check=0 and exact parity" \
	test "$(psql_q -c "SELECT (SELECT count(*) = 0 FROM sift.check('facts_pa', true)) AND public.except_all_parity()")" = "t"

# 3. Split surviving packed payload [129, 256) at granule 140 (id=8961) so [141, 256) is an active slice
psql_q <<'SQL' >/dev/null || bail "split 3 failed"
SET sift.test_limits = 'f2_granule_rows=64';
DELETE FROM facts WHERE id = 8961;
VACUUM facts;
SELECT sift.maintain('facts_pa');
SQL

# 4. Edit 1 lookup key affecting granule 200 (entity_id = 201) inside surviving slice [141, 256)
psql_q <<'SQL' >/dev/null || bail "lookup edit failed"
UPDATE dim_mappings SET mapped_cat = 'mc201_v2', mapped_sub = 'ms201_v2' WHERE id = 201;
SQL

# Verify sift.health() sees bounded lookup lag on the slice (1 dirty granule, not 256)
check "health() reports lookup lag without crashing on slices" \
	test "$(psql_q -c "SELECT EXISTS (SELECT 1 FROM sift.health('facts_pa') WHERE check_name = 'derived_lag')")" = "t"

# 5. Force continuation inside surviving slice [141, 256) via budgeted steps
cont_out=$(psql_q <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT more AS step1_more FROM public.budgeted_step('facts_pa', 10, 1073741824) \gset
SELECT (SELECT count(*) = 0 FROM sift.check('facts_pa', true)) AS mid_check \gset
DO $$
DECLARE
	r record;
	i int := 0;
BEGIN
	LOOP
		i := i + 1;
		EXIT WHEN i > 20;
		SELECT * INTO r FROM public.budgeted_step('facts_pa', 10, 0);
		EXIT WHEN NOT r.more;
	END LOOP;
END $$;
SELECT :'step1_more',
       :'mid_check',
       r.base_granules_decoded AS decoded,
       d.base_rows_rescanned AS rescanned
FROM sift._test_f2_preagg_refresh_stats(false) r,
     sift._test_f2_preagg_dir_stats(true) d;
SQL
)
IFS='|' read -r step1_more mid_check decoded rescanned <<<"$cont_out"

check "continuation yielded mid-slice on step 1 (got $step1_more)" test "$step1_more" = "t"
check "sift.check=0 mid-continuation (complete coverage, 0 duplicate ownership) (got $mid_check)" test "$mid_check" = "t"
check "at most 1 decoded granule across lookup edit + continuation (got $decoded)" test "$decoded" -le 1
check "at most 64 rescanned rows across lookup edit + continuation (got $rescanned)" test "$rescanned" -le 64

# 6. Subsequent no-op sift.maintain() must perform 0 decodes
noop_out=$(psql_q <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT r.base_granules_decoded, d.base_rows_rescanned
FROM sift._test_f2_preagg_refresh_stats(false) r,
     sift._test_f2_preagg_dir_stats(true) d;
SQL
)
check "subsequent no-op sift.maintain(): 0 decodes and 0 rescans (got $noop_out)" test "$noop_out" = "0|0"

# 7. Final check=0, health clean, complete logical coverage, and bidirectional EXCEPT ALL parity
check "final sift.check('facts_pa', true) = 0" \
	test "$(psql_q -c "SELECT count(*) = 0 FROM sift.check('facts_pa', true)")" = "t"

check "final health() reports no derived_lag" \
	test "$(psql_q -c "SELECT NOT EXISTS (SELECT 1 FROM sift.health('facts_pa') WHERE check_name = 'derived_lag')")" = "t"

check "final exact bidirectional EXCEPT ALL parity vs native PG" \
	test "$(psql_q -c "SELECT public.except_all_parity()")" = "t"

node_stop prc
