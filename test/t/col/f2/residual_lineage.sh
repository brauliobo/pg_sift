#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"
. "$SIFT_REPO/test/t/lib/residual_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
residual_fixture_init_node rc9lin "" "start rc9 lineage server" "install testing functions"

out=$({
	residual_fixture_preamble_sql
	residual_fixture_schema_sql
	residual_fixture_check_funcs_sql
	cat <<'SQL'
CREATE FUNCTION public.pa_derived_clean(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
  RETURN (jsonb_path_query_first(j, '$.**."Derived Index"') #>> '{}') = 'facts_pa'
     AND coalesce((jsonb_path_query_first(j, '$.**."Derived Coverage"."Direct Granules"') #>> '{}')::int, 0) >= 12;
END $$;

-- 1) Clean compaction of partition 1 (new slab + existing part, no folded col-deltas):
--    preagg keeps 12 clean sibling granules derived; scope bridges compacted partition and stays Stored summary
INSERT INTO facts VALUES (3000, DATE '2025-01-15', 1, 777);
SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_base') WHERE key_lo IS NULL \g /dev/null
SELECT sift._test_f2_compact('facts_base', p.part_id, p.key_lo,
  ARRAY(SELECT s.part_gen FROM sift.parts('facts_base') s WHERE s.part_id = p.part_id))
FROM sift._test_f2_partitions('facts_base') p WHERE p.key_lo IS NULL \g /dev/null

SELECT 'lineage_pa',
  public.except_all_parity('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member'),
  public.pa_derived_clean('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member');

SELECT 'lineage_scope',
  public.except_all_parity('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id'),
  public.scope_derived('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id');

-- 2) Subsequent col-delta + delete on compacted partition still maintains exact parity
UPDATE facts SET amount = amount + 33 WHERE id = 15;
DELETE FROM facts WHERE id = 16;

SELECT 'lineage_post_dml',
  public.except_all_parity('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member'),
  public.except_all_parity('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id');
SQL
} | sql rc9lin 2>&1) || { diag "$out"; bail "rc9 residual lineage test failed"; }

check "post-compaction preagg keeps clean sibling parts derived with exact parity" \
	grep -qx 'lineage_pa|t|t' <<<"$out"
check "post-compaction scope bridges compacted part with exact parity" \
	grep -qx 'lineage_scope|t|t' <<<"$out"
check "post-compaction follow-up update+delete maintains exact parity" \
	grep -qx 'lineage_post_dml|t|t' <<<"$out"
