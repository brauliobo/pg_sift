#!/usr/bin/env bash
# Format 2.4 reverse dependency invariant (a): unmatched lookup rows MUST record
# reverse dependencies so newly inserted mappings (and newly inserted entities)
# invalidate previously unmatched facts and restore exact EXCEPT ALL parity.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/lookup_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 11
lookup_fixture_init_node f24nm 32MB

lookup_fixture_setup f24nm 32 <<'SQL'
-- Entities 1..8 exist; entity 9 is initially UNMATCHED (missing from dim_entities).
INSERT INTO dim_entities SELECT g, 'e' || g FROM generate_series(1, 8) g;

-- Mappings exist for k_ok_1..8, but 'k_unmatched' has NO mapping yet!
INSERT INTO dim_mappings (id, etype, raw_k1, raw_k2, mapped_k1, mapped_k2)
SELECT g, 'e' || g, 'k_ok_' || g, 's0', 'out_ok_' || g, 'sub_' || g
FROM generate_series(1, 8) g;

-- 64 granules (32 rows/granule = 2,048 rows) across 8 daily parts (8 granules/part).
-- Granules 2 and 19 carry 'k_unmatched' (unmatched mapping).
-- Granule 40 carries entity_id = 9 (unmatched entity).
INSERT INTO facts (id, entity_id, event_date, doc)
SELECT
	i,
	CASE WHEN ((i - 1) / 32) = 40 THEN 9 ELSE 1 + ((i - 1) / 256) END,
	DATE '2025-03-01' + ((i - 1) / 256),
	jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object(
			'raw_k1', CASE
				WHEN ((i - 1) / 32) IN (2, 19) THEN 'k_unmatched'
				WHEN ((i - 1) / 32) = 40 THEN 'k_ent9'
				ELSE 'k_ok_' || (1 + ((i - 1) / 256))
			END,
			'raw_k2', 's0',
			'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
			'score', ((i % 5) + 1)::float8
		)
	))
FROM generate_series(1, 2048) i;

VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_col ON facts USING sift_col (event_date, entity_id, id, doc)
WITH (key_order = 'entity_id, event_date',
      time_slice = '1 day',
      paths = 'doc.items[]{raw_k1 astext, raw_k2 astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

CREATE INDEX facts_pa ON facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'granule', refresh = 'manual',
      list_lookup = 'entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, raw_k1=raw_k1, raw_k2=raw_k2) -> (mapped_k1, mapped_k2)');
SQL

verify_parity() { lookup_verify_per_fact_parity f24nm "$1"; }

check "Format 2.4 capability bit 42 set" \
	test "$(node_psql f24nm -c "SELECT (compat_flags & (1::bigint << 42)) <> 0 FROM sift._test_f2_meta_caps('facts_pa')")" = "t"
verify_parity "initial_unmatched"

# 1. Insert mapping for previously unmatched 'k_unmatched' on etype 'e1' (granule 2) and 'e3' (granule 19).
stats_ins=$(node_psql f24nm <<'SQL'
INSERT INTO dim_mappings VALUES
	(101, 'e1', 'k_unmatched', 's0', 'out_new_1', 'sub_new_1'),
	(102, 'e3', 'k_unmatched', 's0', 'out_new_3', 'sub_new_3');
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT base_granules_decoded || '|' || dep_postings_decoded || '|' || logical_slices_changed
FROM sift._test_f2_preagg_refresh_stats(true);
SQL
)
IFS='|' read -r dec_ins post_ins chg_ins <<< "$stats_ins"
diag "new_match_insert: decoded=$dec_ins dep_postings_decoded=$post_ins logical_slices_changed=$chg_ins"
check "new mapping insert decodes <= 2 granules out of 64 (got $dec_ins)" test "$dec_ins" -le 2
check "new mapping insert decodes reverse postings (got $post_ins)" test "$post_ins" -gt 0
verify_parity "after_new_mapping_insert"

# 2. Insert previously unmatched entity 9 + its mapping (granule 40).
stats_ent=$(node_psql f24nm <<'SQL'
INSERT INTO dim_entities VALUES (9, 'e9');
INSERT INTO dim_mappings VALUES (103, 'e9', 'k_ent9', 's0', 'out_ent9', 'sub_ent9');
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT base_granules_decoded || '|' || dep_postings_decoded
FROM sift._test_f2_preagg_refresh_stats(true);
SQL
)
IFS='|' read -r dec_ent post_ent <<< "$stats_ent"
diag "new_entity_insert: decoded=$dec_ent dep_postings_decoded=$post_ent"
check "new entity insert decodes <= 1 granule (got $dec_ent)" test "$dec_ent" -le 1
verify_parity "after_new_entity_insert"

# 3. Delete newly inserted mapping (matched -> unmatched again).
stats_del=$(node_psql f24nm <<'SQL'
DELETE FROM dim_mappings WHERE id = 101;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT base_granules_decoded || '|' || dep_postings_decoded
FROM sift._test_f2_preagg_refresh_stats(true);
SQL
)
IFS='|' read -r dec_del post_del <<< "$stats_del"
diag "mapping_delete: decoded=$dec_del dep_postings_decoded=$post_del"
check "mapping delete decodes <= 1 granule (got $dec_del)" test "$dec_del" -le 1
verify_parity "after_mapping_delete"

check "sift.check('facts_pa', true) = 0" \
	test "$(node_psql f24nm -c "SELECT count(*) FROM sift.check('facts_pa', true)")" = "0"
check "sift.check('facts_col', true) = 0" \
	test "$(node_psql f24nm -c "SELECT count(*) FROM sift.check('facts_col', true)")" = "0"

finish
