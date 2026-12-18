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
. "${SIFT_REPO:?}/test/t/lib/lookup_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 18
lookup_fixture_init_node lrr 64MB

lookup_fixture_setup lrr 16 <<'SQL'
INSERT INTO dim_entities SELECT g, 't0' FROM generate_series(1, 4) g;

INSERT INTO dim_mappings (id, etype, raw_k1, raw_k2, mapped_k1, mapped_k2)
SELECT g + 1, 't0', 'k_g' || g, 's0', 'out_g' || (g % 8), 'sub_' || (g % 4)
FROM generate_series(0, 31) g;
INSERT INTO dim_mappings VALUES
	(501, 't0', 'k_r1', 's0', 'out_r1_a', 'sub_r1_a'),
	(502, 't0', 'k_r2', 's0', 'out_r2_a', 'sub_r2_a'),
	(503, 't0', 'k_r3', 's0', 'out_r3_a', 'sub_r3_a'),
	(504, 't1', 'k_g0', 's0', 'out_e1_a', 'sub_e1_a');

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

check_parity() { lookup_check_parity lrr "$1"; }

run_round() {
	local label="$1"
	local dml="$2"
	local out
	out=$(node_psql lrr <<SQL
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

run_round "round 1 (map k_r1)" "UPDATE dim_mappings SET mapped_k1 = 'out_r1_b' WHERE id = 501"
run_round "round 2 (map k_r2)" "UPDATE dim_mappings SET mapped_k1 = 'out_r2_b' WHERE id = 502"
run_round "round 3 (map k_r3)" "UPDATE dim_mappings SET mapped_k1 = 'out_r3_b' WHERE id = 503"
run_round "round 4 (entity 4)" "UPDATE dim_entities SET etype = 't1' WHERE entity_id = 4"

chk=$(node_psql lrr -c "SELECT count(*) FROM sift.check('facts_pa_part');")
check "sift.check(facts_pa_part) = 0 (got $chk)" test "$chk" = "0"
check "sift.health(facts_pa_part) clean" test "$(node_psql lrr -c "SELECT count(*) FROM sift.health('facts_pa_part') WHERE check_name = 'derived_lag';")" = "0"

node_stop lrr
