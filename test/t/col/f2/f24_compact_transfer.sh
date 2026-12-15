#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 9
node_init f24x 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'"
node_start f24x || bail "start failed"

sql f24x <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.format_version = '2.4';
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION public.exact_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
BEGIN
	EXECUTE format('CREATE TEMP TABLE _sift_accel ON COMMIT DROP AS %s', q);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE _sift_native ON COMMIT DROP AS %s', q);
	RESET sift.enable_agg;
	EXECUTE 'SELECT count(*) FROM ((TABLE _sift_accel EXCEPT ALL TABLE _sift_native) UNION ALL (TABLE _sift_native EXCEPT ALL TABLE _sift_accel)) d' INTO diff_cnt;
	DROP TABLE _sift_accel, _sift_native;
	RETURN diff_cnt = 0;
END $$;

CREATE TABLE items (id int, label text COLLATE "C", bucket int, amount int);
CREATE INDEX items_col ON items USING sift_col (id, label, bucket, amount)
	WITH (key_order = 'id', preagg = 'off');

-- Stage 1: Three batches staged through L0 -> L1 with disjoint string dictionaries
INSERT INTO items
	SELECT i, (ARRAY['zeta','beta'])[1 + i % 2], i % 4, (i % 50) + 1
	FROM generate_series(1, 1024) i;
VACUUM (FREEZE) items;
INSERT INTO items
	SELECT 2000 + i, (ARRAY['delta','alpha'])[1 + i % 2], i % 4, (i % 50) + 2
	FROM generate_series(1, 1024) i;
VACUUM (FREEZE) items;
INSERT INTO items
	SELECT 4000 + i, (ARRAY['gamma','omega'])[1 + i % 2], i % 4, (i % 50) + 3
	FROM generate_series(1, 1024) i;
VACUUM (FREEZE) items;

CREATE INDEX items_pa_gran ON items USING sift_preagg (label, bucket) INCLUDE (amount)
	WITH (granularity = 'granule', refresh = 'manual');
CREATE INDEX items_pa_part ON items USING sift_preagg (label, bucket) INCLUDE (amount)
	WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX items_pa_glob ON items USING sift_preagg (label, bucket) INCLUDE (amount)
	WITH (granularity = 'global', refresh = 'manual');
SQL

caps=$(sql f24x "SELECT format_minor = 4 AND (compat_flags & (1::bigint << 44)) <> 0
	FROM sift._test_f2_meta_caps('items_col')")
check "Format 2.4 capability bit 44 is set on base index" test "$caps" = "t"

part_cnt=$(sql f24x "SELECT count(*) FROM sift.parts('items_pa_part')")
check "Pre-aggregate part index materialized summaries before repacking" test "$part_cnt" -ge 2

# Multi-hop L1 -> L2 repacking + dictionary remap (hop 1: promote L1 -> L2; hop 2: merge all L2 with dict remap)
hop1=$(sql f24x "WITH g1 AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('items_col', 1, NULL) WHERE level = 1
) SELECT c.done FROM g1, sift._test_f2_compact('items_col', 1, NULL, g1.ids) c")
hop2=$(sql f24x "WITH g2 AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('items_col', 1, NULL)
) SELECT c.done AND c.dict_cols_remapped > 0 FROM g2, sift._test_f2_compact('items_col', 1, NULL, g2.ids) c")
check "Multi-hop L1 -> L2 compaction with dictionary remap succeeded" test "$hop1|$hop2" = "t|t"

for idx in items_pa_gran items_pa_part items_pa_glob; do
	rescan=$(sql f24x <<SQL | tail -n 1
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('$idx');
SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SQL
)
	check "$idx refreshed after L1->L2 + dict remap with 0 base rescans" test "$rescan" = "0"
done

parity=$(sql f24x "SET sift.agg_force = on;
	SELECT public.exact_parity('SELECT label, bucket, count(*), sum(amount) FROM items GROUP BY label, bucket')")
check "Exact bidirectional EXCEPT ALL parity holds after transfer" test "$parity" = "t"

clean=$(sql f24x "SELECT
	(SELECT count(*) = 0 FROM sift.check('items_col')) AND
	(SELECT count(*) = 0 FROM sift.check('items_pa_gran')) AND
	(SELECT count(*) = 0 FROM sift.check('items_pa_part')) AND
	(SELECT count(*) = 0 FROM sift.check('items_pa_glob'))")
check "sift.check reports 0 issues across base and derived indexes" test "$clean" = "t"

# Transitional read compatibility: Format 2.3 index coexists cleanly alongside Format 2.4
compat_ok=$(sql f24x "
	SET sift.format_version = '2.3';
	CREATE TABLE legacy_items (id int, grp int, val int);
	INSERT INTO legacy_items SELECT i, i % 4, i * 2 FROM generate_series(1, 128) i;
	CREATE INDEX legacy_items_col ON legacy_items USING sift_col (id, grp, val);
	SELECT format_minor = 3 AND (compat_flags & (1::bigint << 44)) = 0
		AND public.exact_parity('SELECT grp, count(*), sum(val) FROM legacy_items GROUP BY grp')
		AND (SELECT count(*) = 0 FROM sift.check('legacy_items_col'))
	FROM sift._test_f2_meta_caps('legacy_items_col')")
check "Format 2.3 transitional read compatibility preserved" test "$compat_ok" = "t"

finish
