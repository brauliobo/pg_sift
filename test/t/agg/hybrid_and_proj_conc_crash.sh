#!/usr/bin/env bash
# Production-readiness TAP regression test (Pillars 4, 5 & 7, Format 2.0):
# Hybrid BM25 + f2 OLAP & SIFT_PROJ_AGG live concurrency + kill -9 crash recovery
# on BOTH docs (heap + sift BM25 + sift_col + SIFT_PROJ_AGG by_dim) and
# docs_tbl (USING sift_table + sift BM25 + SIFT_PROJ_AGG by_dim).
#   Phase 1 - Live concurrency:
#     3 concurrent REPEATABLE READ readers alternating:
#       (a) Sift Hybrid Aggregate: WHERE body @@> 'alpha' AND dim_id >= 2 GROUP BY dim_id
#       (b) Sift Hybrid Scan Top-K + sift.facets()
#       (c) SIFT_PROJ_AGG: SELECT dim_id, count(*), sum(metric) FROM ... GROUP BY dim_id
#     concurrently with 1 writer interleaving batched INSERT/UPDATE/DELETE +
#     sift.promote + sift.merge + VACUUM + DROP/CREATE INDEX ... USING sift_preagg.
#     Asserts 0 errors/deadlocks, exact intra-txn snapshot repeatability, active
#     Sift Hybrid & Projection: by_dim plans, and 0 EXCEPT ALL diff vs PG SeqScan.
#   Phase 2 - kill -9 immediate crash recovery:
#     Fresh DML + compaction + projection refresh + fresh unsealed L0 delta/slab &
#     BM25 write-buffer DML, immediate postmaster SIGKILL, restart.
#     Asserts sift.verify(bm25_idx, true) = '', sift.check(f2_rel, true) = 0,
#     Sift Hybrid Aggregate + SIFT_PROJ_AGG (Projection Parts Used > 0) post-recovery,
#     and 0 EXCEPT ALL diff vs PG SeqScan on BOTH docs and docs_tbl.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 18
node_init hpc 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_connections = 40"
node_start hpc || bail "start failed"
D=$(dir hpc)

psql_sess() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock hpc)" -p "$(port hpc)" -U postgres -d "$(node_db hpc)" "$@"
}

# ============================================================================
# Setup neutral schema on BOTH docs (sift_col) and docs_tbl (sift_table)
# ============================================================================
psql_sess <<'SQL' >/dev/null || bail "schema setup failed"
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE docs (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim_id int NOT NULL,
	metric int NOT NULL,
	body text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO docs
SELECT
	g,
	1 + (g % 251),
	CASE WHEN (g * 7) % 11 < 9 THEN (g % 2) ELSE 2 + (g % 4) END,
	(g * 17) % 500,
	concat_ws(' ',
		CASE WHEN g % 5 = 0 THEN 'alpha' END,
		CASE WHEN g % 11 = 0 THEN 'beta' END,
		CASE WHEN g % 37 = 0 THEN 'gamma' END,
		'tok' || (g % 19), 'common')
FROM generate_series(1, 16000) g;

CREATE INDEX docs_bm25 ON docs USING sift (body);
CREATE INDEX docs_kw ON docs USING sift ((dim_id::text)) WITH (analyzer = keyword);
CREATE INDEX docs_col ON docs USING sift_col (id, entity_id, dim_id, metric)
	WITH (key_order = 'dim_id, id', preagg = 'off');
CREATE INDEX docs_by_dim ON docs USING sift_preagg (dim_id) INCLUDE (metric)
	WITH (measures = 'count(*), sum(metric)', granularity = 'granule', base = 'docs_col');
VACUUM (FREEZE, ANALYZE) docs;

CREATE TABLE docs_tbl (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim_id int NOT NULL,
	metric int NOT NULL,
	body text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('docs_tbl', 'key_order', 'dim_id, id');
SELECT sift.table_set_option('docs_tbl', 'preagg', 'off');

INSERT INTO docs_tbl SELECT id, entity_id, dim_id, metric, body FROM docs;
CREATE INDEX docs_tbl_bm25 ON docs_tbl USING sift (body);
CREATE INDEX docs_tbl_kw ON docs_tbl USING sift ((dim_id::text)) WITH (analyzer = keyword);
SELECT sift.promote('docs_tbl');
CREATE INDEX docs_tbl_by_dim ON docs_tbl USING sift_preagg (dim_id) INCLUDE (metric)
	WITH (measures = 'count(*), sum(metric)', granularity = 'granule');
VACUUM (FREEZE, ANALYZE) docs_tbl;

CREATE TABLE _p1_results (
	rid int PRIMARY KEY,
	iters int NOT NULL,
	hyb_agg_col int NOT NULL,
	hyb_agg_tbl int NOT NULL,
	hyb_scan_col int NOT NULL,
	hyb_scan_tbl int NOT NULL,
	proj_col int NOT NULL,
	proj_tbl int NOT NULL,
	repeat_errs int NOT NULL,
	parity_errs int NOT NULL
);

CREATE FUNCTION _except_diff(a text[], b text[]) RETURNS bigint LANGUAGE sql AS $$
	SELECT (SELECT count(*) FROM (SELECT unnest(a) EXCEPT ALL SELECT unnest(b)) x)
	     + (SELECT count(*) FROM (SELECT unnest(b) EXCEPT ALL SELECT unnest(a)) y);
$$;

CREATE FUNCTION _explain_check(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	prov text;
	src text;
	proj text;
	pparts bigint;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
	prov := coalesce(jsonb_path_query_first(j, '$.**."Custom Plan Provider"') #>> '{}', 'none');
	src := coalesce(jsonb_path_query_first(j, '$.**."Columnar Source"') #>> '{}', 'none');
	proj := coalesce(jsonb_path_query_first(j, '$.**."Derived Index"') #>> '{}', 'none');
	pparts := coalesce((jsonb_path_query_first(j, '$.**."Answered From Stored Aggregates"') #>> '{}')::bigint, 0);
	RETURN prov || '|' || src || '|' || proj || '|' || pparts;
END $$;

CREATE PROCEDURE phase1_reader(rid int) LANGUAGE plpgsql AS $$
DECLARE
	iter int := 0;
	t_end timestamptz := clock_timestamp() + interval '30 seconds';
	hyb_agg_col int := 0;
	hyb_agg_tbl int := 0;
	hyb_scan_col int := 0;
	hyb_scan_tbl int := 0;
	proj_col int := 0;
	proj_tbl int := 0;
	repeat_errs int := 0;
	parity_errs int := 0;
	tbl text;
	bm25 text;
	kw text;
	want_src text;
	e_ha text;
	e_hs text;
	e_pr text;
	a_ha text[];
	a_ha2 text[];
	b_ha text[];
	a_tk text[];
	a_tk2 text[];
	a_hm text[];
	b_hm text[];
	a_fac text[];
	a_fac2 text[];
	b_fac text[];
	a_pr text[];
	a_pr2 text[];
	b_pr text[];
BEGIN
	WHILE iter < 4 OR (clock_timestamp() < t_end AND to_regclass('public._stop_phase1') IS NULL) LOOP
		COMMIT;
		SET TRANSACTION ISOLATION LEVEL REPEATABLE READ;
		SET LOCAL effective_cache_size = '8kB';
		SET LOCAL max_parallel_workers_per_gather = 0;
		SET LOCAL jit = off;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.enable_scan = on;
		SET LOCAL sift.enable_col_scan = on;

		FOR tbl, bm25, kw, want_src IN
			VALUES ('docs', 'docs_bm25', 'docs_kw', 'sift_col'),
			       ('docs_tbl', 'docs_tbl_bm25', 'docs_tbl_kw', 'sift_table')
		LOOP
			-- First read in transaction (Sift paths)
			e_ha := _explain_check(format(
				'SELECT dim_id, count(*), sum(metric) FROM %I WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id', tbl));
			IF e_ha LIKE ('Sift Hybrid Aggregate|' || want_src || '|%') THEN
				IF tbl = 'docs' THEN hyb_agg_col := hyb_agg_col + 1; ELSE hyb_agg_tbl := hyb_agg_tbl + 1; END IF;
			END IF;

			e_hs := _explain_check(format(
				'SELECT id, dim_id, metric, sift.score(ctid) AS sc FROM %I WHERE entity_id = 8 AND body @@> ''alpha'' ORDER BY sift.score(ctid) DESC LIMIT 10', tbl));
			IF e_hs LIKE ('Sift Hybrid Scan|' || want_src || '|%') THEN
				IF tbl = 'docs' THEN hyb_scan_col := hyb_scan_col + 1; ELSE hyb_scan_tbl := hyb_scan_tbl + 1; END IF;
			END IF;

			e_pr := _explain_check(format(
				'SELECT dim_id, count(*), sum(metric) FROM %I GROUP BY dim_id', tbl));
			IF e_pr LIKE ('Sift Aggregate|none|' || tbl || '_by_dim|%') THEN
				IF tbl = 'docs' THEN proj_col := proj_col + 1; ELSE proj_tbl := proj_tbl + 1; END IF;
			END IF;

			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id) r', tbl)
				INTO a_ha;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT id, dim_id, metric, (sift.score(ctid) > 0) AS scored FROM %I WHERE entity_id = 8 AND body @@> ''alpha'' ORDER BY sift.score(ctid) DESC, id LIMIT 10) r', tbl)
				INTO a_tk;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT id, dim_id, metric FROM %I WHERE entity_id = 8 AND body @@> ''alpha'') r', tbl)
				INTO a_hm;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT value, count FROM sift.facets(%L, %L, ''alpha'', 10)) r', bm25, kw)
				INTO a_fac;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I GROUP BY dim_id) r', tbl)
				INTO a_pr;

			-- Oracle read inside the same REPEATABLE READ snapshot (PG SeqScan)
			SET LOCAL sift.enable_agg = off;
			SET LOCAL sift.enable_scan = off;
			SET LOCAL sift.enable_col_scan = off;
			SET LOCAL enable_indexscan = off;
			SET LOCAL enable_bitmapscan = off;
			SET LOCAL enable_indexonlyscan = off;

			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id) r', tbl)
				INTO b_ha;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT id, dim_id, metric FROM %I WHERE entity_id = 8 AND body @@> ''alpha'') r', tbl)
				INTO b_hm;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id::text AS value, count(*) AS count FROM %I WHERE body @@> ''alpha'' GROUP BY dim_id::text) r', tbl)
				INTO b_fac;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I GROUP BY dim_id) r', tbl)
				INTO b_pr;

			-- Re-enable Sift and re-read inside the SAME REPEATABLE READ txn to prove intra-txn snapshot repeatability
			SET LOCAL sift.enable_agg = on;
			SET LOCAL sift.enable_scan = on;
			SET LOCAL sift.enable_col_scan = on;
			SET LOCAL enable_indexscan = on;
			SET LOCAL enable_bitmapscan = on;
			SET LOCAL enable_indexonlyscan = on;

			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id) r', tbl)
				INTO a_ha2;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT id, dim_id, metric, (sift.score(ctid) > 0) AS scored FROM %I WHERE entity_id = 8 AND body @@> ''alpha'' ORDER BY sift.score(ctid) DESC, id LIMIT 10) r', tbl)
				INTO a_tk2;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT value, count FROM sift.facets(%L, %L, ''alpha'', 10)) r', bm25, kw)
				INTO a_fac2;
			EXECUTE format(
				'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I GROUP BY dim_id) r', tbl)
				INTO a_pr2;

			IF _except_diff(a_ha, a_ha2) <> 0 THEN
				repeat_errs := repeat_errs + 1;
				RAISE WARNING 'repeat_err ha tbl=% a=% b=%', tbl, a_ha, a_ha2;
			END IF;
			IF _except_diff(a_tk, a_tk2) <> 0 THEN
				repeat_errs := repeat_errs + 1;
				RAISE WARNING 'repeat_err tk tbl=% a=% b=%', tbl, a_tk, a_tk2;
			END IF;
			IF _except_diff(a_fac, a_fac2) <> 0 THEN
				repeat_errs := repeat_errs + 1;
				RAISE WARNING 'repeat_err fac tbl=% a=% b=%', tbl, a_fac, a_fac2;
			END IF;
			IF _except_diff(a_pr, a_pr2) <> 0 THEN
				repeat_errs := repeat_errs + 1;
				RAISE WARNING 'repeat_err pr tbl=% a=% b=%', tbl, a_pr, a_pr2;
			END IF;

			IF _except_diff(a_ha, b_ha) <> 0 OR _except_diff(a_hm, b_hm) <> 0
			   OR _except_diff(a_fac, b_fac) <> 0 OR _except_diff(a_pr, b_pr) <> 0 THEN
				parity_errs := parity_errs + 1;
			END IF;
		END LOOP;

		iter := iter + 1;
	END LOOP;
	COMMIT;
	INSERT INTO _p1_results VALUES (
		rid, iter, hyb_agg_col, hyb_agg_tbl, hyb_scan_col, hyb_scan_tbl,
		proj_col, proj_tbl, repeat_errs, parity_errs
	);
	COMMIT;
END $$;
SQL

# Verify baseline plans BEFORE Phase 1 concurrency starts
base_plans=$(psql_sess <<'SQL'
SET effective_cache_size = '8kB';
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT 'HA_COL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id');
SELECT 'HA_TBL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs_tbl WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id');
SELECT 'HS_COL|' || _explain_check('SELECT id, dim_id, metric, sift.score(ctid) AS sc FROM docs WHERE entity_id = 8 AND body @@> ''alpha'' ORDER BY sift.score(ctid) DESC LIMIT 10');
SELECT 'HS_TBL|' || _explain_check('SELECT id, dim_id, metric, sift.score(ctid) AS sc FROM docs_tbl WHERE entity_id = 8 AND body @@> ''alpha'' ORDER BY sift.score(ctid) DESC LIMIT 10');
SELECT 'PR_COL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs GROUP BY dim_id');
SELECT 'PR_TBL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs_tbl GROUP BY dim_id');
SQL
)
get_p() { sed -n "s/^$1|//p" <<<"$base_plans" | tail -n 1; }
ha_col0=$(get_p HA_COL); ha_tbl0=$(get_p HA_TBL)
hs_col0=$(get_p HS_COL); hs_tbl0=$(get_p HS_TBL)
pr_col0=$(get_p PR_COL); pr_tbl0=$(get_p PR_TBL)
diag "baseline plans: ha_col=$ha_col0 ha_tbl=$ha_tbl0 hs_col=$hs_col0 hs_tbl=$hs_tbl0 pr_col=$pr_col0 pr_tbl=$pr_tbl0"

check "baseline Sift Hybrid Aggregate fires on both sift_col ($ha_col0) and sift_table ($ha_tbl0)" \
	test "${ha_col0}" = "Sift Hybrid Aggregate|sift_col|none|0" \
	  -a "${ha_tbl0}" = "Sift Hybrid Aggregate|sift_table|none|0"
check "baseline Sift Hybrid Scan Top-K fires on both sift_col ($hs_col0) and sift_table ($hs_tbl0)" \
	test "${hs_col0}" = "Sift Hybrid Scan|sift_col|none|0" \
	  -a "${hs_tbl0}" = "Sift Hybrid Scan|sift_table|none|0"
check "baseline sift_preagg Derived Index: by_dim active on both docs ($pr_col0) and docs_tbl ($pr_tbl0)" \
	test "${pr_col0%|*}" = "Sift Aggregate|none|docs_by_dim" -a "${pr_col0##*|}" -gt 0 \
	  -a "${pr_tbl0%|*}" = "Sift Aggregate|none|docs_tbl_by_dim" -a "${pr_tbl0##*|}" -gt 0

# ============================================================================
# Phase 1: 3 concurrent REPEATABLE READ readers + 1 DML/maint/projection writer
# ============================================================================
reader_pids=()
for rid in 1 2 3; do
	psql_sess -c "CALL phase1_reader($rid);" >"$D/reader_$rid.out" 2>"$D/reader_$rid.err" &
	reader_pids+=($!)
done

psql_sess <<'SQL' >"$D/writer.out" 2>"$D/writer.err" &
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;

-- Round 1: batched DML + promote + merge + VACUUM on both tables
BEGIN;
INSERT INTO docs
SELECT 20000 + g, 1 + (g % 251), 2 + (g % 4), 100 + (g % 200),
       concat_ws(' ', CASE WHEN g % 2 = 0 THEN 'alpha' END, 'beta', 'tok' || (g % 19), 'common')
FROM generate_series(1, 120) g;
UPDATE docs SET metric = metric + 25, dim_id = CASE WHEN dim_id = 5 THEN 2 ELSE dim_id + 1 END
WHERE id BETWEEN 101 AND 180;
DELETE FROM docs WHERE id BETWEEN 301 AND 360;

INSERT INTO docs_tbl
SELECT 20000 + g, 1 + (g % 251), 2 + (g % 4), 100 + (g % 200),
       concat_ws(' ', CASE WHEN g % 2 = 0 THEN 'alpha' END, 'beta', 'tok' || (g % 19), 'common')
FROM generate_series(1, 120) g;
UPDATE docs_tbl SET metric = metric + 25, dim_id = CASE WHEN dim_id = 5 THEN 2 ELSE dim_id + 1 END
WHERE id BETWEEN 101 AND 180;
DELETE FROM docs_tbl WHERE id BETWEEN 301 AND 360;
COMMIT;

SELECT sift.promote('docs_bm25'), sift.promote('docs_kw'), sift.promote('docs_col');
SELECT sift.promote('docs_tbl_bm25'), sift.promote('docs_tbl_kw'), sift.promote('docs_tbl');
SELECT sift.merge('docs_bm25', true), sift.merge('docs_kw', true), sift.merge('docs_col', true);
SELECT sift.merge('docs_tbl_bm25', true), sift.merge('docs_tbl_kw', true), sift.merge('docs_tbl', true);
VACUUM docs;
VACUUM docs_tbl;

-- Drop projections concurrently with active readers
DROP INDEX docs_by_dim;
DROP INDEX docs_tbl_by_dim;

-- Round 2: batched DML while projections are dropped
BEGIN;
INSERT INTO docs
SELECT 21000 + g, 8, 3 + (g % 3), 200 + (g % 150),
       'alpha gamma tok' || (g % 19) || ' common'
FROM generate_series(1, 100) g;
UPDATE docs SET body = body || ' alpha', metric = metric + 11 WHERE id BETWEEN 501 AND 560;
DELETE FROM docs WHERE id BETWEEN 701 AND 750;

INSERT INTO docs_tbl
SELECT 21000 + g, 8, 3 + (g % 3), 200 + (g % 150),
       'alpha gamma tok' || (g % 19) || ' common'
FROM generate_series(1, 100) g;
UPDATE docs_tbl SET body = body || ' alpha', metric = metric + 11 WHERE id BETWEEN 501 AND 560;
DELETE FROM docs_tbl WHERE id BETWEEN 701 AND 750;
COMMIT;

-- Recreate projections concurrently with active readers + VACUUM
CREATE INDEX docs_by_dim ON docs USING sift_preagg (dim_id) INCLUDE (metric)
	WITH (measures = 'count(*), sum(metric)', granularity = 'granule', base = 'docs_col');
CREATE INDEX docs_tbl_by_dim ON docs_tbl USING sift_preagg (dim_id) INCLUDE (metric)
	WITH (measures = 'count(*), sum(metric)', granularity = 'granule');
VACUUM docs;
VACUUM docs_tbl;

CREATE TABLE _stop_phase1 (x int);
SELECT 'writer_ok';
SQL
writer_pid=$!

wait "$writer_pid"; writer_rc=$?
reader_errs=0
for i in 0 1 2; do
	wait "${reader_pids[i]}" || reader_errs=$((reader_errs + 1))
done

[[ $writer_rc -eq 0 ]] || diag "writer err: $(cat "$D/writer.err")"
for rid in 1 2 3; do
	[[ ! -s "$D/reader_$rid.err" ]] || diag "reader $rid err: $(cat "$D/reader_$rid.err")"
done

p1_sum=$(psql_sess -c "SELECT count(*) || '|' || coalesce(sum(iters),0) || '|' || coalesce(sum(hyb_agg_col),0) || '|' || coalesce(sum(hyb_agg_tbl),0) || '|' || coalesce(sum(hyb_scan_col),0) || '|' || coalesce(sum(hyb_scan_tbl),0) || '|' || coalesce(sum(proj_col),0) || '|' || coalesce(sum(proj_tbl),0) || '|' || coalesce(sum(repeat_errs),0) || '|' || coalesce(sum(parity_errs),0) FROM _p1_results;")
IFS='|' read -r r_cnt tot_it ha_c ha_t hs_c hs_t pr_c pr_t rep_e par_e <<<"$p1_sum"
diag "Phase 1 summary: readers=$r_cnt iters=$tot_it hyb_agg=($ha_c,$ha_t) hyb_scan=($hs_c,$hs_t) proj=($pr_c,$pr_t) repeat_errs=$rep_e parity_errs=$par_e writer_rc=$writer_rc reader_errs=$reader_errs"

check "Phase 1: 0 writer/reader errors or deadlocks (writer_rc=$writer_rc, reader_errs=$reader_errs, completed=$r_cnt)" \
	test "$writer_rc" -eq 0 -a "$reader_errs" -eq 0 -a "${r_cnt:-0}" -eq 3 -a "${tot_it:-0}" -ge 12
check "Phase 1: exact intra-txn REPEATABLE READ snapshot repeatability (repeat_errs=${rep_e:-9})" \
	test "${rep_e:-9}" -eq 0
check "Phase 1: 0 EXCEPT ALL diff vs PG SeqScan across all concurrent queries (parity_errs=${par_e:-9})" \
	test "${par_e:-9}" -eq 0
check "Phase 1: Sift Hybrid Aggregate & Scan active on both sift_col and sift_table (ha=$ha_c/$ha_t hs=$hs_c/$hs_t)" \
	test "${ha_c:-0}" -gt 0 -a "${ha_t:-0}" -gt 0 -a "${hs_c:-0}" -gt 0 -a "${hs_t:-0}" -gt 0

# Once all Phase 1 REPEATABLE READ readers have exited, settle any DVs whose
# xmax was still pinned during the concurrent VACUUM above before checking by_dim.
psql_sess -c "VACUUM docs;" -c "SELECT busy FROM sift.maintain('docs_by_dim');" >/dev/null
psql_sess -c "VACUUM docs_tbl;" -c "SELECT busy FROM sift.maintain('docs_tbl_by_dim');" >/dev/null

p1_post_proj=$(psql_sess <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT 'COL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs GROUP BY dim_id');
SELECT 'TBL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs_tbl GROUP BY dim_id');
SQL
)
p1_pc=$(sed -n 's/^COL|//p' <<<"$p1_post_proj" | tail -n 1)
p1_pt=$(sed -n 's/^TBL|//p' <<<"$p1_post_proj" | tail -n 1)
check "Phase 1: Derived Index: by_dim active after concurrent drop/recreate (docs=$p1_pc, docs_tbl=$p1_pt, live_hits=$pr_c/$pr_t)" \
	test "${p1_pc%|*}" = "Sift Aggregate|none|docs_by_dim" -a "${p1_pc##*|}" -gt 0 \
	  -a "${p1_pt%|*}" = "Sift Aggregate|none|docs_tbl_by_dim" -a "${p1_pt##*|}" -gt 0

# ============================================================================
# Phase 2: Fresh unsealed DML + compact + projection refresh + kill -9 crash
# ============================================================================
psql_sess <<'SQL' >/dev/null || bail "Phase 2 pre-crash DML failed"
SET sift.test_create_format1 = off;
-- Batch A: DML + compaction + projection refresh (update/delete before insert so tail rows land on fresh blocks)
UPDATE docs SET metric = metric + 33 WHERE id BETWEEN 901 AND 960;
DELETE FROM docs WHERE id BETWEEN 1101 AND 1140;
INSERT INTO docs
SELECT 30000 + g, 1 + (g % 251), 2 + (g % 4), 50 + (g % 300),
       concat_ws(' ', CASE WHEN g % 3 = 0 THEN 'alpha' END, 'delta', 'tok' || (g % 19), 'common')
FROM generate_series(1, 500) g;

UPDATE docs_tbl SET metric = metric + 33 WHERE id BETWEEN 901 AND 960;
DELETE FROM docs_tbl WHERE id BETWEEN 1101 AND 1140;
INSERT INTO docs_tbl
SELECT 30000 + g, 1 + (g % 251), 2 + (g % 4), 50 + (g % 300),
       concat_ws(' ', CASE WHEN g % 3 = 0 THEN 'alpha' END, 'delta', 'tok' || (g % 19), 'common')
FROM generate_series(1, 500) g;

SELECT sift.promote('docs_bm25'), sift.promote('docs_kw'), sift.promote('docs_col');
SELECT sift.promote('docs_tbl_bm25'), sift.promote('docs_tbl_kw'), sift.promote('docs_tbl');
SELECT sift.merge('docs_bm25', true), sift.merge('docs_col', true);
SELECT sift.merge('docs_tbl_bm25', true), sift.merge('docs_tbl', true);
SELECT busy FROM sift.maintain('docs_col');
SELECT busy FROM sift.maintain('docs_tbl');
SELECT busy FROM sift.maintain('docs_by_dim');
SELECT busy FROM sift.maintain('docs_tbl_by_dim');

-- Batch B: fresh UNSEALED DML (live L0 delta/slab + BM25 write buffer + pend_del on tail blocks, no promote/vacuum)
INSERT INTO docs
SELECT 31000 + g, 8, 2 + (g % 4), 77 + (g % 100),
       'alpha unsealed tok' || (g % 19) || ' common'
FROM generate_series(1, 80) g;
UPDATE docs SET metric = metric + 19, body = body || ' alpha' WHERE id BETWEEN 30421 AND 30450;
DELETE FROM docs WHERE id BETWEEN 30461 AND 30490;

INSERT INTO docs_tbl
SELECT 31000 + g, 8, 2 + (g % 4), 77 + (g % 100),
       'alpha unsealed tok' || (g % 19) || ' common'
FROM generate_series(1, 80) g;
UPDATE docs_tbl SET metric = metric + 19, body = body || ' alpha' WHERE id BETWEEN 30421 AND 30450;
DELETE FROM docs_tbl WHERE id BETWEEN 30461 AND 30490;
SQL

# Immediate SIGKILL crash of ONLY this node's postmaster + children, then restart
crash hpc
node_start hpc || bail "restart after kill -9 failed"

# Verify BM25 indexes with sift.verify(..., true) = ''
v_col_bm25=$(psql_sess -c "SELECT coalesce(sift.verify('docs_bm25', true)::text, '');" 2>&1); rc_col_bm25=$?
v_col_kw=$(psql_sess -c "SELECT coalesce(sift.verify('docs_kw', true)::text, '');" 2>&1); rc_col_kw=$?
v_tbl_bm25=$(psql_sess -c "SELECT coalesce(sift.verify('docs_tbl_bm25', true)::text, '');" 2>&1); rc_tbl_bm25=$?
v_tbl_kw=$(psql_sess -c "SELECT coalesce(sift.verify('docs_tbl_kw', true)::text, '');" 2>&1); rc_tbl_kw=$?
check "Phase 2 post-crash: sift.verify(docs_bm25/docs_kw, true) = ''" \
	test "$rc_col_bm25" -eq 0 -a -z "$v_col_bm25" -a "$rc_col_kw" -eq 0 -a -z "$v_col_kw"
check "Phase 2 post-crash: sift.verify(docs_tbl_bm25/docs_tbl_kw, true) = ''" \
	test "$rc_tbl_bm25" -eq 0 -a -z "$v_tbl_bm25" -a "$rc_tbl_kw" -eq 0 -a -z "$v_tbl_kw"

# Verify Format 2.0 stores with sift.check(..., true) = 0
chk_col=$(psql_sess -c "SELECT count(*) FROM sift.check('docs_col', true);")
chk_tbl=$(psql_sess -c "SELECT count(*) FROM sift.check('docs_tbl', true);")
check "Phase 2 post-crash: sift.check('docs_col', true) = 0 (got $chk_col)" test "$chk_col" = "0"
check "Phase 2 post-crash: sift.check('docs_tbl', true) = 0 (got $chk_tbl)" test "$chk_tbl" = "0"

# Verify post-recovery plans & exact EXCEPT ALL parity on BOTH docs and docs_tbl
post_rec=$(psql_sess <<'SQL'
SET effective_cache_size = '8kB';
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT 'HA_COL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id');
SELECT 'HA_TBL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs_tbl WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id');
SELECT 'PR_COL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs GROUP BY dim_id');
SELECT 'PR_TBL|' || _explain_check('SELECT dim_id, count(*), sum(metric) FROM docs_tbl GROUP BY dim_id');

CREATE TEMP TABLE _par_out (tag text, diff bigint);
DO $$
DECLARE
	tbl text;
	bm25 text;
	kw text;
	a_ha text[]; b_ha text[];
	a_hm text[]; b_hm text[];
	a_fac text[]; b_fac text[];
	a_pr text[]; b_pr text[];
BEGIN
	FOR tbl, bm25, kw IN
		VALUES ('docs', 'docs_bm25', 'docs_kw'),
		       ('docs_tbl', 'docs_tbl_bm25', 'docs_tbl_kw')
	LOOP
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.enable_scan = on;
		SET LOCAL sift.enable_col_scan = on;
		SET LOCAL enable_indexscan = on;
		SET LOCAL enable_bitmapscan = on;
		SET LOCAL enable_indexonlyscan = on;

		EXECUTE format('SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id) r', tbl) INTO a_ha;
		EXECUTE format('SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT id, dim_id, metric FROM %I WHERE entity_id = 8 AND body @@> ''alpha'') r', tbl) INTO a_hm;
		EXECUTE format('SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT value, count FROM sift.facets(%L, %L, ''alpha'', 10)) r', bm25, kw) INTO a_fac;
		EXECUTE format('SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I GROUP BY dim_id) r', tbl) INTO a_pr;

		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_scan = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;

		EXECUTE format('SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I WHERE body @@> ''alpha'' AND dim_id >= 2 GROUP BY dim_id) r', tbl) INTO b_ha;
		EXECUTE format('SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT id, dim_id, metric FROM %I WHERE entity_id = 8 AND body @@> ''alpha'') r', tbl) INTO b_hm;
		EXECUTE format('SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id::text AS value, count(*) AS count FROM %I WHERE body @@> ''alpha'' GROUP BY dim_id::text) r', tbl) INTO b_fac;
		EXECUTE format('SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT dim_id, count(*), sum(metric) FROM %I GROUP BY dim_id) r', tbl) INTO b_pr;

		INSERT INTO _par_out VALUES (
			tbl,
			_except_diff(a_ha, b_ha) + _except_diff(a_hm, b_hm) + _except_diff(a_fac, b_fac) + _except_diff(a_pr, b_pr)
		);
	END LOOP;
END $$;
SELECT 'PAR_' || upper(tag) || '|' || diff FROM _par_out;
SQL
)
get_r() { sed -n "s/^$1|//p" <<<"$post_rec" | tail -n 1; }
r_ha_col=$(get_r HA_COL); r_ha_tbl=$(get_r HA_TBL)
r_pr_col=$(get_r PR_COL); r_pr_tbl=$(get_r PR_TBL)
r_par_col=$(get_r PAR_DOCS); r_par_tbl=$(get_r PAR_DOCS_TBL)
diag "Phase 2 post-crash: ha_col=$r_ha_col ha_tbl=$r_ha_tbl pr_col=$r_pr_col pr_tbl=$r_pr_tbl par_docs=$r_par_col par_docs_tbl=$r_par_tbl"

check "Phase 2 post-crash: Sift Hybrid Aggregate fires on docs ($r_ha_col) and docs_tbl ($r_ha_tbl)" \
	test "${r_ha_col}" = "Sift Hybrid Aggregate|sift_col|none|0" \
	  -a "${r_ha_tbl}" = "Sift Hybrid Aggregate|sift_table|none|0"
check "Phase 2 post-crash: sift_preagg fires with Answered From Stored Aggregates > 0 on docs ($r_pr_col) and docs_tbl ($r_pr_tbl)" \
	test "${r_pr_col%|*}" = "Sift Aggregate|none|docs_by_dim" -a "${r_pr_col##*|}" -gt 0 \
	  -a "${r_pr_tbl%|*}" = "Sift Aggregate|none|docs_tbl_by_dim" -a "${r_pr_tbl##*|}" -gt 0
check "Phase 2 post-crash: 0 EXCEPT ALL diff vs PG SeqScan on docs (diff=${r_par_col:-9})" \
	test "${r_par_col:-9}" = "0"
check "Phase 2 post-crash: 0 EXCEPT ALL diff vs PG SeqScan on docs_tbl (diff=${r_par_tbl:-9})" \
	test "${r_par_tbl:-9}" = "0"

traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log hpc) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
check "total runtime within fast budget (elapsed=${SECONDS}s)" test "$SECONDS" -lt 25

finish
