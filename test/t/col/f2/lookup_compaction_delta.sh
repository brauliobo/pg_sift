#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Table-driven regression for lookup dependency preservation across 2-hop compaction,
# default PART mode internal partial summaries, and lifted/spooled exact ref storage.
plan 16

p=lkcmp
node_init "$p" 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=64'
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start "$p" || bail "start failed"

sql "$p" 'CREATE EXTENSION pg_sift_test CASCADE' >/dev/null || bail "extension setup failed"

run_sql() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock "$p")" -p "$(port "$p")" -U postgres -d "$(node_db "$p")" -f -
}

run_mode() {
	local mode=$1 gran_opt=''
	local sch="lk_${mode}"
	[[ $mode == granule ]] && gran_opt="granularity = 'granule', "

	run_sql >/dev/null <<SQL || bail "$mode: setup failed"
SET client_min_messages = warning;
CREATE SCHEMA ${sch};
SET search_path = ${sch}, public;

CREATE FUNCTION ${sch}.exact_parity(q text) RETURNS bool LANGUAGE plpgsql AS \$\$
DECLARE
	diff_cnt bigint;
BEGIN
	DROP TABLE IF EXISTS _on, _off;
	EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = on;
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM _on EXCEPT ALL SELECT * FROM _off)
		UNION ALL
		(SELECT * FROM _off EXCEPT ALL SELECT * FROM _on)
	) d;
	RETURN diff_cnt = 0;
END \$\$;

CREATE TABLE dim_entities (entity_id int PRIMARY KEY, etype text NOT NULL);
CREATE TABLE dim_mappings (
	id int PRIMARY KEY, etype text NOT NULL, cat text NOT NULL, sub text NOT NULL,
	mapped_cat text, mapped_sub text, scope_ids int[]
);
CREATE TABLE facts (
	id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL
);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, cat, sub);

-- 80 referenced entities (1..80) + 1 unreferenced (9999)
INSERT INTO dim_entities SELECT g, 't' || g FROM generate_series(1, 80) g;
INSERT INTO dim_entities VALUES (9999, 't_unused');

-- 16 distinct ~230-byte keys per entity -> ~7 KiB exact refs per granule -> exceeds old budget/4 (256 KiB at 1MB)
INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids)
SELECT (g - 1) * 16 + k + 1,
       't' || g,
       repeat('k', 220) || '_' || g || '_' || k,
       's0',
       'mc_' || g || '_' || k,
       'ms_' || g,
       '{}'::int[]
FROM generate_series(1, 80) g, generate_series(0, 15) k;

-- Unreferenced mapping + alias mappings for entity 3 producing identical outputs (route-only)
INSERT INTO dim_mappings VALUES (99999, 't_unused', 'c_unused', 's0', 'mc_u', 'ms_u', '{}');
INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids)
SELECT 50000 + k, 't3_alias', repeat('k', 220) || '_3_' || k, 's0', 'mc_3_' || k, 'ms_3', '{}'::int[]
FROM generate_series(0, 15) k;

-- Load initial part 0: 16 granules (entities 1..16, 64 rows each = 1024 rows)
INSERT INTO facts (id, entity_id, event_date, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', repeat('k', 220) || '_' || (1 + (i - 1) / 64) || '_' || ((i - 1) % 16),
                            'sub', 's0', 'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(1, 1024) i;

VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_base ON facts USING sift_col (id, entity_id, event_date, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'off', track_changes = 'ctid');

-- Append parts 1 and 2 (16 granules each -> 3 L2 parts, 48 granules total)
INSERT INTO facts (id, entity_id, event_date, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', repeat('k', 220) || '_' || (1 + (i - 1) / 64) || '_' || ((i - 1) % 16),
                            'sub', 's0', 'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(1025, 2048) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;

INSERT INTO facts (id, entity_id, event_date, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', repeat('k', 220) || '_' || (1 + (i - 1) / 64) || '_' || ((i - 1) % 16),
                            'sub', 's0', 'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(2049, 3072) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;

SELECT bool_and(done) FROM sift._test_f2_parts('facts_base', 1, NULL) p
CROSS JOIN LATERAL sift._test_f2_compact('facts_base', 1, NULL, ARRAY[p.part_gen]::bigint[]) WHERE p.level = 1;

-- Build with maintenance_work_mem = 1MB so exact refs exceed old min(2 MiB, budget/4) = 256 KiB cap
SET maintenance_work_mem = '1MB';
CREATE INDEX facts_pa ON facts USING sift_preagg (entity_id)
WITH (base = 'facts_base', unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', ${gran_opt}refresh = 'manual',
      list_lookup = 'entity_id -> ${sch}.dim_entities(entity_id, etype) | ${sch}.dim_mappings(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND mapped_cat IS NOT NULL bypass doc.mapped');
RESET maintenance_work_mem;
SQL

	local pa_q="WITH items AS NOT MATERIALIZED (
	SELECT f.id, f.entity_id, m.cat, m.sub, m.score
	FROM ${sch}.facts f
	JOIN ${sch}.dim_entities e ON e.entity_id = f.entity_id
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
			FROM ${sch}.dim_mappings
			WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL
			  AND dim_mappings.etype = e.etype AND dim_mappings.cat = it.src_cat AND dim_mappings.sub = it.src_sub
			  AND NOT jsonb_exists(f.doc, 'mapped')
			LIMIT 1
		) lm ON true
	) m ON true
	WHERE m.cat IS NOT NULL
)
SELECT a.entity_id, a.cat, a.sub, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
FROM (SELECT id, entity_id, cat, sub, avg(score) AS score FROM items GROUP BY id, entity_id, cat, sub) a
GROUP BY 1, 2, 3"

	verify_case() {
		local label=$1 want_dec=$2 mutation=$3 res
		res=$(run_sql <<SQL
SET client_min_messages = warning;
SET search_path = ${sch}, public;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET maintenance_work_mem = '1MB';
${mutation}
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT busy FROM sift.maintain('${sch}.facts_pa') \g /dev/null
SELECT
	(SELECT base_granules_decoded FROM sift._test_f2_preagg_refresh_stats(true)),
	(SELECT count(*) FROM sift.check('${sch}.facts_pa')),
	${sch}.exact_parity(\$\$${pa_q}\$\$);
SQL
		) || bail "$mode/$label: sql failed"
		check "$mode: $label (want=${want_dec}|0|t got=${res})" test "$res" = "${want_dec}|0|t"
	}

	verify_case "unreferenced edit" 0 "
		UPDATE dim_entities SET etype = 't_unused_2' WHERE entity_id = 9999;
		UPDATE dim_mappings SET mapped_cat = 'mc_u2' WHERE id = 99999;"

	verify_case "unchanged lookup output (route-only)" 0 "
		UPDATE dim_entities SET etype = 't3_alias' WHERE entity_id = 3;"

	verify_case "1 dependent granule" 1 "
		UPDATE dim_mappings SET mapped_cat = 'mc_2_0_v2' WHERE id = (2 - 1) * 16 + 1;"

	verify_case "2 disjoint granules" 2 "
		UPDATE dim_mappings SET mapped_cat = 'mc_5_0_v2' WHERE id = (5 - 1) * 16 + 1;
		UPDATE dim_mappings SET mapped_cat = 'mc_25_0_v2' WHERE id = (25 - 1) * 16 + 1;"

	verify_case "pure 2-hop compaction" 0 "
		RESET maintenance_work_mem;
		SELECT done FROM sift._test_f2_compact('facts_base', 1, NULL,
			(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM (
				SELECT part_gen FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 2 ORDER BY part_gen LIMIT 2
			) s)) \\g /dev/null
		SELECT done FROM sift._test_f2_compact('facts_base', 1, NULL,
			(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 2)) \\g /dev/null
		SET maintenance_work_mem = '1MB';"

	# Add 2 more L2 parts (entities 49..64 and 65..80) and maintain so baseline is current before 2-hop + 1 edit
	run_sql >/dev/null <<SQL || bail "$mode: second batch setup failed"
SET client_min_messages = warning;
SET search_path = ${sch}, public;
INSERT INTO facts (id, entity_id, event_date, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', repeat('k', 220) || '_' || (1 + (i - 1) / 64) || '_' || ((i - 1) % 16),
                            'sub', 's0', 'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(3073, 4096) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;

INSERT INTO facts (id, entity_id, event_date, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', repeat('k', 220) || '_' || (1 + (i - 1) / 64) || '_' || ((i - 1) % 16),
                            'sub', 's0', 'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(4097, 5120) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;

SELECT bool_and(done) FROM sift._test_f2_parts('facts_base', 1, NULL) p
CROSS JOIN LATERAL sift._test_f2_compact('facts_base', 1, NULL, ARRAY[p.part_gen]::bigint[]) WHERE p.level = 1;
SET maintenance_work_mem = '1MB';
SELECT busy FROM sift.maintain('${sch}.facts_pa');
SQL

	verify_case "2-hop compaction + 1 edit" 1 "
		RESET maintenance_work_mem;
		SELECT done FROM sift._test_f2_compact('facts_base', 1, NULL,
			(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM (
				SELECT part_gen FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 2 ORDER BY part_gen LIMIT 2
			) s)) \\g /dev/null
		SELECT done FROM sift._test_f2_compact('facts_base', 1, NULL,
			(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 2)) \\g /dev/null
		SET maintenance_work_mem = '1MB';
		UPDATE dim_mappings SET mapped_cat = 'mc_12_0_v2' WHERE id = (12 - 1) * 16 + 1;"

	verify_case "subsequent edit after 2-hop compaction" 1 "
		UPDATE dim_mappings SET mapped_cat = 'mc_15_0_v2' WHERE id = (15 - 1) * 16 + 1;"

	verify_case "DV + lookup same granule" 1 "
		DELETE FROM facts WHERE id = (10 - 1) * 64 + 1;
		SET sift.dead_rewrite_pct = 90;
		VACUUM (FREEZE) facts;
		RESET sift.dead_rewrite_pct;
		UPDATE dim_mappings SET mapped_cat = 'mc_10_0_v2' WHERE id = (10 - 1) * 16 + 1;"
}

for mode in part granule; do
	run_mode "$mode"
done

finish
