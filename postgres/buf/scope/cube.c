#include "postgres/ffi.h"
#include "access/table.h"
#include "funcapi.h"
#include "col/f2/cube/int.h"
#include "col/f2/del/pend.h"
#include "col/f2/preagg/ffi.h"
#include "col/skip/skip.h"
#include "col/f2/tier/ffi.h"
#include "core/runtime.h"
#include "core/f2/ffi.h"
#include "core/ffi.h"
#include "core/scan_types.h"
#include "postgres/callbacks/buf.h"
extern const struct {
	bool (*sift_slc_merge)(const struct SiftScopeMeta *const *src, uint32 nsrc, StringInfo out);
	void (*sift_scope_map_meas_write)(StringInfo out, const SiftScopeMapMeasures *maps);
	bool (*sift_scope_map_meas_read)(SiftScopeMapMeasures *maps, const struct SiftScopeSection *sec);
	void (*sift_scope_base_bins_write)(StringInfo out, const SiftScopeBaseBins *bins);
	bool (*sift_scope_base_bins_read)(SiftScopeBaseBins *bins, SiftScopeMapMeasures *maps, const struct SiftScopeSection *sec);
	void (*sift_scope_list_meas_write)(StringInfo out, const SiftScopeListMeasures *lists);
	bool (*sift_scope_list_meas_read)(struct SiftScopeMeta *meta, const struct SiftScopeSection *sec);
	bool (*sift_opt_dir_read_footer)(const SiftScopeSection *opt_dir, uint32 expect_magic, SiftScopeOptStreamFooter *ft);
	bool (*sift_opt_stream_verify_ranges)(const SiftScopeSection *dir_sec, const SiftScopeOptStreamFooter *ft, uint64 pay_end, uint64 *off_out);
} sift_fn_tbl_2_scope_api;
#define sift_slc_merge (sift_fn_tbl_2_scope_api.sift_slc_merge)
#define sift_scope_map_meas_write (sift_fn_tbl_2_scope_api.sift_scope_map_meas_write)
#define sift_scope_map_meas_read (sift_fn_tbl_2_scope_api.sift_scope_map_meas_read)
#define sift_scope_base_bins_write (sift_fn_tbl_2_scope_api.sift_scope_base_bins_write)
#define sift_scope_base_bins_read (sift_fn_tbl_2_scope_api.sift_scope_base_bins_read)
#define sift_scope_list_meas_write (sift_fn_tbl_2_scope_api.sift_scope_list_meas_write)
#define sift_scope_list_meas_read (sift_fn_tbl_2_scope_api.sift_scope_list_meas_read)
#define sift_opt_dir_read_footer (sift_fn_tbl_2_scope_api.sift_opt_dir_read_footer)
#define sift_opt_stream_verify_ranges (sift_fn_tbl_2_scope_api.sift_opt_stream_verify_ranges)
#ifdef SIFT_TESTING
static inline void sift_em_test_note_slot_cache_hit(void) {
	sift_f2_scope_proj_em_stats.em_slot_cache_hits++;
}
#endif
typedef struct F2aProbeVtable {
	uint32		(*lower_bound) (void *arg, int64 member);
	SiftScopeMemberSpan (*member_at) (void *arg, uint32 pos);
	int64		(*key_at) (void *arg, uint32 pos);
	uint32		(*ordinal_at) (void *arg, uint64 pos);
	void		(*close) (void *arg);
	bool		(*lookup_member) (void *arg, int64 member, uint64 *first, uint64 *end);
	bool		(*range_hits) (void *arg, int64 lo, int64 hi);
	void		(*write_pck2) (void *arg, SiftScopeWrite *out);
	SiftScopePairMap *(*materialize) (void *arg);
	void		(*scan_range) (void *arg, int64 lo, int64 hi, void (*cb) (void *ctx, int64 member, int64 key), void *ctx);
	uint32		nsingle;
	bool		repeat, has_multi, lazy_keys;
	int64		first_multi;
} F2aProbeVtable;
typedef struct F2aProbeBox {
	void	   *rs_state;
	SiftScopePairProbe probe;
} F2aProbeBox;
typedef struct F2aRemapRun {
	uint32		new_base, old_base, ng;
} F2aRemapRun;
typedef struct F2aRemapSrc {
	const SiftScopeGranSource *inner;
	const F2aRemapRun *runs;
	uint32		nruns;
} F2aRemapSrc;
#define sift_f2a_preagg_emit_cell ((void (*)(void *vctx, const SiftScopePreaggCell *cell)) sift_vtbl_f2_scope_host_pg[47])
#define sift_f2a_cow_touched_member_cb ((void (*)(const SiftScopePairMap *pm, int64 m, void *arg)) sift_vtbl_f2_scope_host_pg[46])
#define sift_f2a_cow_add_key_cb ((void (*)(void *ctx, int64 member, int64 key)) sift_vtbl_f2_scope_host_pg[44])
#define sift_f2a_cow_node_ent_cb ((void (*)(void *ctx, int64 member, int64 key)) sift_vtbl_f2_scope_host_pg[45])
#define sift_rs_f2a_refresh_touched_member ((void (*)(const SiftScopePairMap *pm, int64 m, void *arg)) sift_vtbl_f2_scope_host_pg[137])
#define sift_rs_f2a_refresh_touched_fallback ((bool (*)(const SiftScopePairMap *pm, bool has_mm, int64 lo_m, int64 hi_m, void *arg)) sift_vtbl_f2_scope_host_pg[136])
#define sift_rs_f2a_remap_gidx ((uint32 (*)(const F2aRemapRun *runs, uint32 nruns, uint32 gidx, bool *ok)) sift_vtbl_f2_scope_host_pg[138])
#define sift_rs_f2a_remap_mmask_step ((uint32 (*)(const F2aRemapRun *runs, uint32 nruns, uint32 abs_pos, uint32 rem, uint32 *old_first)) sift_vtbl_f2_scope_host_pg[139])
#define sift_rs_f2a_scope_inspect ((SiftStatus (*)(void *fcinfo, bool section_sizes, SiftErrBuf *err)) sift_vtbl_f2_scope_host_pg[140])
#ifdef SIFT_TESTING
#define sift_rs_f2a_test_scope_summary ((SiftStatus (*)(const char *name, int64_t seed, char **out_ptr, uint32_t *out_len, SiftErrBuf *err)) sift_vtbl_f2_scope_host_pg_testing[1])
extern void (*sift_scope_par_merge_stitch_hook) (uint32 shard_idx, const struct SiftEmitStreamStitch *info);
void		(*sift_scope_par_merge_stitch_hook) (uint32 shard_idx, const struct SiftEmitStreamStitch *info) = NULL;
#endif
static void f2a_phase_visit(uint32_t id)
{
#ifdef SIFT_TESTING
	static const SiftResourceId ids[] = {
		sift_resource_id(scope_build_windows, sbld_unspill_visits, count),
		sift_resource_id(scope_build_windows, fold_key_visits, count),
		sift_resource_id(scope_build_windows, emit_key_nodes_coalesced_pool_visits, count),
		sift_resource_id(scope_build_windows, build_end_emit_visits, count),
		sift_resource_id(scope_build_merge, build_end_emit_visits, count),
		sift_resource_id(scope_refresh_part_local, add_part_owned_visits, count),
		sift_resource_id(scope_cube_cut, member_rows_visits, count),
		sift_resource_id(scope_cube_cut, granule_cut_visits, count),
		sift_resource_id(scope_build_windows, homes_keep_part_visits, count),
		sift_resource_id(scope_build_windows, remap_arrival_visits, count),
		sift_resource_id(scope_build_windows, save_time_visits, count),
		sift_resource_id(scope_build_windows, merge_time_visits, count),
		sift_resource_id(scope_build_windows, sbld_key_reset_cb_visits, count),
		sift_resource_id(scope_refresh_absorb, note_owners_visits, count),
		sift_resource_id(scope_refresh_absorb, note_edited_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_member_lower_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_held_granules_visits, count),
		sift_resource_id(scope_refresh_absorb, take_key_visits, count),
		sift_resource_id(scope_refresh_absorb, noted_dirty_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_dirty_rows_visits, count),
		sift_resource_id(scope_refresh_absorb, add_leaves_visits, count),
		sift_resource_id(scope_build_members, em_hll_union_visits, count),
		sift_resource_id(scope_build_members, em_spill_visits, count),
		sift_resource_id(scope_build_members, em_finish_visits, count),
		sift_resource_id(scope_build_members, em_split_visits, count),
		sift_resource_id(scope_build_members, em_stitch_visits, count),
		sift_resource_id(scope_cube_pack, scope_write_months_visits, count),
		sift_resource_id(scope_build_flat, scope_write_flat_visits, count),
		sift_resource_id(scope_build_merge, emit_parts_visits, count),
		sift_resource_id(scope_native_v3, join_key_stream_visits, count),
		sift_resource_id(scope_native_v3, bloom_popcount_visits, count),
		sift_resource_id(scope_cube_pack, l1_encode_full_visits, count),
		sift_resource_id(scope_native_v3, excl_ensure_visits, count),
		sift_resource_id(scope_native_v3, excl_merge_key_visits, count),
		sift_resource_id(scope_native_v3, join_merge_l2_visits, count),
		sift_resource_id(scope_refresh_part_local, refresh_kept_load_visits, count),
		sift_resource_id(scope_cube_cut, member_write_visits, count),
		sift_resource_id(scope_cube_cut, sbld_member_put_visits, count),
		sift_resource_id(scope_cube_cut, member_head_visits, count),
		sift_resource_id(scope_cube_cut, member_merge_visits, count),
		sift_resource_id(scope_cube_cut, sbld_member_sort_visits, count),
		sift_resource_id(scope_cube_cut, sbld_member_next_visits, count),
		sift_resource_id(scope_build_merge, merge_entries_visits, count),
		sift_resource_id(scope_build_merge, merge_slices_visits, count),
		sift_resource_id(scope_merge_keys, sec_win_read_visits, count),
		sift_resource_id(scope_merge_keys, win_l1_read_visits, count),
		sift_resource_id(scope_merge_keys, win_excl_read_visits, count),
		sift_resource_id(scope_merge_keys, merge_key_range_visits, count),
		sift_resource_id(scope_build_merge, merge_with_pools_visits, count),
		sift_resource_id(scope_build_members, merge_members_visits, count),
		sift_resource_id(scope_build_members, stitch_members_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_note_coarse_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_note_granule_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_build_layout_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_local_to_global_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, find_coarse_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, encode_member_grans_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_finish_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_mw_push_block_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_collect_pids_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, decode_member_grans_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_check_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_lookup_in_part_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_lookup_parts_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mw_copy_part_verbatim_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, decode_part_to_acc_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_merge_sources_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, decode_meta_part_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_refresh_merge_visits, count),
		sift_resource_id(scope_pair_probe, scope_member_pairmap_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_check_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, stage_flush_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_write_iter_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_find_block_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_lookup_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_fetch_block_bytes_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_iter_next_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_iter_close_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_iter_open_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, spm_iter_next_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, spm_iter_close_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, spm_iter_open_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, route_iter_next_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, ent_route_iter_open_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pair_iter_diff_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_decode_block_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_probe_lower_bound_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_probe_member_at_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_probe_ordinal_at_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_probe_key_at_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_probe_close_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_pairmap_visits, count),
		sift_resource_id(scope_refresh_part_local, part_id_in_visits, count),
		sift_resource_id(scope_refresh_part_local, granule_part_id_visits, count),
		sift_resource_id(scope_refresh_part_local, u64_in_sorted_visits, count),
		sift_resource_id(scope_refresh_part_local, u64_sort_dedup_visits, count),
		sift_resource_id(scope_refresh_part_local, pcw_init_budget_visits, count),
		sift_resource_id(scope_refresh_part_local, pcw_push_entry_visits, count),
		sift_resource_id(scope_refresh_part_local, pcw_copy_key_filtered_visits, count),
		sift_resource_id(scope_refresh_part_local, pcw_merge_group_visits, count),
		sift_resource_id(scope_refresh_part_local, pcw_finish_visits, count),
		sift_resource_id(scope_refresh_part_local, sbld_pcontrib_fold_key_visits, count),
		sift_resource_id(scope_refresh_part_local, sbld_pcontrib_prepare_visits, count),
		sift_resource_id(scope_refresh_part_local, pcontrib_merge_sources_visits, count),
		sift_resource_id(scope_refresh_part_local, refresh_all_parts_dirty_visits, count),
		sift_resource_id(scope_refresh_part_local, plan_drops_part_local_visits, count),
		sift_resource_id(scope_refresh_part_local, pcontrib_load_cold_visits, count),
		sift_resource_id(scope_build_merge, scpool_init_entries_visits, count),
		sift_resource_id(scope_build_merge, pool_write_visits, count),
		sift_resource_id(scope_build_merge, scpool_copy_blocks_visits, count),
		sift_resource_id(scope_build_merge, pool_read_owned_visits, count),
		sift_resource_id(scope_build_windows, sort_batch_visits, count),
		sift_resource_id(scope_build_windows, sort_grow_visits, count),
		sift_resource_id(scope_build_windows, scsort_put_visits, count),
		sift_resource_id(scope_build_windows, sort_merge_visits, count),
		sift_resource_id(scope_build_windows, scsort_finish_visits, count),
		sift_resource_id(scope_refresh_part_local, bytes_dup_visits, count),
		sift_resource_id(scope_refresh_part_local, repair_outputs_keep_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, mpost_hit_cb_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, granules_hit_visits, count),
		sift_resource_id(scope_refresh_absorb, held_granules_hit_visits, count),
		sift_resource_id(scope_refresh_part_local, refresh_dirty_visits, count),
		sift_resource_id(scope_native_v3, retire_parts_visits, count),
		sift_resource_id(scope_refresh_part_local, prepare_part_swap_visits, count),
		sift_resource_id(scope_refresh_absorb, psub_add_many_visits, count),
		sift_resource_id(scope_refresh_absorb, delta_part_visits, count),
		sift_resource_id(scope_refresh_absorb, delta_gone_visits, count),
		sift_resource_id(scope_refresh_absorb, fold_granule_visits, count),
		sift_resource_id(scope_refresh_absorb, swap_slice_visits, count),
		sift_resource_id(scope_refresh_absorb, delta_free_visits, count),
		sift_resource_id(scope_refresh_absorb, keep_moved_visits, count),
		sift_resource_id(scope_refresh_absorb, take_node_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_keep_l2_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_take_rows_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_free_taken_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_slice_swaps_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_absorbed_add_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_absorbed_keep_visits, count),
		sift_resource_id(scope_refresh_absorb, set_cells_visits, count),
		sift_resource_id(scope_read_overlay, check_part_visits, count),
		sift_resource_id(scope_read_overlay, read_deltas_visits, count),
		sift_resource_id(scope_read_overlay, delta_lower_visits, count),
		sift_resource_id(scope_read_overlay, scope_absorbed_cells_visits, count),
		sift_resource_id(scope_read_overlay, scope_absorbed_read_visits, count),
		sift_resource_id(scope_read_overlay, ent_lower_visits, count),
		sift_resource_id(scope_read_overlay, scope_absorbed_span_rows_visits, count),
		sift_resource_id(scope_native_v3, crc32c_update_visits, count),
		sift_resource_id(scope_native_v3, build_part_dir_visits, count),
		sift_resource_id(scope_native_v3, collect_append_visits, count),
		sift_resource_id(scope_native_v3, emit_part_dir_visits, count),
		sift_resource_id(scope_native_v3, emit_part_cubes_visits, count),
		sift_resource_id(scope_native_v3, meta_open_visits, count),
		sift_resource_id(scope_native_v3, part_owner_at_visits, count),
		sift_resource_id(scope_native_v3, copy_parts_visits, count),
		sift_resource_id(scope_native_v3, find_run_in_part_visits, count),
		sift_resource_id(scope_native_v3, part_dir_find_visits, count),
		sift_resource_id(scope_native_v3, resolve_local_visits, count),
		sift_resource_id(scope_native_v3, gidx_part_visits, count),
		sift_resource_id(scope_native_v3, granule_part_id_visits, count),
		sift_resource_id(scope_native_v3, route_key_range_visits, count),
		sift_resource_id(scope_native_v3, unreachable_bytes_visits, count),
		sift_resource_id(scope_native_v3, foreach_key_blob_visits, count),
		sift_resource_id(scope_native_v3, blob_month_cube_visits, count),
		sift_resource_id(scope_native_v3, key_cube_merge_visits, count),
		sift_resource_id(scope_native_v3, days_scan_visits, count),
		sift_resource_id(scope_native_v3, excl_cube_visits, count),
		sift_resource_id(scope_native_v3, excl_year_cube_visits, count),
		sift_resource_id(scope_native_v3, excl_months_visits, count),
		sift_resource_id(scope_pair_probe, route_close_visits, count),
	};
	if (id < lengthof(ids))
		sift_phase_visit(ids[id]);
#else
	(void) id;
#endif
}
static void f2a_route_write_flat(void *arg, const void *bytes, uint64 len) { appendBinaryStringInfo((StringInfo) arg, bytes, (int) len); }
static bool f2a_cow_touched_fallback_cb(const SiftScopePairMap *pm, bool has_mm, int64 lo_m, int64 hi_m, void *arg)
{
	if (pm->probe != NULL && pm->probe->scan_range != NULL) {
		pm->probe->scan_range(pm->probe->arg, has_mm ? lo_m : PG_INT64_MIN, has_mm ? hi_m : PG_INT64_MAX, sift_f2a_cow_add_key_cb, arg);
		return has_mm;
	}
	for (uint32 k = 0; k < pm->nkeys; k++)
		sift_f2a_cow_add_key_cb(arg, 0, sift_spm_key_of(pm, k));
	return false;
}
static uint32 f2a_remap_gidx_checked(const F2aRemapSrc *rs, uint32 g) {
	bool		ok = false;
	uint32		out = sift_rs_f2a_remap_gidx(rs->runs, rs->nruns, g, &ok);
	SIFT_INVARIANT(ok, "scope refresh compact: granule %u out of range", g);
	return out;
}
#define F2A_REMAP(ret, nm, sig, call) static ret nm sig { const F2aRemapSrc *r = a; return r->inner->call; }
F2A_REMAP(void, f2a_remap_head, (void *a, uint32 g, SiftScopeGranHead *h), head(r->inner->arg, f2a_remap_gidx_checked(r, g), h))
F2A_REMAP(void, f2a_remap_cube, (void *a, uint32 g, SiftScopeGranCube *c), cube(r->inner->arg, f2a_remap_gidx_checked(r, g), c))
F2A_REMAP(uint32, f2a_remap_tail, (void *a, uint32 g, uint32 ri, uint32 mx, SiftScopeTail *o), tail_ring(r->inner->arg, f2a_remap_gidx_checked(r, g), ri, mx, o))
F2A_REMAP(void, f2a_remap_rows, (void *a, uint32 g, SiftScopeRows *ro, const SiftScopeDictMap **m), rows(r->inner->arg, f2a_remap_gidx_checked(r, g), ro, m))
F2A_REMAP(uint32, f2a_remap_runs, (void *a, uint32 g, SiftEntHome *o), runs(r->inner->arg, f2a_remap_gidx_checked(r, g), o))
F2A_REMAP(bool, f2a_remap_preagg, (void *a, uint32 bg, uint32 ng, SiftScopePreaggCellFn em, void *c), part_preagg(r->inner->arg, f2a_remap_gidx_checked(r, bg), ng, em, c))
#undef F2A_REMAP
static void f2a_remap_mmask(void *a, const int64 *ms, uint32 n, uint32 first, uint32 ng, bool *keep)
{
	const F2aRemapSrc *r = a;
	for (uint32 pos = 0; pos < ng;) {
		uint32		old_first = 0, chunk = sift_rs_f2a_remap_mmask_step(r->runs, r->nruns, first + pos, ng - pos, &old_first);
		SIFT_INVARIANT(chunk > 0, "scope refresh compact: member_mask granule out of range");
		r->inner->member_mask(r->inner->arg, ms, n, old_first, chunk, keep + pos);
		pos += chunk;
	}
}
static inline const char * sift_scope_bytes_view(const SiftScopeSection *s, uint64 off, uint64 len, char **owned)
{
	sift_scope_bytes_check(s, off, len);
	*owned = NULL;
	if (s->p != NULL)
		return s->p + off;
	*owned = palloc(Max(len, 1));
	sift_scope_bytes_read(s, off, len, *owned);
	return *owned;
}
static inline const SiftScopePartMapEntry * sift_scope_part_at(const SiftScopeMeta *m, uint32 i, SiftScopePartMapEntry *out) {
	sift_scope_index_check(i, m->hdr.nparts);
	if (m->hdr.version == SIFT_SCOPE_META_VER_V3) {
		sift_v3_part_at(m, i, out);
		return out;
	}
	if (m->parts != NULL)
		return &m->parts[i];
	sift_scope_bytes_read(&m->partmap, (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}
#ifdef SIFT_TESTING
static inline Size sift_scope_l0_entry_bytes(bool untimed) { return untimed ? offsetof(SiftScopeL0SliceEntry, time_min) : sizeof(SiftScopeL0SliceEntry); }
#endif
static inline bool sift_pair_iter_next(SiftPairIter *it, SiftPairRun *out) { return it->next(it->arg, out); }
static inline bool sift_v3_key_is_part_local(const SiftScopeMeta *m, uint32 key_ord) {
	return sift_scope_is_native_v3(m) && key_ord < m->hdr.nkeys &&
		(sift_scope_root_at(m, key_ord, &(SiftScopeL2Root) {0})->flags & SIFT_L2_PART_LOCAL) != 0;
}
SiftStatus sift_pg_cube_scope_bytes_read(void *p_0, void *p_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_bytes_read(p_0, u_0, u_1, p_1)); }
SiftStatus sift_pg_cube_scope_bytes_view(void *p_0, void *p_1, void **p_2, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) sift_scope_bytes_view(p_0, u_0, u_1, (char **) p_1)); }
SiftStatus sift_pg_cube_scope_write(void *p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_write(p_0, p_1, u_0)); }
SiftStatus sift_pg_cube_scope_write_pad(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_write_pad(p_0)); }
SiftStatus sift_pg_cube_value(void *p_0, void *p_1, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = ((bool (*) (void *, uint64)) p_0) (p_1, u_0)); }
SiftStatus sift_pg_cube_palloc0(void *p_0, void *p_1, void **p_2, uint64 u_0, uint32 n_0, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const F2aProbeVtable *vt = p_0;
		F2aProbeBox *b = palloc0(sizeof(*b));
		SiftScopePairMap *pm = palloc0(sizeof(*pm));
		b->rs_state = p_1;
		b->probe = (SiftScopePairProbe) {.arg = b, .lower_bound = vt->lower_bound, .member_at = vt->member_at, .key_at = vt->key_at,
			.ordinal_at = vt->ordinal_at, .close = vt->close, .lookup_member = vt->lookup_member, .range_hits = vt->range_hits,
			.write_pck2 = vt->write_pck2, .materialize = vt->materialize, .scan_range = vt->scan_range, .nsingle = vt->nsingle,
			.repeat = vt->repeat, .has_multi = vt->has_multi, .lazy_keys = vt->lazy_keys, .first_multi = vt->first_multi};
		pm->nmembers = n_0;
		pm->nkeys = n_1;
		pm->npairs = u_0;
		pm->probe = &b->probe;
		(*p_2) = pm;
	); }
SiftStatus sift_pg_cube_member_at(void *p_0, void **p_1, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		*(SiftScopeMemberSpan *) (*p_1) = pr->member_at(pr->arg, n_1);
	); }
SiftStatus sift_pg_cube_ordinal_at(void *p_0, uint64 u_0, uint32 *n_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		(*n_2) = pr->ordinal_at(pr->arg, u_0);
	); }
SiftStatus sift_pg_cube_key_at(void *p_0, int64 *i_0, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		(*i_0) = pr->key_at(pr->arg, n_1);
	); }
SiftStatus sift_pg_cube_lower_bound(void *p_0, int64 i_0, uint32 *n_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		(*n_2) = pr->lower_bound(pr->arg, i_0);
	); }
SiftStatus sift_pg_cube_lookup_member(void *p_0, int64 i_0, uint64 *u_0, uint64 *u_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		(*b_0) = pr->lookup_member(pr->arg, i_0, u_0, u_1);
	); }
SiftStatus sift_pg_cube_range_hits(void *p_0, int64 i_0, int64 i_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		(*b_0) = pr->range_hits(pr->arg, i_0, i_1);
	); }
SiftStatus sift_pg_cube_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		pr->close(pr->arg);
	); }
SiftStatus sift_pg_cube_write_pck2(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		if (((*b_0) = (pr != NULL && pr->write_pck2 != NULL)))
			pr->write_pck2(pr->arg, p_1);
	); }
SiftStatus sift_pg_cube_materialize(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		(*p_1) = (pr != NULL && pr->materialize != NULL) ? pr->materialize(pr->arg) : NULL;
	); }
SiftStatus sift_pg_cube_scan_range(void *p_0, void *p_1, int64 i_0, int64 i_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopePairProbe *pr = p_0;
		if (((*b_0) = (pr != NULL && pr->lazy_keys && pr->scan_range != NULL)))
			pr->scan_range(pr->arg, i_0, i_1, sift_f2a_cow_node_ent_cb, p_1);
	); }
SiftStatus sift_pg_cube_scope_index_check(uint32 n_0, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_index_check(n_0, n_1)); }
SiftStatus sift_pg_cube_scope_root_at(void *p_0, void *p_1, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const void *src = (const void *) sift_scope_root_at(p_0, n_1, p_1);
		Size		sz = sizeof(SiftScopeL2Root);
		if (src != p_1)
			memcpy(p_1, src, sz);
	); }
SiftStatus sift_pg_cube_scope_node_at(void *p_0, void *p_1, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const void *src = (const void *) sift_scope_node_at(p_0, n_1, p_1);
		Size		sz = sizeof(SiftScopeL1Node);
		if (src != p_1)
			memcpy(p_1, src, sz);
	); }
SiftStatus sift_pg_cube_scope_part_at(void *p_0, void *p_1, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const void *src = (const void *) sift_scope_part_at(p_0, n_1, p_1);
		Size		sz = sizeof(SiftScopePartMapEntry);
		if (src != p_1)
			memcpy(p_1, src, sz);
	); }
SiftStatus sift_pg_cube_mem_allocset_create(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = sift_mem_allocset_create(p_0, p_1)); }
SiftStatus sift_pg_cube_mem_allocset_exact_create(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = sift_mem_allocset_exact_create(p_0, p_1)); }
SiftStatus sift_pg_cube_slab_context_create(void *p_0, void *p_1, void **p_2, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = SlabContextCreate(p_0, p_1, SIFT_MEM_EXACT_BLOCK, (Size) u_0)); }
SiftStatus sift_pg_cube_opt_dir_read_footer(void *p_0, void *p_1, uint32 n_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_opt_dir_read_footer(p_0, n_1, p_1)); }
SiftStatus sift_pg_cube_opt_stream_verify_ranges(void *p_0, void *p_1, uint64 u_0, uint64 *u_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_opt_stream_verify_ranges(p_0, p_1, u_0, u_1)); }
SiftStatus sift_pg_cube_v3_key_is_part_local(void *p_0, uint32 n_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_v3_key_is_part_local(p_0, n_1)); }
SiftStatus sift_pg_cube_scope_meta_fit(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_meta_fit(p_0, p_1)); }
#define CUBE_IN_CONTEXT(...) SIFT_LEAF_TRY( \
		const SiftScopeGranSource *src = p_0; \
		MemoryContext old = p_2 != NULL ? MemoryContextSwitchTo(p_2) : NULL; \
		__VA_ARGS__ \
		if (old != NULL) \
			MemoryContextSwitchTo(old); \
	)
SiftStatus sift_pg_cube_memory_context_switch_to(void *p_0, void *p_1, void *p_2, uint32 n_1, SiftErrBuf *err) {
	CUBE_IN_CONTEXT(
		src->head(src->arg, n_1, p_1);
	); }
SiftStatus sift_pg_cube_memory_context_switch_to_12_1(void *p_0, void *p_1, void *p_2, uint32 n_1, SiftErrBuf *err) {
	CUBE_IN_CONTEXT(
		src->cube(src->arg, n_1, p_1);
	); }
SiftStatus sift_pg_cube_memory_context_switch_to_12_2(void *p_0, void *p_1, void *p_2, void *p_3, uint32 n_1, SiftErrBuf *err) {
	CUBE_IN_CONTEXT(
		src->rows(src->arg, n_1, p_1, p_3);
	); }
SiftStatus sift_pg_cube_memory_context_switch_to_12_3(void *p_0, void *p_1, void *p_2, uint32 n_1, uint32 *n_2, bool *b_0, SiftErrBuf *err) {
	CUBE_IN_CONTEXT(
		if (((*b_0) = (src != NULL && src->runs != NULL)))
			(*n_2) = src->runs(src->arg, n_1, p_1);
	); }
SiftStatus sift_pg_cube_memory_context_switch_to_12_4(void *p_0, void *p_1, void *p_2, uint32 n_1, uint32 *n_2, uint32 n_3, uint32 n_4, SiftErrBuf *err) {
	CUBE_IN_CONTEXT(
		(*n_2) = src->tail_ring(src->arg, n_1, n_3, n_4, p_1);
	); }
SiftStatus sift_pg_cube_memory_context_switch_to_12_5(void *p_0, void *p_1, void *p_2, void *p_3, uint32 n_1, uint32 n_2, uint32 n_3, bool *b_0, SiftErrBuf *err) {
	CUBE_IN_CONTEXT(
		if (((*b_0) = (src->member_mask != NULL)))
			src->member_mask(src->arg, p_1, n_1, n_2, n_3, p_3);
	); }
SiftStatus sift_pg_cube_memory_context_switch_to_12_6(void *p_0, void *p_2, void *p_3, uint32 n_1, uint32 n_2, bool *b_0, SiftErrBuf *err) {
	CUBE_IN_CONTEXT(
		(*b_0) = src->part_preagg(src->arg, n_1, n_2, sift_f2a_preagg_emit_cell, p_3);
	); }
#undef CUBE_IN_CONTEXT
SiftStatus sift_pg_cube_added_cube(void *p_0, void *p_1, void *p_2, int64 i_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e != NULL && e->added_cube != NULL)
			(*b_0) = e->added_cube(e->arg, i_0, *(const SiftScopeSpan *) p_1, p_2);
	); }
SiftStatus sift_pg_cube_dead_count(void *p_0, void *p_1, uint32 n_1, uint32 *n_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e != NULL && e->dead_count != NULL)
			(*n_2) = e->dead_count(e->arg, n_1, p_1);
	); }
SiftStatus sift_pg_cube_granule_rows(void *p_0, void *p_1, void *p_2, void *p_3, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		e->granule_rows(e->arg, n_1, p_1, p_2, p_3);
	); }
SiftStatus sift_pg_cube_members_cubes(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e->members_cubes != NULL)
			e->members_cubes(e->arg, p_1, n_1, *(const SiftScopeSpan *) p_2, p_3, p_4);
		else for (uint32 i = 0; i < n_1; i++)
				((bool *) p_4)[i] = e->member_cube(e->arg, ((const int64 *) p_1)[i], *(const SiftScopeSpan *) p_2, &((SiftScopeCubeAcc *) p_3)[i]);
	); }
SiftStatus sift_pg_cube_old_owns(void *p_0, int64 i_0, int64 i_1, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e != NULL && e->old_owns != NULL)
			(*b_0) = e->old_owns(e->arg, i_0, i_1, b_1);
	); }
SiftStatus sift_pg_cube_owns(void *p_0, int64 i_0, int64 i_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		(*b_0) = e->owns(e->arg, i_0, i_1);
	); }
SiftStatus sift_pg_cube_part_dirty(void *p_0, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e != NULL && e->part_dirty != NULL)
			(*b_0) = e->part_dirty(e->arg, u_0);
	); }
SiftStatus sift_pg_cube_strides(void *p_0, void *p_1, uint32 n_1, uint32 *n_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e != NULL && e->strides != NULL)
			(*n_2) = e->strides(e->arg, n_1, p_1);
	); }
SiftStatus sift_pg_cube_live(void *p_0, uint32 n_1, uint32 n_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		(*b_0) = (e == NULL || e->live == NULL) ? true : e->live(e->arg, n_1, n_2);
	); }
SiftStatus sift_pg_cube_ring_zone(void *p_0, int64 *i_0, int64 *i_1, uint32 n_1, uint32 n_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e != NULL && e->ring_zone != NULL)
			(*b_0) = e->ring_zone(e->arg, n_1, n_2, i_0, i_1);
	); }
SiftStatus sift_pg_cube_scan_ring(void *p_0, void *p_1, int64 i_0, int64 i_1, int64 i_2, uint32 n_1, uint32 n_2, uint32 *n_3, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e != NULL && e->scan_ring != NULL)
			(*n_3) = e->scan_ring(e->arg, n_1, n_2, b_0, i_0, i_1, i_2, p_1);
	); }
SiftStatus sift_pg_cube_scan_stride(void *p_0, void *p_1, int64 i_0, uint32 n_1, uint32 n_2, uint32 *n_3, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e != NULL && e->scan_stride != NULL)
			(*n_3) = e->scan_stride(e->arg, n_1, n_2, b_0, i_0, p_1);
	); }
SiftStatus sift_pg_cube_dead_rows(void *p_0, void *p_1, void *p_2, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		e->dead_rows(e->arg, n_1, p_1, p_2);
	); }
SiftStatus sift_pg_cube_granule_cube(void *p_0, void *p_1, void *p_2, int64 i_0, uint32 n_1, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (((*b_1) = (e != NULL && e->granule_cube != NULL)))
			(*b_0) = e->granule_cube(e->arg, n_1, (int32) i_0, p_1, p_2);
	); }
SiftStatus sift_pg_cube_gone_cube(void *p_0, void *p_1, int64 i_0, int64 i_1, uint32 *n_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		(*n_2) = (e != NULL && e->gone_cube != NULL) ? (uint32) e->gone_cube(e->arg, i_0, (int32) i_1, p_1) : (uint32) SIFT_GONE_MANY;
	); }
SiftStatus sift_pg_cube_any_dirty(void *p_0, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		(*b_0) = ((*b_1) = (e != NULL && e->any_dirty != NULL)) ? e->any_dirty(e->arg) : true;
	); }
SiftStatus sift_pg_cube_added_months(void *p_0, void *p_1, int64 i_0, uint32 *n_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftScopeEntity *e = p_0;
		if (e != NULL && e->added_months != NULL)
			(*n_2) = e->added_months(e->arg, i_0, p_1);
	); }
SiftStatus sift_pg_cube_scope_spill_append(void *p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_spill_append(p_0, p_1, u_0)); }
SiftStatus sift_pg_cube_scope_spill_read(void *p_0, void *p_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_spill_read(p_0, u_0, u_1, p_1)); }
SiftStatus sift_pg_cube_scope_spill_seek(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_spill_seek(p_0, u_0)); }
SiftStatus sift_pg_cube_scope_spill_seal(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_spill_seal(p_0)); }
SiftStatus sift_pg_cube_scope_spill_window(void *p_0, void *p_1, void *p_2, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopeSpill *dst = p_0, *src = p_1;
		uint32		blk = src->blk, i = sift_scope_spill_window(src, n_1), span = spill_encoded_size(src, i, n_1, blk);
		sift_scope_spill_seek(src, src->blk_off[i]);
		spill_read_encoded(src, src->blk_off[i], p_2, span);
		spill_write(dst, p_2, span);
		sift_scope_spill_index(dst, span, src->blk_lz4[i]);
		dst->raw_len += blk;
	); }
SiftStatus sift_pg_cube_scope_spill_read_block(void *p_0, void *p_1, void *p_2, void *p_3, uint32 n_1, uint32 n_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_spill_read_block(p_0, n_1, n_2, p_1, p_2, p_3)); }
SiftStatus sift_pg_cube_read(void *p_0, void *p_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftScopeSection *) p_0)->read(((const SiftScopeSection *) p_0)->arg, u_0, u_1, p_1)); }
SiftStatus sift_pg_cube_nblks(void *p_0, void **p_1, uint64 *u_0, uint32 *n_1, uint32 *n_2, uint32 *n_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftScopeSpill *s = p_0;
		(*n_1) = s->nblks;
		(*n_2) = s->blk;
		(*n_3) = s->wlen;
		(*u_0) = s->raw_len;
		(*p_1) = s->wbuf;
	); }
SiftStatus sift_pg_cube_value_15_0(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((void (*) (void *)) p_0) (p_1)); }
SiftStatus sift_pg_cube_fn(void *p_0, int64 i_0, int64 i_1, uint64 u_0, uint32 n_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = ((const SiftDsetGone *) p_0)->fn(((const SiftDsetGone *) p_0)->arg, n_1, i_0, (int32) i_1, u_0)); }
SiftStatus sift_pg_cube_sift_scope_gran_ref(void *p_0, void *p_1, void *p_2, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(*(SiftScopeGranRef *) (*p_3) = ((SiftJoinRefFn) p_0) (p_1, *(const SiftScopeGranRef *) p_2)); }
SiftStatus sift_pg_cube_sift_mpost_hit_cb(void *p_0, void *p_1, int64 i_0, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftMpostHitCb) p_0) (p_1, i_0, n_1)); }
SiftStatus sift_pg_cube_sift_pair_diff_cb(void *p_0, void *p_1, int64 i_0, int64 i_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftPairDiffCb) p_0) (p_1, i_0, i_1, u_0, u_1)); }
SiftStatus sift_pg_cube_value_15_5(void *p_0, void *p_1, int64 i_0, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((void (*) (void *, int64, int64)) p_0) (p_1, i_0, i_1)); }
SiftStatus sift_pg_cube_sift_f2_gate(SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_EM)); }
SiftStatus sift_pg_cube_colz_require(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_colz_require(SIFT_CC_ALG_LZ4, p_0)); }
SiftStatus sift_pg_cube_sift_scope_merge_keys_fn(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftScopeMergeKeysFn) p_0) (p_1, p_2, b_0, p_3, p_4, p_5)); }
SiftStatus sift_pg_cube_sift_scope_merge_months_fn(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftScopeMergeMonthsFn) p_0) (p_1, p_2)); }
SiftStatus sift_pg_cube_range_done(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftScopeMergeJob *) p_0)->range_done()); }
SiftStatus sift_pg_cube_await_ranges(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftScopeMergeJob *) p_0)->await_ranges(p_0, ((const SiftScopeMergeJob *) p_0)->range_arg)); }
SiftStatus sift_pg_cube_borrow(void *p_0, void *p_1, uint64 u_0, uint64 u_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = ((SiftScopeWrite *) p_0)->borrow(((SiftScopeWrite *) p_0)->arg, p_1, u_0, u_1)); }
SiftStatus sift_pg_cube_write(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftScopePartSource *) p_0)->write(((const SiftScopePartSource *) p_0)->arg, p_1)); }
SiftStatus sift_pg_cube_write_owners(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftScopePartSource *) p_0)->write_owners(((const SiftScopePartSource *) p_0)->arg, p_1)); }
SiftStatus sift_pg_cube_rebuild_cost(void *p_0, void *p_1, uint64 u_0, uint64 u_1, uint32 n_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = ((const SiftScopeBuildSpec *) p_0)->rebuild_cost != NULL &&
						   ((const SiftScopeBuildSpec *) p_0)
							   ->rebuild_cost(((const SiftScopeBuildSpec *) p_0)->rebuild_arg, p_1, n_1, u_0, u_1));
}
SiftStatus sift_pg_cube_scope_par_merge_stitch_hook(void *p_0, uint32 n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		if (sift_scope_par_merge_stitch_hook != NULL)
					sift_scope_par_merge_stitch_hook(n_1, p_0);
#endif
	); }
SiftStatus sift_pg_cube_scope_map_meas_read(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_scope_map_meas_read(p_0, p_1)); }
SiftStatus sift_pg_cube_scope_base_bins_read(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_scope_base_bins_read(p_0, p_1, p_2)); }
SiftStatus sift_pg_cube_scope_list_meas_read(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_scope_list_meas_read(p_0, p_1)); }
SiftStatus sift_pg_cube_scope_map_meas_write(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (((*b_0) = (((const SiftScopeMapMeasures *) p_1)->n > 0)))
			sift_scope_map_meas_write(p_0, p_1);
	); }
SiftStatus sift_pg_cube_mm_any(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (((*b_0) = sift_mm_any(((const SiftScopeBaseBins *) p_1)->bin_meas)))
			sift_scope_base_bins_write(p_0, p_1);
	); }
SiftStatus sift_pg_cube_scope_list_meas_write(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (((*b_0) = (((const SiftScopeListMeasures *) p_1)->n > 0)))
			sift_scope_list_meas_write(p_0, p_1);
	); }
SiftStatus sift_pg_cube_opt_writers_emit_v2(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_opt_writers_emit_v2(p_0, p_1, p_2, p_3)); }
SiftStatus sift_pg_cube_slc_merge(void *p_0, void *p_1, uint32 n_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_slc_merge(p_0, n_1, p_1)); }
SiftStatus sift_pg_cube_pair_iter_next(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_pair_iter_next(p_0, p_1)); }
SiftStatus sift_pg_cube_pair_iter_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_pair_iter_close(p_0)); }
SiftStatus sift_pg_cube_pck2_walk_touched(void *p_0, void *p_1, void *p_2, uint32 n_1, uint32 n_2, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_pck2_walk_touched(p_0, p_1, n_1, n_2,
								   b_0 ? sift_rs_f2a_refresh_touched_member : sift_f2a_cow_touched_member_cb,
								   b_0 ? sift_rs_f2a_refresh_touched_fallback : f2a_cow_touched_fallback_cb, p_2);
	); }
SiftStatus sift_pg_cube_handoff_finish(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(*(SiftHandoffLen *) (*p_1) = sift_handoff_finish(p_0)); }
SiftStatus sift_pg_cube_handoff_reader_open(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_handoff_reader_open(p_0, p_1, *(const SiftHandoffLen *) p_4, p_2, p_3)); }
SiftStatus sift_pg_cube_handoff_read(void *p_0, void *p_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_handoff_read(p_0, u_0, u_1, p_1)); }
SiftStatus sift_pg_cube_buf_file_delete_file_set(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(BufFileDeleteFileSet(&((SharedFileSet *) p_0)->fs, p_1, true)); }
SiftStatus sift_pg_cube_api_check_desc(void *p_0, void *p_1, void **p_2, void **p_3, uint32 *n_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		static const Oid stypes[12] = {INT2OID, TEXTOID, INT8OID, INT8OID, INT8OID, INT4OID, INT4OID, INT4OID, INT4OID, INT8OID, INT4OID, BOOLOID};
		static const Oid ztypes[5] = {INT2OID, INT8OID, INT8OID, INT8OID, INT8OID};
		FunctionCallInfo fcinfo = p_0;
		ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
		SiftApiRel *r = p_1;
		InitMaterializedSRF(fcinfo, 0);
		sift_api_check_desc(rsi->setDesc, b_0 ? ztypes : stypes, b_0 ? 5 : 12, b_0 ? 5 : 12);
		*r = sift_api_open(PG_GETARG_OID(0), AccessShareLock);
		if (r->am == SIFT_API_BM25)
			ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is a sift index, which has no scopes", RelationGetRelationName(r->rel))));
		(*n_1) = (r->am == SIFT_API_SCOPE && r->peek.major == SIFT_FORMAT2_MAJOR) ? 1 : (!sift_api_am_is_derived(r->am) && r->peek.major == SIFT_FORMAT2_MAJOR) ? 2 : 0;
		(*p_2) = rsi;
		(*p_3) = r->rel;
	); }
SiftStatus sift_pg_cube_rel_must_exist(void *p_0, void *p_1, void **p_2, void **p_3, void *p_4, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftApiRel *r = p_0;
		Relation	heap = table_open(sift_rel_must_exist(IndexGetRelation(RelationGetRelid(r->rel), false)), NoLock);
		SiftDerivedBase *base = p_1;
		*base = sift_derived_bind(heap, r->rel);
		(*p_2) = heap;
		(*p_3) = base->rel;
		if (base->rel != NULL) {
			sift_horizon_vacuum_read_begin(r->rel);
			(*b_0) = sift_scope_am_ref(&(SiftScopeStorage) {.base = base->rel, .summaries = r->rel}, p_4);
		}
	); }
SiftStatus sift_pg_cube_col_meta_read(void *p_0, void **p_1, uint32 *n_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftColMetaPageData meta = sift_col_meta_read(((SiftApiRel *) p_0)->rel);
		int			nref = 0;
		(*p_1) = sift_manifest_read_scopes(((SiftApiRel *) p_0)->rel, &meta, &nref);
		(*n_1) = (uint32) nref;
	); }
SiftStatus sift_pg_cube_part_open(void *p_0, void *p_1, void *p_2, uint64 *u_0, uint64 *u_1, uint64 *u_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	rel = p_0;
		const SiftManifestScopeRef *ref = p_1;
		SiftPart   *part = sift_part_open(rel, ref->header_blk, ref->meta_gen, 0);
		SiftScopeMeta *m = p_2;
		if (!sift_f2_scope_open_part(rel, part, m, SIFT_SMETA_OPEN_LAZY_TOPK))
			SIFT_DAMAGE_INDEX(rel, errmsg("the summary of scope %u of \"%s\" is not readable", ref->scope_ord, RelationGetRelationName(rel)));
		(*u_0) = part->hdr.stream_bytes;
		if (m->chunk_reader != NULL) {
			const ScopeChunkReader *pk = m->chunk_reader;
			(*u_1) = pk->monthmap.blob_len;
			(*u_2) = pk->em_len;
			(*b_0) = pk->cow == NULL && m->monthmap.len > 0;
			(*u_0) = pk->cow != NULL ? pk->cow->len : (pk->nextents > 0 ? pk->sec->len : (*u_0));
			for (uint32 i = 0; i < pk->nextents; i++)
				(*u_0) += pk->extents[i].len;
		}
	); }
SiftStatus sift_pg_cube_scope_specs(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int64 i_0, uint64 u_0, uint64 u_1, uint64 u_2, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ReturnSetInfo *rsi = p_0;
		Relation rel = p_1, base = p_2;
		const SiftManifestScopeRef *ref = p_3;
		SiftScopeMeta *m = p_4; if (b_0) tuplestore_putvalues(
			rsi->setResult, rsi->setDesc,
			(Datum[]){Int16GetDatum(ref->scope_ord), Int64GetDatum(m->monthmap.len), Int64GetDatum(u_1),
					  Int64GetDatum(m->entity_month.len), Int64GetDatum(u_2)},
			(bool[]){false, false, b_1, false, false});
		else {
			SiftScopeSpecs *specs = sift_scope_specs(rel);
			bool		no_name = specs == NULL || ref->scope_ord >= specs->n;
			bool		no_cur = base != NULL ? !sift_scope_am_current(base, rel, m) : !sift_f2_scope_current(rel, ref->scope_ord);
			tuplestore_putvalues(
				rsi->setResult, rsi->setDesc,
				(Datum[]){Int16GetDatum((int16) ref->scope_ord),
						  no_name ? 0 : CStringGetTextDatum(specs->s[ref->scope_ord]->key_name),
						  Int64GetDatum((int64) ref->header_blk), Int64GetDatum((int64) ref->meta_gen),
						  Int64GetDatum((int64) m->hdr.nkeys), Int32GetDatum((int32) m->hdr.nl0_slices),
						  Int32GetDatum((int32) m->hdr.nl1_nodes), Int32GetDatum((int32) m->hdr.nkeys),
						  Int32GetDatum((int32) i_0), Int64GetDatum((int64) u_0), Int32GetDatum(0),
						  BoolGetDatum((m->hdr.flags & SIFT_SMETA_CLUSTERED) != 0)},
				(bool[]){false, no_name, false, false, false, false, false, false, false, false, no_cur, false});
		} sift_scope_meta_close(m);
	); }
SiftStatus sift_pg_cube_horizon_vacuum_read_end(void *p_0, void *p_1, void *p_2, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (b_0)
			sift_horizon_vacuum_read_end(((SiftApiRel *) p_0)->rel);
		if (p_1 != NULL) {
			sift_derived_base_close(p_1, p_2);
			table_close(p_2, NoLock);
		}
		sift_api_close(p_0, AccessShareLock);
	); }
void sift_pg_cube_read_f2a_phase_visit(uint32 n_0) { f2a_phase_visit(n_0); }
void sift_pg_cube_read_quiet(void *p_0, int64 *i_0, uint32 *n_0, uint32 *n_1, bool *b_0, bool *b_1, bool *b_2, bool b_3) {
	SiftScopePairProbe *pr = p_0;
			if (b_3) {
#ifdef SIFT_TESTING
				if (pr != NULL && !pr->quiet)
					pr->lookups++;
#endif
			} else {
				(*n_0) = pr->nsingle;
				(*b_0) = pr->repeat;
				(*b_1) = pr->has_multi;
				(*b_2) = pr->lazy_keys;
				(*i_0) = pr->first_multi;
				(*n_1) = (pr->lower_bound != NULL ? 1U : 0U) | (pr->lookup_member != NULL ? 2U : 0U) | (pr->range_hits != NULL ? 4U : 0U);
			}
}
void sift_pg_cube_read_hdr(void *p_0, void **p_1, uint32 *n_1) {
	const SiftScopeMeta *m = p_0;
	(*n_1) = m != NULL ? m->hdr.flags : 0;
	(*p_1) = m != NULL ? (void *) m->map_meas.slot_cut : NULL;
}
void sift_pg_cube_read_meta_excl_covered(void *p_0, bool *b_0) { (*b_0) = p_0 != NULL && ((const SiftScopeEntity *) p_0)->meta_excl_covered; }
void sift_pg_cube_read_debug(void *p_0) {
#ifdef SIFT_TESTING
	elog(DEBUG1, "%s", (const char *) p_0);
#endif
}
void sift_pg_cube_read_pool_usage(void *p_0, int64 *i_0, uint64 *u_0) {
#ifdef SIFT_TESTING
	const SiftScopePool *p = p_0;
	(*u_0) = sizeof(*p) + GetMemoryChunkSpace(p->bytes.data) + GetMemoryChunkSpace(p->spill.file);
	(*i_0) = MyProcPid;
#endif
}
void sift_pg_cube_read_emit_usage(void *p_0, int64 *i_0, uint64 *u_0, uint64 *u_1, uint64 *u_2, bool *b_0, bool *b_1) {
#ifdef SIFT_TESTING
	const SiftEmit *em = p_0;
	const SiftScopeSection *sec = &em->l0_entries_sec;
	bool		spilled = sec->read == sift_scpool_read, merged = sec->p == NULL && !spilled;
	(*u_0) = 64 * sizeof(SiftScopeL0SliceEntry) + (merged ? 0 : sizeof(SiftScopePool) + GetMemoryChunkSpace(spilled ? (void *) ((const SiftScopePool *) sec->arg)->spill.file : (void *) sec->p));
	(*u_1) = merged ? 0 : sec->len;
	(*u_2) = sift_scope_l0_entry_bytes(em->l0_entries_untimed);
	(*b_0) = spilled;
	(*b_1) = merged;
	(*i_0) = MyProcPid;
#endif
}
void sift_pg_cube_read_sparse_drop(void) {
#ifdef SIFT_TESTING
	sift_f2_scope_proj_em_stats.em_sparse_drops++;
#endif
}
void sift_pg_cube_read_slot_hit(void) {
#ifdef SIFT_TESTING
	sift_em_test_note_slot_cache_hit();
#endif
}
void sift_pg_cube_read_fanout_folds(uint64 u_0) {
#ifdef SIFT_TESTING
	sift_f2_scope_opt_stats.fanout_folds += u_0;
#endif
}
void sift_pg_cube_read_membership_spills(uint64 u_0) {
#ifdef SIFT_TESTING
	sift_f2_scope_opt_stats.membership_spills += u_0;
#endif
}
void sift_pg_cube_read_internal_rebuild(void *p_0, void *p_1) {
#ifdef SIFT_TESTING
	sift_scope_internal_rebuild(p_0, p_1);
#endif
}
void sift_pg_cube_read_posting_stats(void *p_0, uint64 u_0, uint64 u_1, uint64 u_2, uint64 u_3) {
#ifdef SIFT_TESTING
	if (p_0 != NULL) {
		SiftScopeBuildStats *st = p_0;
		st->exact_posting_hit_granules += u_0;
		st->granules_after_part_expand += u_1;
		st->granules_after_key_expand += u_2;
		st->em_repair_rows += u_3;
	}
#endif
}
void sift_pg_cube_read_before_evict(void *p_0, uint64 u_0) {
#ifdef SIFT_TESTING
	if (p_0 != NULL)
		((SiftScopeBuildStats *) p_0)->before_evict = Max(((SiftScopeBuildStats *) p_0)->before_evict, (Size) u_0);
#endif
}
void sift_pg_cube_read_rebuild_reason(void *p_0, void *p_1) {
#ifdef SIFT_TESTING
	if (p_0 != NULL)
		((SiftScopeBuildStats *) p_0)->internal_rebuild_reason = p_1;
#endif
}
void sift_pg_cube_read_scope_spill_init_blk(void *p_0, void *p_1, void *p_2, uint32 n_1, uint32 n_2) { sift_scope_spill_init_blk(p_0, NULL, p_1, p_2, n_1, n_2); }
void sift_pg_cube_read_scope_spill_free(void *p_0) { sift_scope_spill_free(p_0); }
void sift_pg_cube_read_fn(void *p_0, void *p_1) {
	SiftScopePool *p = p_0;
	void		(*fn) (BufFile *volatile *) = p_1 != NULL ? (void (*)(BufFile *volatile *)) p_1 : sift_buffile_close_unwind;
	fn(&p->spill.file);
	fn(&p->spill.offsets);
	fn(&p->spill.flags);
}
void sift_pg_cube_read_limit_or(uint64 *u_0) { (*u_0) = (uint64) sift_limit_or(scope_em_budget, Max((Size) (*u_0), SIFT_EM_MIN_BUDGET)); }
void sift_pg_cube_read_limit(uint64 *u_0) { (*u_0) = (uint64) sift_limit(scope_pool_inline, SIFT_SCOPE_POOL_INLINE); }
void sift_pg_cube_read_scope_inline_pool_cap(uint64 *u_0) {
	(*u_0) = temp_file_limit == 0 ? (uint64) SIFT_MEM_POOL_MAX_INLINE
			: Min(sift_scope_inline_pool_cap((uint64) sift_mem_pool_cap(sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, 1, 1), 8)), (uint64) SIFT_EMIT_STREAM_POOL_CAP);
}
void sift_pg_cube_read_mem_par_budget(uint64 u_0, uint64 u_1, uint64 *u_2, uint64 *u_3, uint32 n_1, uint32 n_2) {
	Size		pb = u_0 > 0 ? (Size) u_0 : sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, (int) Max(n_1, 1U), 1);
	(*u_2) = (uint64) pb;
	(*u_3) = u_1 != 0 ? u_1 : sift_scope_inline_pool_cap((uint64) sift_mem_pool_cap(pb, (int) n_2));
}
void sift_pg_cube_read_memory_context_get_parent(void *p_0, void **p_1) { (*p_1) = MemoryContextGetParent(p_0); }
void sift_pg_cube_read_lengthof(void **p_0, uint32 n_0) {
	static const void *const cbs[] = {
		(const void *) f2a_route_write_flat, (const void *) sift_scpool_write_cb, (const void *) sift_scope_write_flat,
		(const void *) sift_buffile_close_unwind, (const void *) sift_handoff_write, (const void *) sift_handoff_read,
		(const void *) f2a_remap_head, (const void *) f2a_remap_cube, (const void *) f2a_remap_tail,
		(const void *) f2a_remap_rows, (const void *) f2a_remap_runs, (const void *) f2a_remap_mmask, (const void *) f2a_remap_preagg,
	};
	(*p_0) = n_0 < lengthof(cbs) ? (void *) cbs[n_0] : NULL;
}
void sift_pg_cube_read_buffile_close_unwind(void *p_0) { sift_buffile_close_unwind((BufFile *volatile *) p_0); }
PG_FUNCTION_INFO_V1(sift_scope_stats);
PG_FUNCTION_INFO_V1(sift_scope_section_sizes);
Datum sift_scope_stats(PG_FUNCTION_ARGS)
{
	SIFT_RS_CALL(NULL, sift_rs_f2a_scope_inspect(fcinfo, false, &_sift_eb));
	return (Datum) 0;
}
Datum sift_scope_section_sizes(PG_FUNCTION_ARGS)
{
	SIFT_RS_CALL(NULL, sift_rs_f2a_scope_inspect(fcinfo, true, &_sift_eb));
	return (Datum) 0;
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_scope_summary);
Datum sift_test_scope_summary(PG_FUNCTION_ARGS) {
	char	   *name = text_to_cstring(PG_GETARG_TEXT_PP(0)), *out_ptr = NULL;
	uint32_t	out_len = 0;
	SIFT_RS_CALL(NULL, sift_rs_f2a_test_scope_summary(name, PG_GETARG_INT64(1), &out_ptr, &out_len, &_sift_eb));
	PG_RETURN_TEXT_P(cstring_to_text_with_len(out_ptr, (int) out_len));
}
#endif
