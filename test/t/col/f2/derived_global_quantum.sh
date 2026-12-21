#!/usr/bin/env bash
# Incremental global preagg refresh under a tight quantum budget:
#   1. Additive refresh of a ready global preagg across multiple quanta under
#      maintenance_work_mem = '1MB' processes bounded input per quantum, does
#      zero contrib-tree merges on partial quanta, answers queries accurately
#      between quanta, and reuses unchanged contrib-tree subtrees on finish.
#   2. Mutating (DELETE) refresh across multiple quanta omits any stale global
#      root on partial quanta so intermediate queries remain exact, preserves
#      unchanged internal contrib nodes across quanta, and reuses them on finish.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 12

node_init dgq 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '8MB'
work_mem = '8MB'"
node_start dgq || bail "start dgq server"

sql dgq 'CREATE EXTENSION pg_sift_test CASCADE' >/dev/null || bail "install testing functions"

sql dgq <<'SQL' >/dev/null || bail "fixture setup failed"
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.4';
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE items (
  id int PRIMARY KEY,
  grp int NOT NULL,
  val int NOT NULL,
  pad text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX items_col ON items USING sift_col (id, grp, val, pad)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');

-- 64 partitions (stride 1024); initially populate partitions 0..31 (32 L1 parts -> 2 L1 contrib nodes + root)
SELECT sift._test_f2_split_many('items_col', 1, NULL, 63, 1024) \g /dev/null

INSERT INTO items (id, grp, val, pad)
SELECT p * 1024 + r,
       ((p + r) % 16) + 1,
       (r % 100) + 1,
       md5((p * 1024 + r)::text) || md5(((p * 1024 + r) * 7 + 3)::text) ||
       md5(((p * 1024 + r) * 13 + 5)::text) || md5(((p * 1024 + r) * 19 + 11)::text)
FROM generate_series(0, 31) p,
     generate_series(0, 1023) r;

SELECT sift._test_f2_stage_flush('items_col') \g /dev/null
SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo)
FROM sift._test_f2_partitions('items_col') \g /dev/null
SELECT sift._test_f2_compact('items_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('items_col') p
JOIN sift.parts('items_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null

ANALYZE items;

CREATE INDEX items_global_pa ON items USING sift_preagg (grp)
WITH (measures = 'count(*), sum(val)', granularity = 'global', refresh = 'manual');

CREATE FUNCTION public.dgq_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool)
  LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION public.dgq_v3_state(
  regclass,
  OUT v3 bool, OUT levels int, OUT nleaves int,
  OUT validated_version bigint, OUT validated_count int,
  OUT resume_src_gen bigint, OUT resume_granule int)
  LANGUAGE C STRICT AS 'pg_sift', 'sift_test_derived_v3_state';

CREATE FUNCTION public.global_parity() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  a text[];
  b text[];
  diffs bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SELECT ARRAY(SELECT format('%s|%s|%s', grp, cnt, sv) FROM (
    SELECT grp, count(*) AS cnt, sum(val) AS sv FROM items GROUP BY grp ORDER BY grp
  ) q) INTO a;
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SELECT ARRAY(SELECT format('%s|%s|%s', grp, cnt, sv) FROM (
    SELECT grp, count(*) AS cnt, sum(val) AS sv FROM items GROUP BY grp ORDER BY grp
  ) q) INTO b;
  SELECT count(*) INTO diffs FROM (
    (SELECT unnest(a) EXCEPT ALL SELECT unnest(b))
    UNION ALL
    (SELECT unnest(b) EXCEPT ALL SELECT unnest(a))
  ) d;
  RETURN diffs = 0;
END;
$$;
SQL

init_state=$(sql dgq "SELECT state FROM sift.status() WHERE relation = 'items_global_pa'::regclass")
check "initial global preagg is ready" test "$init_state" == "ready"
init_parity=$(sql dgq "SELECT public.global_parity()")
check "initial global preagg matches native SQL" test "$init_parity" == "t"

# --- Scenario 1: Additive multi-quantum refresh (32 new L1 parts under 1MB quantum cap) ---
sql dgq <<'SQL' >/dev/null || bail "additive insert failed"
SET sift.test_limits = 'f2_granule_rows=64';
INSERT INTO items (id, grp, val, pad)
SELECT p * 1024 + r,
       ((p + r) % 16) + 1,
       (r % 100) + 1,
       md5((p * 1024 + r)::text) || md5(((p * 1024 + r) * 7 + 3)::text) ||
       md5(((p * 1024 + r) * 13 + 5)::text) || md5(((p * 1024 + r) * 19 + 11)::text)
FROM generate_series(32, 63) p,
     generate_series(0, 1023) r;

SELECT sift._test_f2_stage_flush('items_col') \g /dev/null
SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo)
FROM sift._test_f2_partitions('items_col') \g /dev/null
SELECT sift._test_f2_compact('items_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('items_col') p
JOIN sift.parts('items_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
SQL

add_quanta=0
add_partial_quanta=0
add_partial_merges=0
add_max_granules_per_quantum=0
add_mid_parity_ok=true
add_final_merges=0

for step in $(seq 1 40); do
	row=$(sql dgq "SET maintenance_work_mem = '1MB'" \
		"SELECT sift._test_f2_preagg_contrib_stats(true)" \
		"SELECT public.dgq_step('items_global_pa', 10, 0)" \
		"SELECT c.contrib_children_merged || '|' || c.base_granules_decoded || '|' ||
		       (public.dgq_v3_state('items_global_pa'::regclass)).resume_src_gen || '|' ||
		       CASE WHEN public.global_parity() THEN 't' ELSE 'f' END
		FROM sift._test_f2_preagg_contrib_stats(false) c" | tail -n 1)
	IFS='|' read -r merges grans resume parity <<< "$row"
	add_quanta=$((add_quanta + 1))
	if [[ $grans -gt $add_max_granules_per_quantum ]]; then
		add_max_granules_per_quantum=$grans
	fi
	if [[ $parity != "t" ]]; then
		add_mid_parity_ok=false
	fi
	if [[ $resume != "0" ]]; then
		add_partial_quanta=$((add_partial_quanta + 1))
		add_partial_merges=$((add_partial_merges + merges))
	else
		add_final_merges=$merges
		break
	fi
done

# 32 new parts * 16 granules = 512 total dirty granules; each 1MB quantum should decode far fewer.
check "additive refresh spans multiple quanta under 1MB budget (quanta=$add_quanta, partial=$add_partial_quanta)" \
	test "$add_partial_quanta" -ge 2
check "additive per-quantum granules decoded are bounded (max=$add_max_granules_per_quantum < 512)" \
	test "$add_max_granules_per_quantum" -gt 0 -a "$add_max_granules_per_quantum" -lt 512
check "additive partial quanta perform zero contrib-tree merges (partial_merges=$add_partial_merges)" \
	test "$add_partial_merges" -eq 0
# 2 new L1 nodes (16 each) + 1 root (4 L1 children) = 36 children merged; unchanged 2 L1 nodes reused (vs 68 full rebuild)
check "additive final quantum reuses unchanged contrib subtrees (final_merges=$add_final_merges <= 40)" \
	test "$add_final_merges" -gt 0 -a "$add_final_merges" -le 40
check "additive intermediate and final queries match native SQL" test "$add_mid_parity_ok" == "true"

# --- Scenario 2: Mutating (DELETE) multi-quantum refresh across first 16 parts ---
sql dgq <<'SQL' >/dev/null || bail "mutating delete failed"
DELETE FROM items WHERE id < 16384 AND (id % 8) = 0;
VACUUM items;
SELECT sift.maintain('items_col') \g /dev/null
SQL

del_quanta=0
del_partial_quanta=0
del_partial_merges=0
del_max_granules_per_quantum=0
del_mid_parity_ok=true
del_final_merges=0

for step in $(seq 1 40); do
	row=$(sql dgq "SET maintenance_work_mem = '1MB'" \
		"SELECT sift._test_f2_preagg_contrib_stats(true)" \
		"SELECT public.dgq_step('items_global_pa', 10, 0)" \
		"SELECT c.contrib_children_merged || '|' || c.base_granules_decoded || '|' ||
		       (public.dgq_v3_state('items_global_pa'::regclass)).resume_src_gen || '|' ||
		       CASE WHEN public.global_parity() THEN 't' ELSE 'f' END
		FROM sift._test_f2_preagg_contrib_stats(false) c" | tail -n 1)
	IFS='|' read -r merges grans resume parity <<< "$row"
	del_quanta=$((del_quanta + 1))
	if [[ $grans -gt $del_max_granules_per_quantum ]]; then
		del_max_granules_per_quantum=$grans
	fi
	if [[ $parity != "t" ]]; then
		del_mid_parity_ok=false
	fi
	if [[ $resume != "0" ]]; then
		del_partial_quanta=$((del_partial_quanta + 1))
		del_partial_merges=$((del_partial_merges + merges))
	else
		del_final_merges=$merges
		break
	fi
done

check "mutating refresh spans multiple quanta under 1MB budget (quanta=$del_quanta, partial=$del_partial_quanta)" \
	test "$del_partial_quanta" -ge 1
check "mutating per-quantum granules decoded are bounded (max=$del_max_granules_per_quantum < 256)" \
	test "$del_max_granules_per_quantum" -gt 0 -a "$del_max_granules_per_quantum" -lt 256
check "mutating partial quanta perform zero contrib-tree merges (partial_merges=$del_partial_merges)" \
	test "$del_partial_merges" -eq 0
# Only 1 dirty L1 node (16 leaves) + 1 root (4 L1 children) = 20 children merged; 3 unchanged L1 nodes reused
check "mutating final quantum reuses unchanged contrib subtrees (final_merges=$del_final_merges <= 24)" \
	test "$del_final_merges" -gt 0 -a "$del_final_merges" -le 24
check "mutating intermediate and final queries match native SQL" test "$del_mid_parity_ok" == "true"

finish
