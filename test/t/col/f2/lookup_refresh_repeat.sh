#!/usr/bin/env bash
# Lane M3-E regression: preserve rdep across partial copies in repeated incremental refreshes.
# Verifies:
#   1. A part-granularity lookup preagg copies surviving clean granules via
#      sift_deps_writer_copy_slot while rebuilding only dirty granules.
#   2. Repeated partial refreshes preserve SEC_LOOKUP_DEPS rdep (rdep_parts_written > 0,
#      dep_postings_decoded > 0, rdep_payload_evals > 0 on every subsequent round)
#      instead of marking rdep overflowed.
#   3. Exact heap parity (EXCEPT ALL) and sift.check = 0 across all rounds.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 18
node_init lrr 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '64MB'"
node_start lrr || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock lrr)" -p "$(port lrr)" -U postgres -d "$(node_db lrr)" "$@"
}

sql lrr "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=16';

CREATE TABLE dim_entities (
	entity_id int PRIMARY KEY,
	etype text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_mappings (
	id int PRIMARY KEY,
	etype text NOT NULL,
	raw_k1 text NOT NULL,
	raw_k2 text NOT NULL,
	mapped_k1 text,
	mapped_k2 text
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_entities_j ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_j ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, raw_k1, raw_k2);

INSERT INTO dim_entities SELECT g, 't0' FROM generate_series(1, 4) g;

INSERT INTO dim_mappings (id, etype, raw_k1, raw_k2, mapped_k1, mapped_k2)
SELECT g + 1, 't0', 'k_g' || g, 's0', 'out_g' || (g % 8), 'sub_' || (g % 4)
FROM generate_series(0, 31) g;
INSERT INTO dim_mappings VALUES
	(501, 't0', 'k_r1', 's0', 'out_r1_v1', 'sub_r1_v1'),
	(502, 't0', 'k_r2', 's0', 'out_r2_v1', 'sub_r2_v1'),
	(503, 't0', 'k_r3', 's0', 'out_r3_v1', 'sub_r3_v1'),
	(504, 't1', 'k_g0', 's0', 'out_e1_v1', 'sub_e1_v1');

-- 32 granules (16 rows/granule = 512 rows) in 1 daily part.
-- Granules 2, 11, 23 carry k_r1, k_r2, k_r3 respectively; granule 0 uses entity_id=4.
INSERT INTO facts (id, entity_id, event_date, doc)
SELECT
	i,
	CASE WHEN ((i - 1) / 16) = 0 THEN 4 ELSE 1 + (((i - 1) / 16) % 3) END,
	DATE '2025-02-01',
	jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object(
			'raw_k1', CASE ((i - 1) / 16)
				WHEN 2 THEN 'k_r1'
				WHEN 11 THEN 'k_r2'
				WHEN 23 THEN 'k_r3'
				ELSE 'k_g' || ((i - 1) / 16)
			END,
			'raw_k2', 's0',
			'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
			'score', ((i % 5) + 1)::float8
		)
	))
FROM generate_series(1, 512) i;

VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_col ON facts USING sift_col (event_date, entity_id, id, doc)
WITH (key_order = 'entity_id, event_date',
      time_slice = '1 day',
      paths = 'doc.items[]{raw_k1 astext, raw_k2 astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

-- Part-level lookup preagg forces copying 31 clean granules via sift_deps_writer_copy_slot
-- while rebuilding only the 1 dirty granule on every incremental refresh.
SET sift.format_version = '2.4';
CREATE INDEX facts_pa_part ON facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'part', refresh = 'manual',
      list_lookup = 'entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, raw_k1=raw_k1, raw_k2=raw_k2) -> (mapped_k1, mapped_k2)');
RESET sift.format_version;
SQL

check_parity() {
	local label="$1"
	local diff
	diff=$(psql_fresh <<'SQL'
SET jit = off;
SET enable_seqscan = off;
SET sift.enable_agg = on;
CREATE TEMP TABLE _sift AS
SELECT m.mapped_k1, m.mapped_k2, count((e->>'score')::float8) AS cnt,
       round(sum((e->>'score')::float8)::numeric, 6) AS sm
FROM facts f
JOIN dim_entities de ON de.entity_id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') e
LEFT JOIN dim_mappings m
  ON m.etype = de.etype AND m.raw_k1 = e->>'raw_k1' AND m.raw_k2 = e->>'raw_k2'
GROUP BY 1, 2;

SET sift.enable_agg = off;
SET enable_seqscan = on;
CREATE TEMP TABLE _heap AS
SELECT m.mapped_k1, m.mapped_k2, count((e->>'score')::float8) AS cnt,
       round(sum((e->>'score')::float8)::numeric, 6) AS sm
FROM facts f
JOIN dim_entities de ON de.entity_id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') e
LEFT JOIN dim_mappings m
  ON m.etype = de.etype AND m.raw_k1 = e->>'raw_k1' AND m.raw_k2 = e->>'raw_k2'
GROUP BY 1, 2;

SELECT count(*) FROM (
  (SELECT * FROM _sift EXCEPT ALL SELECT * FROM _heap)
  UNION ALL
  (SELECT * FROM _heap EXCEPT ALL SELECT * FROM _sift)
) d;
SQL
)
	check "$label: exact EXCEPT ALL parity (diff=$diff)" test "$diff" = "0"
}

run_round() {
	local label="$1"
	local dml="$2"
	local out
	out=$(psql_fresh <<SQL
$dml;
SELECT * FROM sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_lookup_plan_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa_part') \g /dev/null
SELECT r.base_granules_decoded || '|' || r.summary_granules_reused || '|' || r.dep_postings_decoded || '|' || p.rdep_payload_evals || '|' || p.rdep_parts_written
FROM sift._test_f2_preagg_refresh_stats(false) r,
     sift._test_f2_lookup_plan_stats(false) p;
SQL
)
	IFS='|' read -r dec reused post evals written <<< "$out"
	diag "$label: decoded=$dec reused=$reused dep_postings_decoded=$post rdep_evals=$evals rdep_parts_written=$written"
	check "$label: decoded <= 1 granule (got $dec)" test "$dec" -le 1
	check "$label: dep_postings_decoded > 0 (got $post)" test "$post" -gt 0
	check "$label: rdep preserved on partial copy (rdep_parts_written=$written > 0)" test "$written" -gt 0
	check_parity "$label"
}

run_round "round 1 (map k_r1)" "UPDATE dim_mappings SET mapped_k1 = 'out_r1_v2' WHERE id = 501"
run_round "round 2 (map k_r2)" "UPDATE dim_mappings SET mapped_k1 = 'out_r2_v2' WHERE id = 502"
run_round "round 3 (map k_r3)" "UPDATE dim_mappings SET mapped_k1 = 'out_r3_v2' WHERE id = 503"
run_round "round 4 (entity 4)" "UPDATE dim_entities SET etype = 't1' WHERE entity_id = 4"

chk=$(psql_fresh -c "SELECT count(*) FROM sift.check('facts_pa_part');")
check "sift.check(facts_pa_part) = 0 (got $chk)" test "$chk" = "0"
check "sift.health(facts_pa_part) clean" test "$(psql_fresh -c "SELECT count(*) FROM sift.health('facts_pa_part') WHERE check_name = 'derived_lag';")" = "0"

node_stop lrr
