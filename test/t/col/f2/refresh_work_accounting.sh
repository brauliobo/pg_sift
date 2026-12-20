#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 11
node_init workacct 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
max_worker_processes = 12
max_parallel_maintenance_workers = 2
maintenance_work_mem = '16MB'
statement_timeout = '30s'"
node_start workacct || bail "start server"

sql workacct <<'SQL' >/dev/null || bail "create extensions and helpers"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE SCHEMA work_acct;

CREATE FUNCTION work_acct.check_agg_parity(tbl text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
BEGIN
	EXECUTE format('CREATE TEMP TABLE pg_temp.sift_res ON COMMIT DROP AS SELECT grp, count(*) AS c, sum(val) AS s FROM work_acct.%I GROUP BY grp', tbl);
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_bitmapscan = off;
	EXECUTE format('CREATE TEMP TABLE pg_temp.pg_res ON COMMIT DROP AS SELECT grp, count(*) AS c, sum(val) AS s FROM work_acct.%I GROUP BY grp', tbl);
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM pg_temp.sift_res EXCEPT ALL SELECT * FROM pg_temp.pg_res)
		UNION ALL
		(SELECT * FROM pg_temp.pg_res EXCEPT ALL SELECT * FROM pg_temp.sift_res)
	) d;
	DROP TABLE pg_temp.sift_res, pg_temp.pg_res;
	RETURN diff_cnt = 0;
END $$;

CREATE FUNCTION work_acct.check_lookup_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
BEGIN
	EXECUTE 'CREATE TEMP TABLE pg_temp.sift_lres ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE pg_temp.pg_lres ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM pg_temp.sift_lres EXCEPT ALL SELECT * FROM pg_temp.pg_lres)
		UNION ALL
		(SELECT * FROM pg_temp.pg_lres EXCEPT ALL SELECT * FROM pg_temp.sift_lres)
	) d;
	DROP TABLE pg_temp.sift_lres, pg_temp.pg_lres;
	RETURN diff_cnt = 0;
END $$;
SQL

# 1. Scale fixture 16 / 64 / 256 granules x 64 rows holding changed granules constant (2 granules = 128 rows)
for gcount in 16 64 256; do
	nrows=$((gcount * 64))
	last_id=$((nrows - 10))
	mid_id=$((nrows / 2 + 10))
	out=$(sql workacct <<SQL
SET client_min_messages = warning;
SET search_path = work_acct, public;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 2;
SET sift.agg_force = on;

CREATE TABLE series_${gcount} (id int, grp int, val int, extra int);
INSERT INTO series_${gcount}
SELECT i, i % 16, (i % 100) + 1, i % 7
FROM generate_series(1, ${nrows}) i;
VACUUM (FREEZE, ANALYZE) series_${gcount};

CREATE INDEX series_${gcount}_base ON series_${gcount} USING sift_col (id, grp, val, extra)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX series_${gcount}_pa ON series_${gcount} USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'granule', refresh = 'manual');

-- First DV edit: dirty 2 constant granules (granule 0 and last granule)
DELETE FROM series_${gcount} WHERE id IN (10, ${last_id});
VACUUM (FREEZE) series_${gcount};
SELECT dirty_granules AS health_dg1 FROM sift.status('series_${gcount}_pa') \gset
SELECT EXISTS (
	SELECT 1 FROM sift.health('series_${gcount}_pa')
	WHERE check_name = 'derived_lag'
	  AND detail LIKE '%(1 dirty part(s), 2 dirty granule(s), ~%bytes to rewrite)'
) AS health_lag1 \gset

SELECT sift.stats_reset() \g /dev/null
SELECT NOT busy AS ok1 FROM sift.maintain('series_${gcount}_pa') \gset
SELECT
	:'ok1'::bool
	AND :health_dg1 = 2
	AND :'health_lag1'::bool
	AND max(total) FILTER (WHERE resource_id = 'granules.candidate') = 2
	AND max(total) FILTER (WHERE resource_id = 'granules.decoded') = 2
	AND max(total) FILTER (WHERE resource_id = 'rows.candidate') = 128
	AND max(goal) FILTER (WHERE resource_id = 'rows.done') = 128
	AND max(total) FILTER (WHERE resource_id = 'rows.done') = 128
	AND max(total) FILTER (WHERE resource_id = 'bytes.candidate') = max(total) FILTER (WHERE resource_id = 'bytes.decoded')
	AND max(total) FILTER (WHERE resource_id = 'bytes.decoded') > 0
	AND max(total) FILTER (WHERE resource_id = 'payload.bytes.written') > 0
	AND max(total) FILTER (WHERE resource_id = 'payload.bytes.written') =
		(SELECT last_bytes_written FROM sift.workers WHERE index = 'series_${gcount}_pa'::regclass)
	AND max(reason) FILTER (WHERE resource_id = 'refresh.rebuild') LIKE '%dv%'
	AND (SELECT count(*) FROM sift.check('series_${gcount}_pa', true)) = 0
	AND work_acct.check_agg_parity('series_${gcount}')
AS step1_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';

-- Second DV edit: 1 already-dirty granule (granule 0) + 1 new granule (middle) -> base DV has 3, exact diff is 2
DELETE FROM series_${gcount} WHERE id IN (20, ${mid_id});
VACUUM (FREEZE) series_${gcount};
SELECT dirty_granules AS health_dg2 FROM sift.status('series_${gcount}_pa') \gset
SELECT NOT busy AS ok2 FROM sift.maintain('series_${gcount}_pa') \gset
SELECT
	:'ok2'::bool
	AND :health_dg2 = 2
	AND max(total) FILTER (WHERE resource_id = 'granules.candidate') = 2
	AND max(total) FILTER (WHERE resource_id = 'granules.decoded') = 2
	AND max(total) FILTER (WHERE resource_id = 'rows.candidate') = 128
	AND max(goal) FILTER (WHERE resource_id = 'rows.done') = 128
	AND max(total) FILTER (WHERE resource_id = 'rows.done') = 128
	AND max(total) FILTER (WHERE resource_id = 'bytes.candidate') = max(total) FILTER (WHERE resource_id = 'bytes.decoded')
	AND (SELECT count(*) FROM sift.check('series_${gcount}_pa', true)) = 0
	AND work_acct.check_agg_parity('series_${gcount}')
AS step2_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';

-- Completed no-op refresh: 0 candidate/decoded granules/rows/bytes and 0 payload bytes written
SELECT sift.stats_reset() \g /dev/null
SELECT NOT busy AS ok_noop FROM sift.maintain('series_${gcount}_pa') \gset
SELECT
	:'ok_noop'::bool
	AND (SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') = 0
	AND max(total) FILTER (WHERE resource_id = 'granules.candidate') = 0
	AND max(total) FILTER (WHERE resource_id = 'granules.decoded') = 0
	AND max(total) FILTER (WHERE resource_id = 'rows.candidate') = 0
	AND max(total) FILTER (WHERE resource_id = 'rows.done') = 0
	AND max(total) FILTER (WHERE resource_id = 'bytes.candidate') = 0
	AND max(total) FILTER (WHERE resource_id = 'bytes.decoded') = 0
	AND max(total) FILTER (WHERE resource_id = 'payload.bytes.written') = 0
	AND max(total) FILTER (WHERE resource_id = 'bytes.written') = 0
	AND max(reason) FILTER (WHERE resource_id = 'refresh.rebuild') = 'none'
	AND max(reason) FILTER (WHERE resource_id = 'refresh.defer') = 'none'
	AND (SELECT last_bytes_written FROM sift.workers WHERE index = 'series_${gcount}_pa'::regclass) = 0
AS noop_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SQL
	) || bail "scale ${gcount} fixture failed"
	check "scale ${gcount} granules: health matches refresh, exact diff, and no-op writes 0 bytes" \
		test "$out" = $'t\nt\nt'
done

# 2. Parallel incremental refresh covers patched (col_delta) inputs
out=$(sql workacct <<'SQL'
SET client_min_messages = warning;
SET search_path = work_acct, public;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 2;
SET sift.agg_force = on;

-- Update 2 granules on series_64 without VACUUM so col_delta patches are active
UPDATE series_64 SET val = val + 50 WHERE id IN (30, 4050);
SELECT dirty_granules AS cd_dg FROM sift.status('series_64_pa') \gset
SELECT sift.stats_reset() \g /dev/null
SELECT NOT busy AS cd_ok FROM sift.maintain('series_64_pa') \gset
SELECT
	:'cd_ok'::bool
	AND :cd_dg = 2
	AND (SELECT workers_launched >= 1 FROM sift._test_build_stats())
	AND max(total) FILTER (WHERE resource_id = 'granules.candidate') = 2
	AND max(total) FILTER (WHERE resource_id = 'granules.decoded') = 2
	AND max(total) FILTER (WHERE resource_id = 'rows.candidate') = 128
	AND max(total) FILTER (WHERE resource_id = 'rows.done') = 128
	AND max(total) FILTER (WHERE resource_id = 'payload.bytes.written') > 0
	AND max(reason) FILTER (WHERE resource_id = 'refresh.rebuild') LIKE '%col_delta%'
	AND (SELECT count(*) FROM sift.check('series_64_pa', true)) = 0
	AND work_acct.check_agg_parity('series_64')
AS patched_par_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';

SELECT NOT busy AS cd_noop_ok FROM sift.maintain('series_64_pa') \gset
SELECT
	:'cd_noop_ok'::bool
	AND max(total) FILTER (WHERE resource_id = 'rows.done') = 0
	AND max(total) FILTER (WHERE resource_id = 'payload.bytes.written') = 0
	AND max(total) FILTER (WHERE resource_id = 'bytes.written') = 0
AS patched_noop_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SQL
) || bail "patched parallel incremental refresh failed"
check "parallel incremental refresh covers patched (col_delta) inputs with exact accounting" \
	test "$out" = $'t\nt'

# 3. Parallel incremental refresh covers lookup inputs (domain-neutral tables)
out=$(sql workacct <<'SQL'
SET client_min_messages = warning;
SET search_path = work_acct, public;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 2;
SET sift.agg_force = on;

CREATE TABLE src_keys (
	key_id int PRIMARY KEY,
	ktype text NOT NULL
);
CREATE TABLE src_rules (
	id int PRIMARY KEY,
	ktype text NOT NULL,
	tag text NOT NULL,
	sub text NOT NULL,
	out_tag text,
	out_sub text,
	scope_ids int[]
);
CREATE TABLE src_items (
	id int PRIMARY KEY,
	key_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
);

CREATE INDEX src_keys_journal ON src_keys USING sift_col (key_id) WITH (track_changes = 'key_id');
CREATE INDEX src_rules_journal ON src_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX src_rules_key ON src_rules (ktype, tag, sub);

INSERT INTO src_keys (key_id, ktype)
SELECT g, 'k' || g FROM generate_series(1, 64) g;
INSERT INTO src_rules (id, ktype, tag, sub, out_tag, out_sub, scope_ids)
SELECT g, 'k' || g, 't' || g, 's0', 'ot' || g, 'os' || g, '{}'::int[]
FROM generate_series(1, 64) g;
INSERT INTO src_items (id, key_id, event_date, doc)
SELECT i,
	   1 + (i - 1) / 64,
	   DATE '2025-01-01' + ((i - 1) % 28),
	   jsonb_build_object('entries', jsonb_build_array(
		 jsonb_build_object('tag', 't' || (1 + (i - 1) / 64), 'sub', 's0',
							'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
							'score', (i % 5) + 1.0)
	   ))
FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) src_keys, src_rules, src_items;

CREATE INDEX src_items_base ON src_items USING sift_col (id, key_id, event_date, doc)
WITH (key_order = 'key_id, event_date',
	  paths = 'doc.mapped astext, doc.entries[]{tag astext, sub astext, pol astext, score float8}',
	  preagg = 'off',
	  track_changes = 'ctid');

SELECT $$key_id -> src_keys(key_id, ktype) | src_rules(ktype, tag=tag, sub=sub) -> (out_tag, out_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND out_tag IS NOT NULL bypass doc.mapped$$ AS lookup_decl \gset

CREATE INDEX src_items_pa ON src_items USING sift_preagg (key_id)
WITH (base = 'src_items_base', unnest = 'doc.entries', dims = 'out_tag, out_sub',
	  measures = 'avg(score), count(score), per_fact',
	  element_enum = 'pol', granularity = 'granule', refresh = 'manual',
	  list_lookup = :'lookup_decl');

SELECT $$
WITH entries AS NOT MATERIALIZED (
	SELECT s.id, s.key_id, m.tag, m.sub, m.score
	FROM work_acct.src_items s
	JOIN work_acct.src_keys k ON k.key_id = s.key_id
	JOIN LATERAL (
		SELECT CASE WHEN jsonb_exists(s.doc, 'mapped') THEN it.src_tag ELSE lm.out_tag END AS tag,
		       CASE WHEN jsonb_exists(s.doc, 'mapped') THEN it.src_sub ELSE lm.out_sub END AS sub,
		       it.score
		FROM LATERAL (
			SELECT tag AS src_tag, sub AS src_sub, pol, score
			FROM jsonb_to_recordset(s.doc -> 'entries') AS it(tag text, sub text, pol text, score float8)
			WHERE it.score IS NOT NULL
		) it
		LEFT JOIN LATERAL (
			SELECT out_tag, out_sub
			FROM work_acct.src_rules
			WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND out_tag IS NOT NULL
			  AND src_rules.ktype = k.ktype
			  AND src_rules.tag = it.src_tag
			  AND src_rules.sub = it.src_sub
			  AND NOT jsonb_exists(s.doc, 'mapped')
			LIMIT 1
		) lm ON true
	) m ON true
	WHERE m.tag IS NOT NULL
)
SELECT a.key_id, a.tag, a.sub, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
FROM (SELECT id, key_id, tag, sub, avg(score) AS score FROM entries GROUP BY id, key_id, tag, sub) a
GROUP BY 1, 2, 3
$$ AS lq \gset

-- Edit 2 lookup rules affecting 2 granules out of 64
UPDATE src_rules SET out_tag = 'ot2_new' WHERE id = 2;
UPDATE src_rules SET out_tag = 'ot60_new' WHERE id = 60;
SELECT dirty_granules AS lk_dg FROM sift.status('src_items_pa') \gset
SELECT sift.stats_reset() \g /dev/null
SELECT NOT busy AS lk_ok FROM sift.maintain('src_items_pa') \gset
SELECT concat_ws(' ',
	'ok=' || (:'lk_ok'::bool),
	'dg=' || :lk_dg,
	'wl=' || (SELECT workers_launched FROM sift._test_build_stats()),
	'gc=' || max(total) FILTER (WHERE resource_id = 'granules.candidate'),
	'gd_le2=' || (max(total) FILTER (WHERE resource_id = 'granules.decoded') <= 2),
	'gd=' || max(total) FILTER (WHERE resource_id = 'granules.decoded'),
	'rc=' || max(total) FILTER (WHERE resource_id = 'rows.candidate'),
	'rd_le128=' || (max(total) FILTER (WHERE resource_id = 'rows.done') <= 128),
	'rd=' || max(total) FILTER (WHERE resource_id = 'rows.done'),
	'pbw_pos=' || (max(total) FILTER (WHERE resource_id = 'payload.bytes.written') > 0),
	'reason_lk=' || (max(reason) FILTER (WHERE resource_id = 'refresh.rebuild') LIKE '%lookup%'),
	'reason=' || COALESCE(max(reason) FILTER (WHERE resource_id = 'refresh.rebuild'), ''),
	'chk=' || (SELECT count(*) FROM sift.check('src_items_pa', true)),
	'parity=' || work_acct.check_lookup_parity(:'lq')
)
AS lookup_par_diag
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';

SELECT NOT busy AS lk_noop_ok FROM sift.maintain('src_items_pa') \gset
SELECT
	:'lk_noop_ok'::bool
	AND max(total) FILTER (WHERE resource_id = 'rows.done') = 0
	AND max(total) FILTER (WHERE resource_id = 'granules.candidate') = 0
	AND max(total) FILTER (WHERE resource_id = 'payload.bytes.written') = 0
AS lookup_noop_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SQL
) || bail "lookup parallel incremental refresh failed"
check "parallel incremental refresh covers lookup inputs with exact accounting" \
	test "$(echo "$out" | sed -n '1p' | sed -E 's/wl=[1-9][0-9]*/wl=OK/; s/gd=[0-9]+/gd=OK/; s/rd=[0-9]+/rd=OK/; s/reason=[^ ]+/reason=OK/')" = "ok=true dg=2 wl=OK gc=2 gd_le2=true gd=OK rc=128 rd_le128=true rd=OK pbw_pos=true reason_lk=true reason=OK chk=0 parity=true" -a "$(echo "$out" | sed -n '2p')" = t

# 4. Unsettled-DV inputs: carry-only (0 decode) and multi-part parallel with unsettled-DV + settled-DV
sql workacct <<'SQL' >/dev/null || bail "create multi-part fixture for unsettled DV"
SET client_min_messages = warning;
SET search_path = work_acct, public;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE mp_series (id int, grp int, val int);
CREATE INDEX mp_series_base ON mp_series USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('mp_series_base', 1, NULL, 1, 2048);
INSERT INTO mp_series SELECT i, i % 16, (i % 100) + 1 FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) mp_series;
SELECT sift._test_f2_stage_flush('mp_series_base');
SELECT count(*) FROM sift._test_f2_partitions('mp_series_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('mp_series_base', p.part_id, p.key_lo);
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('mp_series_base') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('mp_series_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('mp_series_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done;
CREATE INDEX mp_series_pa ON mp_series USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'granule', refresh = 'manual');
SQL

# Hold an old snapshot so DELETE + base maintain produces an unsettled DV on partition 1
d=$(dir workacct)
sess_open workacct snap
sess_say snap "BEGIN ISOLATION LEVEL REPEATABLE READ;"
sess_say snap "SELECT count(*) FROM work_acct.mp_series;"
sess_say snap "\\echo pinned"
wait_for "grep -qx 'pinned' '$d/snap.out'" 10 || bail "open snapshot holder"

out=$(sql workacct <<'SQL'
SET client_min_messages = warning;
SET search_path = work_acct, public;
SET max_parallel_maintenance_workers = 2;
SET sift.agg_force = on;

DELETE FROM mp_series WHERE id <= 64;
BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = on;
SET LOCAL sift.enable_agg = off;
SELECT count(*) FROM mp_series WHERE id > 0 \g /dev/null
COMMIT;
SELECT dirty_granules AS unset_dg FROM sift.status('mp_series_pa') \gset
SELECT sift.stats_reset() \g /dev/null
SELECT NOT busy AS unset_ok FROM sift.maintain('mp_series_pa') \gset
SELECT
	:'unset_ok'::bool
	AND :unset_dg = 0
	AND max(total) FILTER (WHERE resource_id = 'rows.done') = 0
	AND max(total) FILTER (WHERE resource_id = 'payload.bytes.written') = 0
	AND max(reason) FILTER (WHERE resource_id = 'refresh.defer') LIKE '%unsettled_carry%'
	AND (SELECT count(*) FROM sift.check('mp_series_pa', true)) = 0
	AND work_acct.check_agg_parity('mp_series')
AS unsettled_carry_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SQL
) || bail "unsettled DV carry test failed"
check "unsettled-DV carry reports explicit deferral reason with 0 decoded rows and 0 payload bytes" \
	test "$out" = t

# Now create a fresh unsettled DV on partition 2 while patching partition 1 (col_delta), and run parallel refresh
out=$(sql workacct <<'SQL'
SET client_min_messages = warning;
SET search_path = work_acct, public;
SET max_parallel_maintenance_workers = 2;
SET sift.agg_force = on;

DELETE FROM mp_series WHERE id BETWEEN 2049 AND 2112;
BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = on;
SET LOCAL sift.enable_agg = off;
SELECT count(*) FROM mp_series WHERE id > 0 \g /dev/null
COMMIT;
UPDATE mp_series SET val = val + 25 WHERE id IN (500, 1500);
SELECT dirty_granules AS mix_dg FROM sift.status('mp_series_pa') \gset
SELECT sift.stats_reset() \g /dev/null
SELECT NOT busy AS mix_ok FROM sift.maintain('mp_series_pa') \gset
SELECT concat_ws(' ',
	'ok=' || (:'mix_ok'::bool),
	'dg=' || :mix_dg,
	'wl=' || (SELECT workers_launched FROM sift._test_build_stats()),
	'gc=' || max(total) FILTER (WHERE resource_id = 'granules.candidate'),
	'gd=' || max(total) FILTER (WHERE resource_id = 'granules.decoded'),
	'rd=' || max(total) FILTER (WHERE resource_id = 'rows.done'),
	'defer_uc=' || (max(reason) FILTER (WHERE resource_id = 'refresh.defer') LIKE '%unsettled_carry%'),
	'defer=' || COALESCE(max(reason) FILTER (WHERE resource_id = 'refresh.defer'), ''),
	'reason_cd=' || (max(reason) FILTER (WHERE resource_id = 'refresh.rebuild') LIKE '%col_delta%'),
	'reason=' || COALESCE(max(reason) FILTER (WHERE resource_id = 'refresh.rebuild'), ''),
	'chk=' || (SELECT count(*) FROM sift.check('mp_series_pa', true)),
	'parity=' || work_acct.check_agg_parity('mp_series')
)
AS unsettled_par_diag
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SQL
) || bail "unsettled DV + patched parallel refresh failed"
check "parallel incremental refresh covers mixed unsettled-DV + patched inputs" \
	test "$(echo "$out" | sed -E 's/wl=[1-9][0-9]*/wl=OK/; s/defer=[^ ]+/defer=OK/; s/reason=[^ ]+/reason=OK/')" = "ok=true dg=2 wl=OK gc=2 gd=2 rd=128 defer_uc=true defer=OK reason_cd=true reason=OK chk=0 parity=true"

sess_say snap "COMMIT;"
sess_close snap

# Settle the DVs after releasing snapshot and verify health matches refresh + exact parity
out=$(sql workacct <<'SQL'
SET client_min_messages = warning;
SET search_path = work_acct, public;
SET max_parallel_maintenance_workers = 2;
SET sift.agg_force = on;

VACUUM (FREEZE) mp_series;
SELECT dirty_granules AS settle_dg FROM sift.status('mp_series_pa') \gset
SELECT NOT busy AS settle_ok FROM sift.maintain('mp_series_pa') \gset
SELECT
	:'settle_ok'::bool
	AND :settle_dg > 0
	AND max(total) FILTER (WHERE resource_id = 'granules.candidate') = :settle_dg
	AND max(total) FILTER (WHERE resource_id = 'granules.decoded') = :settle_dg
	AND max(total) FILTER (WHERE resource_id = 'rows.candidate') = max(total) FILTER (WHERE resource_id = 'rows.done')
	AND (SELECT count(*) FROM sift.check('mp_series_pa', true)) = 0
	AND work_acct.check_agg_parity('mp_series')
AS settle_exact_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SQL
) || bail "settled DV follow-up failed"
check "settled DV follow-up matches health estimates with exact parity" \
	test "$out" = t

# 5. PART-granularity preagg parallel incremental refresh (multi-part)
out=$(sql workacct <<'SQL'
SET client_min_messages = warning;
SET search_path = work_acct, public;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 2;
SET sift.agg_force = on;

CREATE TABLE mp_part_tbl (id int, grp int, val int);
CREATE INDEX mp_part_base ON mp_part_tbl USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('mp_part_base', 1, NULL, 1, 2048) \g /dev/null
INSERT INTO mp_part_tbl SELECT i, i % 16, (i % 100) + 1 FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) mp_part_tbl;
SELECT sift._test_f2_stage_flush('mp_part_base') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('mp_part_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('mp_part_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('mp_part_base') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('mp_part_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('mp_part_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null
CREATE INDEX mp_series_part_pa ON mp_part_tbl USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');

DELETE FROM mp_part_tbl WHERE id IN (500, 3000);
VACUUM (FREEZE) mp_part_tbl;
SELECT dirty_granules AS part_dg FROM sift.status('mp_series_part_pa') \gset
SELECT sift.stats_reset() \g /dev/null
SELECT NOT busy AS part_ok FROM sift.maintain('mp_series_part_pa') \gset
SELECT
	:'part_ok'::bool
	AND :part_dg = 2
	AND (SELECT workers_launched >= 1 FROM sift._test_build_stats())
	AND max(total) FILTER (WHERE resource_id = 'granules.candidate') = 2
	AND max(total) FILTER (WHERE resource_id = 'rows.done') = 128
	AND (SELECT count(*) FROM sift.check('mp_series_part_pa', true)) = 0
	AND work_acct.check_agg_parity('mp_part_tbl')
AS part_par_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SQL
) || bail "PART-granularity parallel incremental refresh failed"
check "parallel incremental refresh covers PART-granularity preagg inputs" \
	test "$out" = t

# 6. Budgeted continuation reports explicit budget deferral reason and completes cleanly
out=$(sql workacct <<'SQL'
SET client_min_messages = warning;
SET search_path = work_acct, public;
SET max_parallel_maintenance_workers = 0;
SET sift.agg_force = on;

CREATE FUNCTION pg_temp.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

DELETE FROM series_256 WHERE id IN (300, 4000, 8000, 12000);
VACUUM (FREEZE) series_256;
SELECT more AS stepped_more FROM pg_temp.budgeted_step('series_256_pa', 10, 100000000) \gset
SELECT
	:'stepped_more'::bool
	AND max(reason) FILTER (WHERE resource_id = 'refresh.defer') LIKE '%budget%'
AS defer_budget_ok
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';

SELECT NOT busy AS finish_ok FROM sift.maintain('series_256_pa') \gset
SELECT
	:'finish_ok'::bool
	AND (SELECT dirty_granules FROM sift.status('series_256_pa')) = 0
	AND (SELECT count(*) FROM sift.check('series_256_pa', true)) = 0
	AND work_acct.check_agg_parity('series_256')
AS cont_finish_ok;
SQL
) || bail "budgeted continuation test failed"
check "budgeted continuation reports explicit budget deferral reason and finishes cleanly" \
	test "$out" = $'t\nt'

# 7. Final check: all indexes clean
out=$(sql workacct <<'SQL'
SET search_path = work_acct, public;
SELECT bool_and(dirty_granules = 0)
FROM sift.status()
WHERE relation IN (
	'series_16_pa'::regclass, 'series_64_pa'::regclass, 'series_256_pa'::regclass,
	'src_items_pa'::regclass, 'mp_series_pa'::regclass, 'mp_series_part_pa'::regclass
);
SQL
) || bail "final status check failed"
check "all derived indexes end clean with 0 dirty granules" test "$out" = t

node_stop workacct
