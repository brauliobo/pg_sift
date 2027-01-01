\echo Use "ALTER EXTENSION pg_sift_test UPDATE TO '1.1'" to execute this file. \quit

CREATE FUNCTION sift._test_col_scope_entries(index regclass, visible_only bool, OUT gen int8, OUT unit int4, OUT tid tid, OUT scope int4, OUT key int8) RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_test_col_scope_entries' LANGUAGE C STRICT;

-- Format major 2 (src/col/f2/): a sift_store_test index turned into an index of the new format, and the layers on top of it
CREATE FUNCTION sift._test_f2_scan_counters(reset bool) RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_f2_scan_counters' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_prune_counters(reset bool) RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_f2_prune_counters' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_plan_cache(reset bool) RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_f2_plan_cache' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_plan_cache_shm(reset bool) RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_f2_plan_cache_shm' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_plan_cache_drop() RETURNS void AS 'MODULE_PATHNAME', 'sift_test_f2_plan_cache_drop' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_plan_snapshot(index regclass, OUT partitions int4, OUT parts int8, OUT total_rows int8, OUT manifest_version int8) RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_f2_plan_snapshot' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_plan_tail_hydrations() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_plan_tail_hydrations' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scan_owns_cddir(index regclass) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_f2_scan_owns_cddir' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_init(index regclass) RETURNS void AS 'MODULE_PATHNAME', 'sift_test_f2_init' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_meta(index regclass, OUT major int4, OUT minor int4, OUT struct_size int4, OUT high_water int8, OUT meta_slab_end int8,
								   OUT npartitions int4, OUT manifest_version int8, OUT next_gen int8, OUT next_part_id int8, OUT total_rows int8,
								   OUT total_dead int8, OUT partdir_level int4)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_meta' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_meta_resize(rel regclass, size int4) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_meta_resize' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scopes(index regclass, first_ord int4, n int4) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_scopes' LANGUAGE C STRICT;
-- the summaries of the scopes of an index of format major 2 read as a query will: the cube of every key (month NULL: all time), the newest rows of a key, the state of the object
CREATE FUNCTION sift._test_f2_scope_keys(index regclass, scope_ord int4, month int4 DEFAULT NULL, OUT scope_key int8, OUT rows int8, OUT time_min int8, OUT time_max int8, OUT sums float8[])
	RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_f2_scope_keys' LANGUAGE C;
CREATE FUNCTION sift._test_f2_scope_latest(index regclass, scope_ord int4, scope_key int8, n int4) RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_f2_scope_latest' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_info(index regclass, scope_ord int4) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_scope_info' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_current(index regclass, scope_ord int4) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_f2_scope_current' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_refresh(index regclass, force bool DEFAULT false) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_scope_refresh' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_refresh_cas(index regclass, misses int4, OUT refreshed int4, OUT rejected int4)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_scope_refresh_cas' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_scope_pack_legacy() RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_scope_pack_legacy' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_dir(index regclass)
	RETURNS TABLE(scope_ord int4, flags int4, header_blk int8, meta_gen int8)
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_dir' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_sections(index regclass, required_unknown bool, inline_cap int4, max_extent int4, nbytes int8) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_sections' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_add_part(index regclass, part_id int8, plo int8, nrows int4, base_key int8, tid_base int8, xmin int8 DEFAULT 0,
									   level int4 DEFAULT 0, mode int4 DEFAULT 0, preagg bool DEFAULT false, reverse bool DEFAULT false) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_f2_add_part' LANGUAGE C;
CREATE FUNCTION sift._test_f2_drop_part(index regclass, part_id int8, plo int8, gen int8) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_drop_part' LANGUAGE C;
CREATE FUNCTION sift._test_f2_split(index regclass, part_id int8, plo int8, split int8) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_split' LANGUAGE C;
CREATE FUNCTION sift._test_f2_split_many(index regclass, part_id int8, plo int8, n int4, step int8) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_split_many' LANGUAGE C;
CREATE FUNCTION sift._test_f2_merge(index regclass, keep_id int8, keep_lo int8, drop_id int8, drop_lo int8) RETURNS void AS 'MODULE_PATHNAME', 'sift_test_f2_merge' LANGUAGE C;
CREATE FUNCTION sift._test_f2_partitions(index regclass, OUT part_id int8, OUT key_lo int8, OUT key_hi int8, OUT nparts int4, OUT total_rows int8,
										 OUT total_dead int8, OUT l0_parts int4, OUT has_slab bool, OUT has_pending bool)
	RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_f2_partitions' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_parts(index regclass, part_id int8, plo int8, OUT part_gen int8, OUT level int4, OUT flags int4, OUT nrows int8,
									OUT ndead int8, OUT has_dv bool, OUT key_lo int8, OUT key_hi int8, OUT has_xid bool, OUT ext_flags int4)
	RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_f2_parts' LANGUAGE C;
CREATE FUNCTION sift._test_f2_range(index regclass, lo int8, hi int8, OUT partitions int4, OUT pages int4, OUT first_part int8) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_range' LANGUAGE C;
CREATE FUNCTION sift._test_f2_check(index regclass) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_check' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_check_keys(index regclass) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_check_keys' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_leaves(index regclass)
	RETURNS TABLE(tid tid, leaf text, elem int4, val text, tag int4, payload text)
	AS 'MODULE_PATHNAME', 'sift_test_f2_leaves' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_pending_dead(rel regclass, OUT part_id int8, OUT addr int8)
	RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_f2_pending_dead' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_array_layout(index regclass) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_array_layout' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_preagg_index(index regclass, dim int4, measure int4)
	RETURNS TABLE(parts int4, granules int4, with_dead int4, corrected int4, rescanned int4, mismatched int4, dead int8)
	AS 'MODULE_PATHNAME', 'sift_test_f2_preagg_index' LANGUAGE C STRICT;
-- The cube of every granule less the union of its dead rows and the rows a column has a value on, against the cube of the rows that are left; the union and the two lists one after the other
CREATE FUNCTION sift._test_f2_preagg_excl(index regclass, dim_col int4, measure_col int4, null_col int4, OUT granules int4, OUT with_excl int4, OUT corrected int4, OUT rescanned int4, OUT mismatched int4, OUT naive_mismatched int4, OUT dead int8, OUT not_null int8, OUT overlap int8) RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_f2_preagg_excl' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_alloc(index regclass, nblocks int4, OUT start int8, OUT nblocks_out int4) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_alloc' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_alloc_stream(index regclass, nblocks int8) RETURNS TABLE(start int8, nblocks_out int4) AS 'MODULE_PATHNAME', 'sift_test_f2_alloc_stream' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_alloc_below(index regclass, nblocks int8, max_blk int8) RETURNS TABLE(start int8, nblocks_out int4) AS 'MODULE_PATHNAME', 'sift_test_f2_alloc_below' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_meta_alloc(index regclass) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_meta_alloc' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_release(index regclass, start int8, nblocks int4, safe text) RETURNS void AS 'MODULE_PATHNAME', 'sift_test_f2_release' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_release_uncommitted(index regclass, pages int4) RETURNS void AS 'MODULE_PATHNAME', 'sift_test_f2_release_uncommitted' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_reclaim(index regclass) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_reclaim' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_note_orphans(rel regclass) RETURNS void AS 'MODULE_PATHNAME', 'sift_test_f2_note_orphans' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_sweep(index regclass) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_sweep' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_lease_evict(index regclass) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_lease_evict' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_extend_file(index regclass, blocks int8) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_extend_file' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_bulk_extent(index regclass, blocks int4) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_bulk_extent' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_tail_shrink(index regclass, OUT blocks_truncated int8, OUT lock_skipped bool, OUT high_water int8, OUT file_blocks int8) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_tail_shrink' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_tail_relocate(index regclass) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_tail_relocate' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_tail_relocate(index regclass, single_step boolean) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_tail_relocate' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_rehome_stats(OUT requests int8, OUT windows int8, OUT holders int8, OUT peak_holders int8,
    OUT pages int8, OUT peak_pages int8, OUT peak_bytes int8, OUT peak_writes int8, OUT changes int8, OUT advances int8,
    OUT hw_before int8, OUT hw_after int8, OUT moved int8, OUT reason text, OUT cut int8, OUT used int8, OUT reusable int8,
    OUT key_advances int8, OUT offset_advances int8, OUT checkpoints int8, OUT checkpoint_pages int8,
    OUT hits int8, OUT reads int8, OUT dirtied int8, OUT written int8, OUT wal int8, OUT temp_read int8, OUT temp_written int8)
    RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_rehome_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_meta_inline(index regclass, OUT inline_off int4, OUT inline_len int4, OUT inline_parts int4, OUT flagged bool) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_meta_inline' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_fsm(index regclass) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_fsm' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_dump(index regclass, part_id int8, plo int8, gen int8, base_key int8, tid_base int8, mode int4 DEFAULT 0) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_dump' LANGUAGE C;
CREATE FUNCTION sift._test_f2_stage(index regclass, nrows int4, base_key int8, tid_base int8, xmin int8 DEFAULT 0, step int8 DEFAULT 1) RETURNS void AS 'MODULE_PATHNAME', 'sift_test_f2_stage' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_stage_flush(index regclass) RETURNS void AS 'MODULE_PATHNAME', 'sift_test_f2_stage_flush' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_stage_rows(index regclass) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_stage_rows' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_slab(index regclass, part_id int8, plo int8) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_slab' LANGUAGE C;
CREATE FUNCTION sift._test_f2_slab_flush(index regclass, part_id int8, plo int8) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_f2_slab_flush' LANGUAGE C;
CREATE FUNCTION sift._test_f2_delete(index regclass, part_id int8, plo int8, tid_base int8, first int4, count int4, step int4 DEFAULT 1, xmax int8 DEFAULT 0) RETURNS void AS 'MODULE_PATHNAME', 'sift_test_f2_delete' LANGUAGE C;
CREATE FUNCTION sift._test_f2_pending(index regclass, part_id int8, plo int8) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_pending' LANGUAGE C;
CREATE FUNCTION sift._test_f2_dv_append(index regclass, part_id int8, plo int8, gen int8, granule int4, row_ordinal int4) RETURNS bool
	AS 'MODULE_PATHNAME', 'sift_test_f2_dv_append' LANGUAGE C;
CREATE FUNCTION sift._test_f2_dv(index regclass, part_id int8, plo int8, gen int8, OUT granule int4, OUT kind text, OUT ndead int4, OUT unsettled bool) RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_f2_dv' LANGUAGE C;
CREATE FUNCTION sift._test_f2_visible(index regclass, part_id int8, plo int8, gen int8, OUT visible int8, OUT judged text) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_visible' LANGUAGE C;
CREATE FUNCTION sift._test_f2_seal(index regclass, part_id int8, plo int8, gen int8, OUT sealed bool, OUT flags int4) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_seal' LANGUAGE C;
CREATE FUNCTION sift._test_f2_part_xids(index regclass, part_id int8, plo int8, gen int8, OUT min_xid int8, OUT max_xid int8) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_part_xids' LANGUAGE C;
CREATE FUNCTION sift._test_f2_vers(index regclass, part_id int8, plo int8, gen int8, OUT granules int4, OUT single_xact int4, OUT vers_bytes int8) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_vers' LANGUAGE C;
CREATE FUNCTION sift._test_f2_vis_count(index regclass, heap regclass, stale bool DEFAULT false, OUT visible int8, OUT heap_pages int8) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_vis_count' LANGUAGE C;
CREATE FUNCTION sift._test_f2_preagg(index regclass, part_id int8, plo int8, gen int8, granule int4) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_preagg' LANGUAGE C;
CREATE FUNCTION sift._test_f2_candidates(index regclass, part_id int8, plo int8) RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_f2_candidates' LANGUAGE C;
CREATE FUNCTION sift._test_f2_compact(index regclass, part_id int8, plo int8, gens int8[], preagg bool DEFAULT false, remap bool DEFAULT true, OUT done bool, OUT new_gen int8,
									  OUT rows_in int8, OUT rows_out int8, OUT dead_dropped int8, OUT aborted_dropped int8, OUT frozen int8, OUT granules_copied int8, OUT granules_written int8, OUT bytes_out int8,
									  OUT dict_cols_remapped int8, OUT dict_codes_remapped int8, OUT writer_bytes int8)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_compact' LANGUAGE C;
CREATE FUNCTION sift._test_f2_tstride(index regclass, nrows int4) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_tstride' LANGUAGE C;
CREATE FUNCTION sift._test_f2_encs(index regclass, part_id int8, plo int8) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_encs' LANGUAGE C;
CREATE FUNCTION sift._test_f2_leaf_zones(index regclass, part_id int8, plo int8, leaf int4, op int4, literal text) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_leaf_zones' LANGUAGE C;
CREATE FUNCTION sift._test_f2_part_bytes(index regclass, part_id int8, plo int8) RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_f2_part_bytes' LANGUAGE C;
CREATE FUNCTION sift._test_f2_part_digest(index regclass, part_id int8, plo int8) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_part_digest' LANGUAGE C;
CREATE FUNCTION sift._test_f2_order(index regclass, part_id int8, plo int8) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_order' LANGUAGE C;
CREATE FUNCTION sift._test_f2_plan(index regclass, part_id int8, plo int8) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_plan' LANGUAGE C;
CREATE FUNCTION sift._test_f2_enc(kind text, pattern text, nrows int4, nulls bool DEFAULT false, tags bool DEFAULT false, wrap text DEFAULT 'none', tier text DEFAULT 'cold') RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_enc' LANGUAGE C STRICT;
-- A column with a value on nvalid of nrows rows as one granule: the validity the writer chose, the rows read without the values, the values and the vector read back
CREATE FUNCTION sift._test_f2_sparse(nrows int4, nvalid int4) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_sparse' LANGUAGE C STRICT;
-- The leaf of a key of jsonb documents of the shapes the arguments count: how the granule keeps which rows have the key, and the rows read back by sift_granule_decode_key_present
CREATE FUNCTION sift._test_f2_key(nrows int4, nvalid int4, njnull int4 DEFAULT 0, noverflow int4 DEFAULT 0, nrootkey int4 DEFAULT 0, presence_only bool DEFAULT false) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_key' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_fsst(pattern text, nstrings int4, detail bool DEFAULT false) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_fsst' LANGUAGE C STRICT;
-- The format major of an index of either format, from its block 0 (core/meta_peek.c): 1 or 2, 0 while it has no block
CREATE FUNCTION sift._test_index_format(index regclass) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_index_format' LANGUAGE C STRICT;
-- the ID of a phase gate by the name of its entry in src/core/span.h: a test holds the advisory lock sift.test_phase_gate plus it
CREATE FUNCTION sift._test_phase(name text) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_phase' LANGUAGE C STRICT;
-- The Top-N tournament (src/agg/topn/test.c): the rows it outputs over arrays cut into granules, parts and partitions, and the units it did not read.
CREATE FUNCTION sift._test_topn(k0 int8[], k1 int8[], k2 int8[], keep bool[], descs bool[], nulls_firsts bool[], granule_rows int4, granules_per_part int4,
								parts_per_partition int4, slab_rows int4, lim int8, off int8, with_ties bool DEFAULT false, workers int4 DEFAULT 1,
								frontier bool DEFAULT false) RETURNS TABLE(rank int4, idx int4)
	AS 'MODULE_PATHNAME', 'sift_test_topn' LANGUAGE C;
CREATE FUNCTION sift._test_topn_stats(OUT partitions_pruned int8, OUT parts_pruned int8, OUT granules_pruned int8, OUT granules_scanned int8,
									  OUT early_terminated bool)
	AS 'MODULE_PATHNAME', 'sift_test_topn_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f64_order(x float8) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_f64_order' LANGUAGE C STRICT;
-- The cardinality estimator (src/agg/cost/card_est_test.c): the estimate of predicates over the statistics folded from arrays.
CREATE FUNCTION sift._test_card_est(c0 int8[], c1 int8[], c2 int8[], doc bool[], present bool[], preds text, granule_rows int4 DEFAULT 1024,
									granules_per_partition int4 DEFAULT 16, sample int4 DEFAULT 64)
	RETURNS TABLE(est_rows float8, selectivity float8, g_eff float8, g_total float8, confidence float8, exact_zero bool, used_scope bool, ndv_c1 float8)
	AS 'MODULE_PATHNAME', 'sift_test_card_est' LANGUAGE C;
-- The first granule of the tail tie run of a window partition (src/agg/window_test.c)
CREATE FUNCTION sift._test_window_tail_tie(vals int8[], granule int4) RETURNS int4
	AS 'MODULE_PATHNAME', 'sift_test_window_tail_tie' LANGUAGE C STRICT;

-- 2048-row operators (src/agg/kern6/test.c): every SIMD level against scalar, through sift.simd.
-- Salted hash table, array element masks and the cost of a SiftAgg path (src/agg/core_test.c): the number of failed cases.
CREATE FUNCTION sift._test_salted_ht(seed int8, cases int4) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_salted_ht' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_agg_cost(g_eff float8, b_dec float8, n_groups float8, f_join float8, selectivity float8, is_preagg bool,
									is_streaming bool, max_workers int4, OUT workers int4, OUT startup float8, OUT total float8)
	AS 'MODULE_PATHNAME', 'sift_test_agg_cost' LANGUAGE C STRICT;
-- Group table beyond 16 byte keys (src/agg/ht_test.c): the number of failed cases.
CREATE FUNCTION sift._test_ht_grow() RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_ht_grow' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_ht_ext(seed int8, cases int4) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_ht_ext' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_dist_set(seed int8, cases int4) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_dist_set' LANGUAGE C STRICT;
-- The groups of strings in the table of strings of a collation (src/agg/ht_test.c); 0A000 for a collation that is not deterministic
CREATE FUNCTION sift._test_ht_text_groups(vals text[], collation oid) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_ht_text_groups' LANGUAGE C STRICT;
-- Two-phase radix-partitioned parallel aggregation (src/agg/par/radix_test.c): workers launched, groups out, wrong groups, partitions spilled, chunks taken, microseconds from the launch to the last output and to the end of the scan.
CREATE FUNCTION sift._test_radix_par(seed int8, workers int4, granules int4, groups int4, mode int4, local_cap int4, max_chunks int4,
									 OUT launched int4, OUT out_groups int8, OUT bad int8, OUT spilled int4, OUT chunks int4, OUT par_us int8, OUT scan_us int8)
	AS 'MODULE_PATHNAME', 'sift_test_radix_par' LANGUAGE C STRICT;
-- Guided work queue of the parallel scans (src/core/par/morsel_test.c): workers launched, claims, granules, granules not visited exactly once, claims out of protocol, longest claim, length of the last claim.
CREATE FUNCTION sift._test_morsel_par(seed int8, workers int4, parts int4, granules int4,
									  OUT launched int4, OUT claims int8, OUT total int8, OUT wrong int8, OUT bad_claims int8, OUT max_run int4, OUT tail_run int4)
	AS 'MODULE_PATHNAME', 'sift_test_morsel_par' LANGUAGE C STRICT;
-- Adaptive execution (src/agg/adaptive_test.c): the order of the conjuncts that the measures give, the circuit breaker of the join filter, the tiers of the groups and
-- the grouping sets under a budget, each against the same work with no limit.
CREATE FUNCTION sift._test_apipe(OUT moved_best_first bool, OUT barrier_violations int4, OUT reorders int4, OUT near_ranks_stable bool, OUT drift_followed bool,
								 OUT explored bool, OUT dense_after_empty bool)
	AS 'MODULE_PATHNAME', 'sift_test_apipe' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_apipe_filter(a int8[], b int8[], barrier bool, OUT matched int8, OUT reorders int4, OUT division_first bool)
	AS 'MODULE_PATHNAME', 'sift_test_apipe_filter' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_sip_adapt(granules int4, head_granules int4, head_match int4, tail_match int4, OUT rows_probed int8, OUT rows_total int8,
									 OUT auto_disables int4, OUT auto_reenables int4, OUT disabled_at_end bool, OUT reject_after_reenable_pct int4,
									 OUT level2_prunes bool, OUT missed int8)
	AS 'MODULE_PATHNAME', 'sift_test_sip_adapt' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_stream_exec(seed int8, cases int4) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_stream_exec' LANGUAGE C STRICT;

-- Runtime join filter (src/agg/sip_test.c): the number of failed cases, and the filter as the semi-filter of a join over two arrays.
CREATE FUNCTION sift._test_sip(seed int8, cases int4) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_sip' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_sip_filter(fact int8[], dim int8[], as_int4 bool) RETURNS TABLE(ord int4, pass bool)
	AS 'MODULE_PATHNAME', 'sift_test_sip_filter' LANGUAGE C STRICT;
-- Streaming window functions and DISTINCT ON over sorted arrays (src/agg/window_test.c): the results of each row as text, and the counters of the last run.
CREATE FUNCTION sift._test_window(part int8[], ord int8[], arg int8[], argf float8[], funcs text[], batch_rows int4 DEFAULT 2048, mode text DEFAULT 'window',
								  topk int8 DEFAULT 0, off int8 DEFAULT 0, lim int8 DEFAULT NULL, act bool[] DEFAULT NULL, keys_i32 bool DEFAULT false,
								  granule int4 DEFAULT 0) RETURNS TABLE(tag int8, part_idx int8, res text[])
	AS 'MODULE_PATHNAME', 'sift_test_window' LANGUAGE C;
CREATE FUNCTION sift._test_window_stats(OUT rows_in int8, OUT rows_looked int8, OUT rows_out int8, OUT skips int8, OUT max_pending int8,
										OUT granules_read int8, OUT granules_total int8)
	AS 'MODULE_PATHNAME', 'sift_test_window_stats' LANGUAGE C STRICT;
-- Vectorized expressions (src/agg/vexpr/test.c): a program written as a prefix expression over the columns of a table, the live rows' results as text.
CREATE FUNCTION sift._test_vexpr(prog text, i int8[], j int8[], k int4[], x float8[], y float8[], m bool[], d jsonb[], act bool[] DEFAULT NULL,
								 n int8[] DEFAULT NULL, w numeric[] DEFAULT NULL, t timestamp[] DEFAULT NULL, dt date[] DEFAULT NULL)
	RETURNS TABLE(ord int4, res text)
	AS 'MODULE_PATHNAME', 'sift_test_vexpr' LANGUAGE C;
CREATE FUNCTION sift._test_agg_explain(scenario int, format text, verbose bool DEFAULT false) RETURNS text
	AS 'MODULE_PATHNAME', 'sift_test_agg_explain' LANGUAGE C;
CREATE FUNCTION sift._test_vexpr_compiles(prog text) RETURNS bool
	AS 'MODULE_PATHNAME', 'sift_test_vexpr_compiles' LANGUAGE C STRICT;
-- the kernel of the GPU that counts the rows a program keeps: fast (made for its shape), general, or why there is none
CREATE FUNCTION sift._test_gpu_kernel(prog text) RETURNS text
	AS 'MODULE_PATHNAME', 'sift_test_gpu_kernel' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_state_flags(index regclass) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_state_flags' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_pin_codec(index regclass, kind int4) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_f2_pin_codec' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_pin_scale(index regclass, filter_low int8) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_pin_scale' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_pack_tails(index regclass) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_pack_tails' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_pack_info(index regclass, part_id int8, plo int8, OUT part_gen int8, OUT header_blk int8, OUT packed bool, OUT slot int4, OUT inline bool)
	RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_f2_pack_info' LANGUAGE C;
CREATE FUNCTION sift._test_f2_compact_racing(index regclass, part_id int8, plo int8, gens int8[], deleted_meanwhile int4) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_f2_compact_racing' LANGUAGE C;
CREATE FUNCTION sift._test_f2_compact_racing(index regclass, part_id int8, plo int8, gens int8[], deleted_meanwhile int4, aborted_first bool) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_f2_compact_racing' LANGUAGE C;
CREATE FUNCTION sift._test_f2_compact_racing(index regclass, part_id int8, plo int8, gens int8[], deleted_meanwhile int4, aborted_first bool, meanwhile_xid bool, workers int4) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_f2_compact_racing' LANGUAGE C;
-- The guards of the planners of the aggregation (src/agg/safety.c) and the bridges of Sift Aggregate (src/agg/bridge_test.c): whether a rewritten query has row security or a security barrier; the guards on
-- built nodes (the number of wrong answers); the ids of the rows the vector machine passes for a WHERE clause over the columns of the table of an index (NULL: it does not run it); what a query is as the
-- planner and the executor give it with the bridges (the plan has the node, the rows are those of the normal plan: 'ok' or what differs); the clauses the cardinality bridge made of a query.
CREATE FUNCTION sift._test_agg_guards() RETURNS int4
	AS 'MODULE_PATHNAME', 'sift_test_agg_guards' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_agg_query_rls(query text) RETURNS bool
	AS 'MODULE_PATHNAME', 'sift_test_agg_query_rls' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_agg_filter(idx regclass, cond text, p int8 DEFAULT NULL) RETURNS int8[]
	AS 'MODULE_PATHNAME', 'sift_test_agg_filter' LANGUAGE C;
CREATE FUNCTION sift._test_agg_check(query text, node text, bridges text[], ordered bool DEFAULT false) RETURNS text
	AS 'MODULE_PATHNAME', 'sift_test_agg_check' LANGUAGE C;
CREATE FUNCTION sift._test_agg_card(query text, OUT npreds int4, OUT nrest int4, OUT replaced bool, OUT pg_rows float8, OUT rows float8, OUT calls int4)
	AS 'MODULE_PATHNAME', 'sift_test_agg_card' LANGUAGE C STRICT;

CREATE FUNCTION sift._test_merge_work(reset bool, OUT loads int8, OUT visits int8, OUT orderings int8,
	OUT comparisons int8, OUT additions int8, OUT removals int8, OUT rechecks int8, OUT publications int8,
	OUT recycles int8, OUT max_inputs int8, OUT workspace int8, OUT hits int8, OUT reads int8,
	OUT dirtied int8, OUT written int8, OUT temp_reads int8, OUT temp_writes int8, OUT wal int8)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_test_merge_work' LANGUAGE C STRICT;

-- The queue of the background maintenance (src/core/maint/step_test.c): _test_maint_enqueue requests a step of an index of format major 2 as a trigger does (kind 3 is the compaction of a part),
-- _test_maint_stats reads the counters of the queue and how many requests it holds.
CREATE FUNCTION sift._test_maint_enqueue(index regclass, kind int4) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_maint_enqueue' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_maint_enqueue_part(index regclass, kind int4, part_id int8) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_maint_enqueue_part' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_maint_stats(OUT enqueued int8, OUT coalesced int8, OUT completed int8, OUT spawned int8, OUT pending int4)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_test_maint_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_maint_rel_stats(index regclass, reset boolean DEFAULT false, job text DEFAULT 'any', OUT enqueued int8, OUT attempts int8)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_test_maint_rel_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_maint_part_attempts(index regclass, job text DEFAULT 'any')
	RETURNS text AS 'MODULE_PATHNAME', 'sift_test_maint_part_attempts' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_maint_queue_diag(OUT locked_coalesced int8, OUT fast_coalesced int8, OUT seq int8)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_test_maint_queue_diag' LANGUAGE C STRICT;

-- The workers sift.max_maint_workers allows are those of the queue and those of the other kinds (src/core/worker.c): _test_worker_slots(n) and _test_maint_workers_hold(n) hold n of each as running ones
-- of this backend (0 gives them back) and say how many they got, _test_maint_workers says how many of each run.
CREATE FUNCTION sift._test_maint_pg_worker(connected bool DEFAULT true) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_maint_pg_worker' LANGUAGE C;
CREATE FUNCTION sift._test_worker_slots(n int4) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_worker_slots' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_maint_workers_hold(n int4) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_maint_workers_hold' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_maint_workers(OUT other int4, OUT queue int4) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_maint_workers' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_maint_rescan() RETURNS void AS 'MODULE_PATHNAME', 'sift_test_maint_rescan' LANGUAGE C STRICT;

-- The flushes of a transaction's staged rows and deletes since the backend started (src/col/f2/l0/stage.c), for the tests that bound them.
CREATE FUNCTION sift._test_derived_requests(OUT request_keys int8, OUT plan_hydrations int8, OUT l1_parts_walked int8)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_test_derived_requests' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_stage_flushes() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_stage_flushes' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_pack_drain(index regclass) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_f2_pack_drain' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_pack_pending(index regclass, blk int8) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_pack_pending' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_pack_rehome(index regclass) RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_pack_rehome' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_pack_stats(
    OUT probes int8,
    OUT checks int8,
    OUT reads int8,
    OUT writes int8,
    OUT staged int8,
    OUT retired int8,
    OUT conflicts int8,
    OUT publications int8,
    OUT list_pages int8,
    OUT descriptors int8,
    OUT locked_pages int8,
    OUT spill_read int8,
    OUT spill_written int8,
    OUT alloc_pages int8,
    OUT alloc_wal int8,
    OUT queue_pages int8,
    OUT queue_wal int8,
    OUT node_wal int8,
    OUT peak int8,
    OUT hits int8,
    OUT reads_pg int8,
    OUT dirtied int8,
    OUT written int8,
    OUT wal_bytes int8,
    OUT temp_read int8,
    OUT temp_written int8) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_pack_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_partlist_reads() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_partlist_reads' LANGUAGE C STRICT;

-- The reads of a chain of pending deletes since the backend started (src/col/f2/del/pend.c): a fetch by address asks the cached log of the partition, not the chain, so a statement reads it a few times and not once for a row.
CREATE FUNCTION sift._test_pend_del_reads() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_pend_del_reads' LANGUAGE C STRICT;

-- src/table/f2/lock/ovf.c: the entries of the row locks of a sift_table in the table of shared memory and in the chunks of the stripes that filled
CREATE FUNCTION sift._test_rowlock_stats(OUT in_table int8, OUT in_chunks int8, OUT chunks int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_rowlock_stats' LANGUAGE C STRICT;
-- the entries of those row locks that still announce a staged insert (SIFT_ROWLOCK_STAGED_INSERT): none once every inserter has ended
CREATE FUNCTION sift._test_rowlock_staged() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_rowlock_staged' LANGUAGE C STRICT;
-- the entries of those row locks that a prepared transaction holds (SIFT_ROWLOCK_PREPARE_HELD): a PREPARE TRANSACTION that fails leaves none
CREATE FUNCTION sift._test_rowlock_prepared() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_rowlock_prepared' LANGUAGE C STRICT;

-- The pages of column delta chains the cache of a sift_table's chains has read since the backend started (src/table/f2/chain_cache.c): a chain that grew is read from its newest page on, not whole
CREATE FUNCTION sift._test_chain_cache_pages() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_chain_cache_pages' LANGUAGE C STRICT;

-- The pool, the driver and the grouped aggregation of core/par and agg/par (src/core/par/test.c): threads used, runs done, groups of the last run, runs that gave a wrong number of rows or groups. cancel_at: the statement is cancelled at the n-th unit of work of the call, whichever thread takes it (0: never).
CREATE FUNCTION sift._test_par_group(workers int4, rows int4, groups int4, loops int4, cancel_at int4,
									 OUT threads int4, OUT runs int4, OUT out_groups int8, OUT bad int8)
	AS 'MODULE_PATHNAME', 'sift_test_par_group' LANGUAGE C STRICT;

-- Every cube of every granule of every part of an index against the values it was made of: the parts, those with SEC_PREAGG, the cubes, the granules, the cubes that leave a granule out, the cells and the cells that differ (src/col/f2/preagg/test.c)
CREATE FUNCTION sift._test_preagg_v2_check(index regclass, OUT parts int4, OUT with_preagg int4, OUT cubes int4, OUT granules int4, OUT skipped int4, OUT cells int8, OUT mismatched int4) RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_preagg_v2_check' LANGUAGE C STRICT;

-- The runs of column deltas the backend encoded again since the last call: the parts they named left their partition between the encoding and the lock (src/table/f2/col_delta/flush.c)
CREATE FUNCTION sift._test_col_delta_reencodes() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_col_delta_reencodes' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_col_delta_partlist_reads() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_col_delta_partlist_reads' LANGUAGE C STRICT;
-- {TID index misses an UPDATE resolved through the remaps of the column delta chains, remaps built for them} since the last call (src/col/f2/col_delta/srv.c)
CREATE FUNCTION sift._test_col_delta_remap_builds() RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_col_delta_remap_builds' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_cd_reads() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_f2_cd_reads' LANGUAGE C STRICT;

CREATE FUNCTION sift._test_col_drop_stats(reset bool DEFAULT false, OUT events int8, OUT owners int8, OUT deferred int8,
	OUT unique_heaps int8, OUT cleanups int8, OUT runs int8, OUT temp_read int8, OUT temp_written int8, OUT outstanding int8, OUT peak_bytes int8)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_test_col_drop_stats' LANGUAGE C STRICT;

-- src/col/f2/build/stats_test.c: telemetry from the most recent sift_f2_ambuild (serial or parallel): spill, staged chunks encoded and decoded, spill seeks,
-- partitions evicted to spill, reduce passes of a merge wider than its fan-in, whether the sample found the rows already in key order, and the partition a parallel
-- merge claimed first (the heaviest)
CREATE FUNCTION sift._test_build_stats(OUT ambuild_temp_bytes int8, OUT ambuild_temp_files int8, OUT partitions int4,
									  OUT parts_written int4, OUT workers_launched int4, OUT peak_stage_bytes int8,
									  OUT spilled_slices int8, OUT buf_file_seeks int8, OUT stage_chunks_encoded int8,
									  OUT stage_chunks_decoded int8, OUT stage_evictions int8, OUT reduce_passes int8,
									  OUT sample_monotonic bool, OUT first_claim int4) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_build_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_build_unique_stats(OUT validation_payload_bytes_decoded int8, OUT validation_temp_bytes int8,
											 OUT write_payload_rows int8, OUT parts_written_before_error int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_build_unique_stats' LANGUAGE C STRICT;
-- src/col/f2/tid/offsets_test.c: SEC_TID_OFFSETS of every entity part against the headers of its granules
CREATE FUNCTION sift._test_f2_tid_offsets(index regclass) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_tid_offsets' LANGUAGE C STRICT;
-- src/col/f2/scope/test.c: the summaries of an index built again as CREATE INDEX builds them (the workers of the last one), and the digest of what a read gets of one
CREATE FUNCTION sift._test_f2_scope_rebuild(index regclass) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_scope_rebuild' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_digest(index regclass, scope_ord int4) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_scope_digest' LANGUAGE C STRICT;
-- src/col/f2/heap_probe.c: the heap probe of the last validation of a concurrent build or seal of track_changes in this backend (reset: start again after reading)
CREATE FUNCTION sift._test_f2_probe_stats(reset bool DEFAULT false, OUT vm_pages_read int8, OUT heap_pages_read int8, OUT batches int8, OUT tids_offered int8,
										  OUT tids_vm_skipped int8, OUT tids_probed int8, OUT dead_found int8, OUT vm_overflow_skips int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_probe_stats' LANGUAGE C STRICT;
-- src/col/f2/write.c: the parts and granules the VACUUMs of this backend skipped by the visibility map, probed sparsely or scanned by their _tid
CREATE FUNCTION sift._test_f2_vac_stats(reset bool DEFAULT false, OUT parts_clean_skipped int8, OUT parts_sparse_probed int8, OUT parts_tid_scanned int8,
										OUT granules_clean_skipped int8, OUT granules_tid_scanned int8, OUT sparse_hash_probes int8, OUT slab_rows_offered int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_vac_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_vac_remap_stats() RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_f2_vac_remap_stats' LANGUAGE C STRICT;
-- src/col/f2/scope/stats_test.c: the scope summaries this backend built and refreshed since the last reset: the builder counters summed over serial builds and refreshes (peak_live: the
-- most of one), refreshes by mode, the overlays that served without a rewrite, the validation passes of concurrent builds, and the mode of the last one
CREATE FUNCTION sift._test_f2_scope_build_stats(reset bool DEFAULT false, OUT granules int8, OUT skipped int8, OUT pure int8, OUT impure int8, OUT cube_reads int8,
												OUT tail_reads int8, OUT route_granules int8, OUT row_decodes int8, OUT l1_flushes int8, OUT evictions int8,
												OUT l2_spills int8, OUT l2_spill_bytes int8, OUT peak_live int8, OUT full int4, OUT parts int4, OUT dirty int4,
												OUT combined int4, OUT overlay_skipped int8, OUT scope_validated_calls int8, OUT last_mode text,
												OUT fused_sources int4, OUT merge_peak_bytes int8, OUT runs int8, OUT qual_calls int8,
												OUT physical_granule_visits int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_build_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_refresh_stats(reset bool DEFAULT false, OUT full_builds int8, OUT rebuild_reason text,
												  OUT decoded_rows_by_partition jsonb, OUT metadata_swaps int8, OUT folded_rows_applied int8,
												  OUT rebuilt_partitions int8, OUT dirty_keys int8, OUT dirty_members int8,
												  OUT lineage_events_replayed int8, OUT parallel_workers_launched int8,
												  OUT exact_posting_hit_granules int8, OUT granules_after_part_expand int8,
												  OUT granules_after_key_expand int8, OUT em_repair_rows int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_refresh_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_drop_lineage(rel regclass, part_id int8) RETURNS int4
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_drop_lineage' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_compact_bridged(rel regclass, part_id int8, key_lo int8, gens int8[]) RETURNS bool
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_compact_bridged' LANGUAGE C;
CREATE FUNCTION sift._test_f2_scope_v3_info(index regclass, scope_ord int4, OUT version int4, OUT native_v3 bool,
											OUT npartitions int8, OUT live_granules int8, OUT part_dir_bytes int8,
											OUT part_cubes_bytes int8, OUT key_route_bytes int8, OUT l2_bytes int8,
											OUT unreachable_bytes int8, OUT part_local_keys int8, OUT total_bytes int8,
											OUT compat_native_v3 bool) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_v3_info' LANGUAGE C STRICT;
-- src/col/f2/compact/stats_test.c: the compactions this backend committed through VACUUM, sift.maintain() and sift.merge() since the last reset (deferred: given up), and the tiny parts
-- sift_compact_pack_tails moved with the pages that gave back
CREATE FUNCTION sift._test_f2_compact_stats(reset bool DEFAULT false, OUT calls int8, OUT join_calls int8, OUT rewrite_calls int8, OUT deferred int8, OUT granules_copied int8,
											OUT granules_reencoded int8, OUT rows_in int8, OUT rows_out int8, OUT dead_dropped int8, OUT frozen int8, OUT bytes_out int8,
											OUT dict_cols_remapped int8, OUT pack_parts_packed int8, OUT pack_pages_freed int8, OUT granules_written int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_compact_stats' LANGUAGE C STRICT;
-- src/col/f2/l0/stats_test.c: the level-0 slab flushes of this backend since the last reset
CREATE FUNCTION sift._test_f2_l0_stats(reset bool DEFAULT false, OUT slab_flushes int8, OUT href_flushes int8, OUT cold_href_flushes int8, OUT direct_l1_writes int8,
									   OUT storm_defers int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_l0_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_write_cells(reset bool DEFAULT false, OUT detoasts int8, OUT leaves int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_write_cells' LANGUAGE C STRICT;
-- src/col/f2/scope/test.c: chunk reuse counts from the last ctree pack and bytes decompressed by chunk_tree readers since the last reset
CREATE FUNCTION sift._test_f2_scope_pack_stats(reset bool DEFAULT false, OUT reused_chunks int8, OUT total_chunks int8, OUT decompressed_bytes int8,
	OUT extent_writes int8, OUT extent_reuses int8, OUT reused_bytes_written int8,
	OUT extent_payload_written int8, OUT reused_hot_hits int8, OUT reused_hot_misses int8,
	OUT extent_bytes_written int8, OUT reused_decompressed_bytes int8, OUT root_payload_written int8,
	OUT hot_packed_bytes int8,
	OUT cold_packed_bytes int8,
	OUT header_packed_bytes int8,
	OUT route_packed_bytes int8,
	OUT entity_month_packed_bytes int8,
	OUT dict_packed_bytes int8,
	OUT monthmap_packed_bytes int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_pack_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_chunks_rewritten(reset bool DEFAULT false) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_chunks_rewritten' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_packed_read_blocks(reset bool DEFAULT false) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_packed_read_blocks' LANGUAGE C STRICT;
-- src/col/f2/format_test.c: Format 2.0 / 2.1 versioning, capability flags and per-part header version inspection
CREATE FUNCTION sift._test_f2_upgrade_format(rel regclass, target_minor int4, add_compat_flags int8 DEFAULT 0) RETURNS text
	AS 'MODULE_PATHNAME', 'sift_test_f2_upgrade_format' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_meta_caps(rel regclass, OUT format_major int4, OUT format_minor int4, OUT compat_flags int8, OUT ro_compat_flags int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_meta_caps' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_unallocated_compat_bit() RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_f2_unallocated_compat_bit' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_part_versions(rel regclass, OUT part_gen int8, OUT hdr_version int4, OUT fmt21_flags int4, OUT desc_f21 bool) RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_test_f2_part_versions' LANGUAGE C STRICT;
-- src/bm25/segment/test.c: opt-in in-place Format 2.1 (1.10) upgrade for BM25 indexes
CREATE FUNCTION sift._test_bm25_upgrade_format(index regclass) RETURNS bool
	AS 'MODULE_PATHNAME', 'sift_test_bm25_upgrade_format' LANGUAGE C STRICT;
-- src/col/f2/track.c: thin wrapper for sift_f2_track_seal_step(regclass, bool, timestamptz)
CREATE FUNCTION sift._test_f2_track_seal_step(index regclass, allow_rearm bool, enqueued_at timestamptz) RETURNS text
	AS 'MODULE_PATHNAME', 'sift_test_f2_track_seal_step_at' LANGUAGE C;

-- the payloads of the OVERFLOW slots of a document as the value of an attribute of a row (col/shred/test.c): key is a column, -(1 + group) for a list
CREATE FUNCTION sift._test_shred_payloads(doc jsonb, spec text, attname text, OUT key int4, OUT slot int8, OUT payload jsonb) RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_test_shred_payloads' LANGUAGE C STRICT;

-- The memory a backend keeps between statements gives way to errors and to the budget: the indexes of the manifests by address it keeps (src/col/f2/locate.c), the index-only scan
-- nodes of the running queries that have not run yet (src/col/am/ioss.c), and one step of a worker's compaction at the tier of its request (src/col/f2/vacuum/run.c)
CREATE FUNCTION sift._test_f2_tid_indexes() RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_tid_indexes' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_col_ioss_pending() RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_col_ioss_pending' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_compact_step(index regclass, part_id int8, tier int4) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_compact_step' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_claim_route(index regclass, kind int4, part_id int8, key_lo int8) RETURNS int8[] AS 'MODULE_PATHNAME', 'sift_test_f2_claim_route' LANGUAGE C;
CREATE FUNCTION sift._test_f2_maint_enqueue_part(index regclass, kind int4, part_id int8, plo int8, tier int4 DEFAULT -1) RETURNS text AS 'MODULE_PATHNAME', 'sift_test_f2_maint_enqueue_part' LANGUAGE C;
-- a partition of a sift_col index or a sift_table made hot as its contending writers would (src/col/f2/l0/stage_test.c)
CREATE FUNCTION sift._test_f2_l0_hot_promote(rel regclass, href bool) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_f2_l0_hot_promote' LANGUAGE C STRICT;
-- The slab of the first partition as its manifest publishes it and as walks of its anchor and of the directory that anchor drains count it (src/col/f2/l0/stage_test.c)
CREATE FUNCTION sift._test_f2_l0_totals(rel regclass, OUT anchor int8, OUT published_pages int8, OUT published_rows int8, OUT walked_pages int8, OUT walked_rows int8,
	OUT sealed_pages int8, OUT sealed_rows int8) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_f2_l0_totals' LANGUAGE C STRICT;
-- the entries of the registry of damaged indexes in force for this database, and whether its count of those in force is right (src/core/quarantine/sql.c)
CREATE FUNCTION sift._test_quarantine_active(OUT in_force int4, OUT count_right bool) RETURNS record AS 'MODULE_PATHNAME', 'sift_test_quarantine_active' LANGUAGE C STRICT;
-- the last page of the pending deletes of a partition linked back to the first, its checksum made again: a chain that loops (src/col/f2/del/pend_test.c); the pages of the chain
CREATE FUNCTION sift._test_f2_pend_loop(index regclass, part_id int8, plo int8) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_f2_pend_loop' LANGUAGE C;
-- width bytes of a page set to a little-endian value and the checksum of the page made again, without WAL (src/col/f2/del/pend_test.c): damage that the checksum does not see
CREATE FUNCTION sift._test_f2_poke_sealed(rel regclass, blkno int8, "offset" int4, value int8, width int4) RETURNS void
	AS 'MODULE_PATHNAME', 'sift_test_f2_poke_sealed' LANGUAGE C STRICT;
-- The barrier of the phases of a parallel build with a leader and two workers, one of which stops as the scenario says (src/core/parbuild_test.c): the phases the workers passed
CREATE FUNCTION sift._test_par_barrier(scenario text) RETURNS int4 AS 'MODULE_PATHNAME', 'sift_test_par_barrier' LANGUAGE C STRICT;
-- The bytes of sift.max_server_memory_usage the memory trackers of this backend hold admitted (src/core/memtrack_test.c)
CREATE FUNCTION sift._test_mem_admitted() RETURNS int8 AS 'MODULE_PATHNAME', 'sift_test_mem_admitted' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_mem_admission(OUT scope text, OUT bytes int8, OUT cap int8) RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_mem_admission' LANGUAGE C STRICT;
-- Whether a queue worker stops after writing pages or logging a table lock (src/core/maint/step_test.c)
CREATE FUNCTION sift._test_maint_step_spent(tier int4, written_kb int4, budget_bytes int4, lock_rel oid DEFAULT 0) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_maint_step_spent' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_phases(inputs jsonb DEFAULT '{}', OUT schema_version int4, OUT schema_digest text,
	OUT phase_id text, OUT resource_id text, OUT unit text, OUT kind text, OUT test_id text, OUT bound numeric,
	OUT explanation jsonb, OUT backend_visits bigint) RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_test_phases' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_progress_frames(regclass, int4) RETURNS bool AS 'MODULE_PATHNAME', 'sift_test_progress_frames' LANGUAGE C STRICT;
-- src/col/f2/preagg/stats_test.c: incremental refresh counters for sift_preagg since the last reset
CREATE FUNCTION sift._test_f2_preagg_refresh_stats(reset bool DEFAULT false, OUT base_granules_decoded int8,
	OUT summary_granules_reused int8, OUT lookup_exact_matches int8, OUT summary_only_compaction_merges int8,
	OUT payload_bytes_written int8, OUT dep_postings_decoded int8, OUT logical_slices_changed int8,
	OUT intermediate_cube_remaps int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_preagg_refresh_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_stream_stats(reset bool DEFAULT false, OUT dset_stream_reads int8,
	OUT dset_stream_bytes int8, OUT lazy_group_reads int8, OUT lazy_group_bytes int8,
	OUT dset_packed_bytes int8, OUT lazy_group_packed_bytes int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_stream_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_map_infer_puts(reset bool DEFAULT false) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_map_infer_puts' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_map_keys(index regclass, scope_ord int4) RETURNS text[]
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_map_keys' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_fanout_stats(reset bool DEFAULT false, OUT fanout_folds int8,
	OUT membership_spills int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_fanout_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_preagg_build_stats(reset bool DEFAULT false, OUT dict_reverse_lookups int8,
	OUT engine_probes int8, OUT pred_measure_decodes_skipped int8, OUT pred_measure_decodes_unnecessary int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_preagg_build_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_scope_proj_em_stats(reset bool DEFAULT false, OUT non_member_payload_decodes int8,
	OUT member_first_skips int8, OUT em_post_sparse_cube_reads int8, OUT em_sparse_drops int8,
	OUT em_slot_cache_hits int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_scope_proj_em_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_preagg_dir_stats(reset bool DEFAULT false, OUT prior_payload_opens int8,
	OUT base_rows_rescanned int8, OUT payload_bytes_written int8, OUT summary_granules_reused int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_preagg_dir_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_preagg_contrib_stats(reset bool DEFAULT false, OUT contrib_children_merged int8,
	OUT unchanged_payload_bytes_rewritten int8, OUT base_granules_decoded int8, OUT payload_bytes_written int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_preagg_contrib_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_preagg_storage_breakdown(index regclass, OUT sec_tag text, OUT parts int4,
	OUT total_rows int8, OUT version int4, OUT compressed bool, OUT stored_bytes int8, OUT raw_bytes int8,
	OUT header_bytes int8, OUT cell_bytes int8, OUT dist_bytes int8) RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_test_f2_preagg_storage_breakdown' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_morsel_weighted(workers int4, granules int4[], weights int8[],
	OUT launched int4, OUT total_granules int8, OUT wrong_visits int8, OUT local_claims int8,
	OUT stolen_claims int8, OUT min_lane_work int8, OUT max_lane_work int8, OUT first_lane_granules int4)
	RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_morsel_weighted' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_cfilt_stats(reset bool DEFAULT false, OUT packed_passes int8,
	OUT full_decoded_arrays int8, OUT blocks_touched int8, OUT blocks_decoded int8,
	OUT blocks_skipped int8, OUT empty_mask_evals int8, OUT dict_recheck_emitted int8,
	OUT simd_vert_set int8, OUT simd_vert_bm int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_cfilt_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_exec_dict_stats(reset bool DEFAULT false, OUT code_u32_decodes int8,
	OUT code_i64_temps int8, OUT str_view_allocs int8, OUT group_batches int8,
	OUT dist_batches int8, OUT shared_batches int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_exec_dict_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_fsst_len_decoded(reset bool DEFAULT false) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_f2_fsst_len_decoded' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_zstd_dict_count(rel regclass) RETURNS int4
	AS 'MODULE_PATHNAME', 'sift_test_f2_zstd_dict_count' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_col_codec_stats(rel regclass, OUT col int4, OUT enc text, OUT chunks int4,
	OUT bytes int8, OUT nrows int8) RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_test_f2_col_codec_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_exec_late_stats(reset bool DEFAULT false, OUT payload_granule_decodes int8,
	OUT payload_col_fills int8, OUT rejected_granules_skipped int8, OUT filter_gated_skips int8,
	OUT map_dict_resolutions int8, OUT map_elem_value_decodes int8, OUT parent_detoasts int8,
	OUT doc_rereads int8, OUT doc_reread_cache_hits int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_exec_late_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_preagg_soa_stats(reset bool DEFAULT false, OUT blocks_read int8,
	OUT blocks_pruned int8, OUT stream_bytes_decoded int8, OUT svec_dict32_batches int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_preagg_soa_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_preagg_soa_info(index regclass, OUT sec_tag text, OUT version int4,
	OUT total_blocks int8, OUT total_cells int8, OUT soa_bytes int8, OUT row_bytes int8) RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_test_f2_preagg_soa_info' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_f2_lookup_plan_stats(reset bool DEFAULT false, OUT raw_cube_reads int8,
	OUT deps_sec_validations int8, OUT rdep_payload_evals int8, OUT rdep_parts_written int8) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_f2_lookup_plan_stats' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_maint_rss_probe(alloc_kb int4, OUT rss_before int8, OUT rss_after int8,
	OUT released int8, OUT budget int8, OUT trimmed bool) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_maint_rss_probe' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_scope_meta_linear(nparts int4, OUT elapsed_us int8, OUT ok bool) RETURNS record
	AS 'MODULE_PATHNAME', 'sift_test_scope_meta_linear' LANGUAGE C STRICT;
-- Phase 0 Rust FFI boundary smoke tests (postgres/test/pg_test_04.c)
CREATE FUNCTION sift._test_rs_roundtrip(x bigint) RETURNS bigint
	AS 'MODULE_PATHNAME', 'sift_test_rs_roundtrip' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_rs_panic(kind int4 DEFAULT 0) RETURNS void
	AS 'MODULE_PATHNAME', 'sift_test_rs_panic' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_rs_host_err(rel regclass) RETURNS void
	AS 'MODULE_PATHNAME', 'sift_test_rs_host_err' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_rs_handle_abort(fail bool DEFAULT false) RETURNS bigint
	AS 'MODULE_PATHNAME', 'sift_test_rs_handle_abort' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_raise_full(int4) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_raise_full' LANGUAGE C PARALLEL SAFE;
CREATE FUNCTION sift._test_guard(test_case int4, function regprocedure DEFAULT 0, arg int4 DEFAULT 0,
	raiser regprocedure DEFAULT 'sift._test_raise_full(int4)') RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_guard' LANGUAGE C STRICT PARALLEL SAFE;
CREATE FUNCTION sift._test_in_copy() RETURNS boolean
	AS 'MODULE_PATHNAME', 'sift_test_in_copy' LANGUAGE C;
CREATE FUNCTION sift._test_guard_cost(kind int4, rounds int4) RETURNS float8
	AS 'MODULE_PATHNAME', 'sift_test_guard_cost' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_guard_instructions(kind int4) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_guard_instructions' LANGUAGE C STRICT;
CREATE FUNCTION sift._test_shared_spill(step int4, files int8 DEFAULT 0) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_shared_spill' LANGUAGE C STRICT PARALLEL SAFE;
CREATE FUNCTION sift._test_build_codecs(fact int4) RETURNS int8
	AS 'MODULE_PATHNAME', 'sift_test_build_codecs' LANGUAGE C STRICT;
