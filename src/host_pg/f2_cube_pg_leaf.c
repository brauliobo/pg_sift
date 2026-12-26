/*
 * host_pg/f2_cube_pg_leaf.c - Ultra-thin flat SIFT_HOST_TRY PG C-API leaf
 * dispatcher, phase-visit table, and SQL trampolines for F2 scope cubes
 * (`sift-ffi::f2a_cube_ffi`).
 */
#include "host_pg/ffi_pg.h"
#include "access/table.h"
#include "funcapi.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/ent_month_int.h"
#include "col/f2/cube/list_cube.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/probe.h"
#include "col/f2/derived/derived.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/handoff.h"
#include "col/f2/scope/spill_impl.h"
#include "core/catname.h"
#include "core/f2/gate.h"
#include "core/horizon.h"
#include "core/sql/api.h"
typedef struct SiftF2aPgArgs
{
	void	   *p[8];
	uint64		u[6];
	int64		i[4];
	uint32		n[6];
	bool		b[4];
} SiftF2aPgArgs;
typedef struct F2aProbeVtable
{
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
typedef struct F2aProbeBox
{
	void	   *rs_state;
	SiftScopePairProbe probe;
} F2aProbeBox;
typedef struct F2aRemapRun
{
	uint32		new_base, old_base, ng;
} F2aRemapRun;
typedef struct F2aRemapSrc
{
	const SiftScopeGranSource *inner;
	const F2aRemapRun *runs;
	uint32		nruns;
} F2aRemapSrc;
extern void sift_f2a_preagg_emit_cell(void *vctx, const SiftScopePreaggCell *cell);
extern void sift_f2a_cow_touched_member_cb(const SiftScopePairMap *pm, int64 m, void *arg);
extern void sift_f2a_cow_add_key_cb(void *ctx, int64 member, int64 key);
extern void sift_f2a_cow_node_ent_cb(void *ctx, int64 member, int64 key);
extern void sift_rs_f2a_refresh_touched_member(const SiftScopePairMap *pm, int64 m, void *arg);
extern bool sift_rs_f2a_refresh_touched_fallback(const SiftScopePairMap *pm, bool has_mm, int64 lo_m, int64 hi_m, void *arg);
extern uint32 sift_rs_f2a_remap_gidx(const F2aRemapRun *runs, uint32 nruns, uint32 gidx, bool *ok);
extern uint32 sift_rs_f2a_remap_mmask_step(const F2aRemapRun *runs, uint32 nruns, uint32 abs_pos, uint32 rem, uint32 *old_first);
extern SiftStatus sift_rs_f2a_scope_inspect(void *fcinfo, bool section_sizes, SiftErrBuf *err);
#ifdef SIFT_TESTING
extern SiftStatus sift_rs_f2a_test_scope_summary(const char *name, int64_t seed, char **out_ptr, uint32_t *out_len, SiftErrBuf *err);
extern void (*sift_scope_par_merge_stitch_hook) (uint32 shard_idx, const struct SiftEmitStreamStitch *info);
void		(*sift_scope_par_merge_stitch_hook) (uint32 shard_idx, const struct SiftEmitStreamStitch *info) = NULL;
#endif

SiftStatus	sift_f2a_pg_op(uint32 op, SiftF2aPgArgs *a, SiftErrBuf *err);
void		sift_f2a_pg_query(uint32 op, SiftF2aPgArgs *a);
static void
f2a_phase_visit(uint32_t id)
{
#ifdef SIFT_TESTING
	static const SiftResourceId ids[] = {
		sift_resource_id(scope_build_windows, sbld_unspill_visits, count), sift_resource_id(scope_build_windows, fold_key_visits, count), sift_resource_id(scope_build_windows, emit_key_nodes_coalesced_pool_visits, count), sift_resource_id(scope_build_windows, build_end_emit_visits, count), sift_resource_id(scope_build_merge, build_end_emit_visits, count), sift_resource_id(scope_refresh_part_local, add_part_owned_visits, count), sift_resource_id(scope_cube_cut, member_rows_visits, count), sift_resource_id(scope_cube_cut, granule_cut_visits, count), sift_resource_id(scope_build_windows, homes_keep_part_visits, count), sift_resource_id(scope_build_windows, remap_arrival_visits, count), sift_resource_id(scope_build_windows, save_time_visits, count), sift_resource_id(scope_build_windows, merge_time_visits, count),
		sift_resource_id(scope_build_windows, sbld_key_reset_cb_visits, count), sift_resource_id(scope_refresh_absorb, note_owners_visits, count), sift_resource_id(scope_refresh_absorb, note_edited_visits, count), sift_resource_id(scope_refresh_absorb, scope_member_lower_visits, count), sift_resource_id(scope_refresh_absorb, scope_held_granules_visits, count), sift_resource_id(scope_refresh_absorb, take_key_visits, count), sift_resource_id(scope_refresh_absorb, noted_dirty_visits, count), sift_resource_id(scope_refresh_absorb, scope_dirty_rows_visits, count), sift_resource_id(scope_refresh_absorb, add_leaves_visits, count), sift_resource_id(scope_build_members, em_hll_union_visits, count), sift_resource_id(scope_build_members, em_spill_visits, count), sift_resource_id(scope_build_members, em_finish_visits, count),
		sift_resource_id(scope_build_members, em_split_visits, count), sift_resource_id(scope_build_members, em_stitch_visits, count), sift_resource_id(scope_cube_pack, scope_write_months_visits, count), sift_resource_id(scope_build_flat, scope_write_flat_visits, count), sift_resource_id(scope_build_merge, emit_parts_visits, count), sift_resource_id(scope_native_v3, join_key_stream_visits, count), sift_resource_id(scope_native_v3, bloom_popcount_visits, count), sift_resource_id(scope_cube_pack, l1_encode_full_visits, count), sift_resource_id(scope_native_v3, excl_ensure_visits, count), sift_resource_id(scope_native_v3, excl_merge_key_visits, count), sift_resource_id(scope_native_v3, join_merge_l2_visits, count), sift_resource_id(scope_refresh_part_local, refresh_kept_load_visits, count),
		sift_resource_id(scope_cube_cut, member_write_visits, count), sift_resource_id(scope_cube_cut, sbld_member_put_visits, count), sift_resource_id(scope_cube_cut, member_head_visits, count), sift_resource_id(scope_cube_cut, member_merge_visits, count), sift_resource_id(scope_cube_cut, sbld_member_sort_visits, count), sift_resource_id(scope_cube_cut, sbld_member_next_visits, count), sift_resource_id(scope_build_merge, merge_entries_visits, count), sift_resource_id(scope_build_merge, merge_slices_visits, count), sift_resource_id(scope_merge_keys, sec_win_read_visits, count), sift_resource_id(scope_merge_keys, win_l1_read_visits, count), sift_resource_id(scope_merge_keys, win_excl_read_visits, count), sift_resource_id(scope_merge_keys, merge_key_range_visits, count),
		sift_resource_id(scope_build_merge, merge_with_pools_visits, count), sift_resource_id(scope_build_members, merge_members_visits, count), sift_resource_id(scope_build_members, stitch_members_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_note_coarse_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_note_granule_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_build_layout_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_local_to_global_visits, count), sift_resource_id(scope_pair_ckpt_v2, find_coarse_visits, count), sift_resource_id(scope_pair_ckpt_v2, encode_member_grans_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_finish_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_mw_push_block_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_collect_pids_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, decode_member_grans_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_check_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_lookup_in_part_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_lookup_parts_visits, count), sift_resource_id(scope_pair_ckpt_v2, mw_copy_part_verbatim_visits, count), sift_resource_id(scope_pair_ckpt_v2, decode_part_to_acc_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_merge_sources_visits, count), sift_resource_id(scope_pair_ckpt_v2, decode_meta_part_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_refresh_merge_visits, count), sift_resource_id(scope_pair_probe, scope_member_pairmap_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_check_visits, count), sift_resource_id(scope_pair_ckpt_v2, stage_flush_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pck2_write_iter_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_find_block_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_lookup_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_fetch_block_bytes_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_iter_next_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_iter_close_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_iter_open_visits, count), sift_resource_id(scope_pair_ckpt_v2, spm_iter_next_visits, count), sift_resource_id(scope_pair_ckpt_v2, spm_iter_close_visits, count), sift_resource_id(scope_pair_ckpt_v2, spm_iter_open_visits, count), sift_resource_id(scope_pair_ckpt_v2, route_iter_next_visits, count), sift_resource_id(scope_pair_ckpt_v2, ent_route_iter_open_visits, count),
		sift_resource_id(scope_pair_ckpt_v2, pair_iter_diff_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_decode_block_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_probe_lower_bound_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_probe_member_at_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_probe_ordinal_at_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_probe_key_at_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_probe_close_visits, count), sift_resource_id(scope_pair_ckpt_v2, pck2_pairmap_visits, count), sift_resource_id(scope_refresh_part_local, part_id_in_visits, count), sift_resource_id(scope_refresh_part_local, granule_part_id_visits, count), sift_resource_id(scope_refresh_part_local, u64_in_sorted_visits, count), sift_resource_id(scope_refresh_part_local, u64_sort_dedup_visits, count),
		sift_resource_id(scope_refresh_part_local, pcw_init_budget_visits, count), sift_resource_id(scope_refresh_part_local, pcw_push_entry_visits, count), sift_resource_id(scope_refresh_part_local, pcw_copy_key_filtered_visits, count), sift_resource_id(scope_refresh_part_local, pcw_merge_group_visits, count), sift_resource_id(scope_refresh_part_local, pcw_finish_visits, count), sift_resource_id(scope_refresh_part_local, sbld_pcontrib_fold_key_visits, count), sift_resource_id(scope_refresh_part_local, sbld_pcontrib_prepare_visits, count), sift_resource_id(scope_refresh_part_local, pcontrib_merge_sources_visits, count), sift_resource_id(scope_refresh_part_local, refresh_all_parts_dirty_visits, count), sift_resource_id(scope_refresh_part_local, plan_drops_part_local_visits, count), sift_resource_id(scope_refresh_part_local, pcontrib_load_cold_visits, count), sift_resource_id(scope_build_merge, scpool_init_entries_visits, count),
		sift_resource_id(scope_build_merge, pool_write_visits, count), sift_resource_id(scope_build_merge, scpool_copy_blocks_visits, count), sift_resource_id(scope_build_merge, pool_read_owned_visits, count), sift_resource_id(scope_build_windows, sort_batch_visits, count), sift_resource_id(scope_build_windows, sort_grow_visits, count), sift_resource_id(scope_build_windows, scsort_put_visits, count), sift_resource_id(scope_build_windows, sort_merge_visits, count), sift_resource_id(scope_build_windows, scsort_finish_visits, count), sift_resource_id(scope_refresh_part_local, bytes_dup_visits, count), sift_resource_id(scope_refresh_part_local, repair_outputs_keep_visits, count), sift_resource_id(scope_pair_ckpt_v2, mpost_hit_cb_visits, count), sift_resource_id(scope_pair_ckpt_v2, granules_hit_visits, count),
		sift_resource_id(scope_refresh_absorb, held_granules_hit_visits, count), sift_resource_id(scope_refresh_part_local, refresh_dirty_visits, count), sift_resource_id(scope_native_v3, retire_parts_visits, count), sift_resource_id(scope_refresh_part_local, prepare_part_swap_visits, count), sift_resource_id(scope_refresh_absorb, psub_add_many_visits, count), sift_resource_id(scope_refresh_absorb, delta_part_visits, count), sift_resource_id(scope_refresh_absorb, delta_gone_visits, count), sift_resource_id(scope_refresh_absorb, fold_granule_visits, count), sift_resource_id(scope_refresh_absorb, swap_slice_visits, count), sift_resource_id(scope_refresh_absorb, delta_free_visits, count), sift_resource_id(scope_refresh_absorb, keep_moved_visits, count), sift_resource_id(scope_refresh_absorb, take_node_visits, count),
		sift_resource_id(scope_refresh_absorb, scope_keep_l2_visits, count), sift_resource_id(scope_refresh_absorb, scope_take_rows_visits, count), sift_resource_id(scope_refresh_absorb, scope_free_taken_visits, count), sift_resource_id(scope_refresh_absorb, scope_slice_swaps_visits, count), sift_resource_id(scope_refresh_absorb, scope_absorbed_add_visits, count), sift_resource_id(scope_refresh_absorb, scope_absorbed_keep_visits, count), sift_resource_id(scope_refresh_absorb, set_cells_visits, count), sift_resource_id(scope_read_overlay, check_part_visits, count), sift_resource_id(scope_read_overlay, read_deltas_visits, count), sift_resource_id(scope_read_overlay, delta_lower_visits, count), sift_resource_id(scope_read_overlay, scope_absorbed_cells_visits, count), sift_resource_id(scope_read_overlay, scope_absorbed_read_visits, count),
		sift_resource_id(scope_read_overlay, ent_lower_visits, count), sift_resource_id(scope_read_overlay, scope_absorbed_span_rows_visits, count), sift_resource_id(scope_native_v3, crc32c_update_visits, count), sift_resource_id(scope_native_v3, build_part_dir_visits, count), sift_resource_id(scope_native_v3, collect_append_visits, count), sift_resource_id(scope_native_v3, emit_part_dir_visits, count), sift_resource_id(scope_native_v3, emit_part_cubes_visits, count), sift_resource_id(scope_native_v3, meta_open_visits, count), sift_resource_id(scope_native_v3, part_owner_at_visits, count), sift_resource_id(scope_native_v3, copy_parts_visits, count), sift_resource_id(scope_native_v3, find_run_in_part_visits, count), sift_resource_id(scope_native_v3, part_dir_find_visits, count),
		sift_resource_id(scope_native_v3, resolve_local_visits, count), sift_resource_id(scope_native_v3, gidx_part_visits, count), sift_resource_id(scope_native_v3, granule_part_id_visits, count), sift_resource_id(scope_native_v3, route_key_range_visits, count), sift_resource_id(scope_native_v3, unreachable_bytes_visits, count), sift_resource_id(scope_native_v3, foreach_key_blob_visits, count), sift_resource_id(scope_native_v3, blob_month_cube_visits, count), sift_resource_id(scope_native_v3, key_cube_merge_visits, count), sift_resource_id(scope_native_v3, days_scan_visits, count), sift_resource_id(scope_native_v3, excl_cube_visits, count), sift_resource_id(scope_native_v3, excl_year_cube_visits, count), sift_resource_id(scope_native_v3, excl_months_visits, count), sift_resource_id(scope_pair_probe, route_close_visits, count),
	};
	if (id < lengthof(ids))
		sift_phase_visit(ids[id]);
#else
	(void) id;
#endif
}
static void f2a_route_write_flat(void *arg, const void *bytes, uint64 len)
{
	appendBinaryStringInfo((StringInfo) arg, bytes, (int) len);
}
static bool
f2a_cow_touched_fallback_cb(const SiftScopePairMap *pm, bool has_mm, int64 lo_m, int64 hi_m, void *arg)
{
	if (pm->probe != NULL && pm->probe->scan_range != NULL)
	{
		pm->probe->scan_range(pm->probe->arg, has_mm ? lo_m : PG_INT64_MIN, has_mm ? hi_m : PG_INT64_MAX, sift_f2a_cow_add_key_cb, arg);
		return has_mm;
	}
	for (uint32 k = 0; k < pm->nkeys; k++)
		sift_f2a_cow_add_key_cb(arg, 0, sift_spm_key_of(pm, k));
	return false;
}
static uint32
f2a_remap_gidx_checked(const F2aRemapSrc *rs, uint32 g)
{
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
static void
f2a_remap_mmask(void *a, const int64 *ms, uint32 n, uint32 first, uint32 ng, bool *keep)
{
	const F2aRemapSrc *r = a;
	for (uint32 pos = 0; pos < ng;)
	{
		uint32		old_first = 0, chunk = sift_rs_f2a_remap_mmask_step(r->runs, r->nruns, first + pos, ng - pos, &old_first);
		SIFT_INVARIANT(chunk > 0, "scope refresh compact: member_mask granule out of range");
		r->inner->member_mask(r->inner->arg, ms, n, old_first, chunk, keep + pos);
		pos += chunk;
	}
}
static void
f2a_pg_op_a(uint32 op, SiftF2aPgArgs *a)
{
	if (op == 1)
		sift_scope_bytes_read(a->p[0], a->u[0], a->u[1], a->p[1]);
	else if (op == 2)
		a->p[2] = (void *) sift_scope_bytes_view(a->p[0], a->u[0], a->u[1], (char **) a->p[1]);
	else if (op == 3)
		sift_scope_write(a->p[0], a->p[1], a->u[0]);
	else if (op == 4)
		sift_scope_write_pad(a->p[0]);
	else if (op == 5)
		a->b[0] = ((bool (*) (void *, uint64)) a->p[0]) (a->p[1], a->u[0]);
	else if (op == 6)
	{
		const F2aProbeVtable *vt = a->p[0];
		F2aProbeBox *b = palloc0(sizeof(*b));
		SiftScopePairMap *pm = palloc0(sizeof(*pm));
		b->rs_state = a->p[1];
		b->probe = (SiftScopePairProbe) {.arg = b, .lower_bound = vt->lower_bound, .member_at = vt->member_at, .key_at = vt->key_at,
			.ordinal_at = vt->ordinal_at, .close = vt->close, .lookup_member = vt->lookup_member, .range_hits = vt->range_hits,
			.write_pck2 = vt->write_pck2, .materialize = vt->materialize, .scan_range = vt->scan_range, .nsingle = vt->nsingle,
			.repeat = vt->repeat, .has_multi = vt->has_multi, .lazy_keys = vt->lazy_keys, .first_multi = vt->first_multi};
		pm->nmembers = a->n[0];
		pm->nkeys = a->n[1];
		pm->npairs = a->u[0];
		pm->probe = &b->probe;
		a->p[2] = pm;
	}
	else if (op == 7)
	{
		SiftScopePairProbe *pr = a->p[0];
		switch (a->n[0])
		{
			case 0: *(SiftScopeMemberSpan *) a->p[1] = pr->member_at(pr->arg, a->n[1]); break;
			case 1: a->n[2] = pr->ordinal_at(pr->arg, a->u[0]); break;
			case 2: a->i[0] = pr->key_at(pr->arg, a->n[1]); break;
			case 3: a->n[2] = pr->lower_bound(pr->arg, a->i[0]); break;
			case 4: a->b[0] = pr->lookup_member(pr->arg, a->i[0], &a->u[0], &a->u[1]); break;
			case 5: a->b[0] = pr->range_hits(pr->arg, a->i[0], a->i[1]); break;
			case 6: pr->close(pr->arg); break;
			case 7:
			{
				if ((a->b[0] = (pr != NULL && pr->write_pck2 != NULL)))
					pr->write_pck2(pr->arg, a->p[1]);
				break;
			}
			case 8: a->p[1] = (pr != NULL && pr->materialize != NULL) ? pr->materialize(pr->arg) : NULL; break;
			case 9:
			{
				if ((a->b[0] = (pr != NULL && pr->lazy_keys && pr->scan_range != NULL)))
					pr->scan_range(pr->arg, a->i[0], a->i[1], sift_f2a_cow_node_ent_cb, a->p[1]);
				break;
			}
		}
	}
	else if (op == 8)
		sift_scope_index_check(a->n[0], a->n[1]);
	else if (op == 9)
	{
		const void *src = a->n[0] == 0 ? (const void *) sift_scope_root_at(a->p[0], a->n[1], a->p[1])
			: a->n[0] == 1 ? (const void *) sift_scope_node_at(a->p[0], a->n[1], a->p[1]) : (const void *) sift_scope_part_at(a->p[0], a->n[1], a->p[1]);
		Size		sz = a->n[0] == 0 ? sizeof(SiftScopeL2Root) : a->n[0] == 1 ? sizeof(SiftScopeL1Node) : sizeof(SiftScopePartMapEntry);
		if (src != a->p[1])
			memcpy(a->p[1], src, sz);
	}
	else if (op == 10)
		a->p[2] = a->n[0] == 0 ? sift_mem_allocset_create(a->p[0], a->p[1])
			: a->n[0] == 1 ? sift_mem_allocset_exact_create(a->p[0], a->p[1]) : SlabContextCreate(a->p[0], a->p[1], SIFT_MEM_EXACT_BLOCK, (Size) a->u[0]);
	else if (op == 11)
	{
		if (a->n[0] == 0)
			a->b[0] = sift_opt_dir_read_footer(a->p[0], a->n[1], a->p[1]);
		else if (a->n[0] == 1)
			a->b[0] = sift_opt_stream_verify_ranges(a->p[0], a->p[1], a->u[0], &a->u[1]);
		else if (a->n[0] == 2)
			a->b[0] = sift_v3_key_is_part_local(a->p[0], a->n[1]);
		else if (a->n[0] == 9)
			sift_scope_meta_fit(a->p[0], a->p[1]);
	}
	else if (op == 12)
	{
		const SiftScopeGranSource *src = a->p[0];
		MemoryContext old = a->p[2] != NULL ? MemoryContextSwitchTo(a->p[2]) : NULL;
		if (a->n[0] == 0)
			src->head(src->arg, a->n[1], a->p[1]);
		else if (a->n[0] == 1)
			src->cube(src->arg, a->n[1], a->p[1]);
		else if (a->n[0] == 2)
			src->rows(src->arg, a->n[1], a->p[1], a->p[3]);
		else if (a->n[0] == 3 && (a->b[0] = (src != NULL && src->runs != NULL)))
			a->n[2] = src->runs(src->arg, a->n[1], a->p[1]);
		else if (a->n[0] == 4)
			a->n[2] = src->tail_ring(src->arg, a->n[1], a->n[3], a->n[4], a->p[1]);
		else if (a->n[0] == 5 && (a->b[0] = (src->member_mask != NULL)))
			src->member_mask(src->arg, a->p[1], a->n[1], a->n[2], a->n[3], a->p[3]);
		else if (a->n[0] == 6)
			a->b[0] = src->part_preagg(src->arg, a->n[1], a->n[2], sift_f2a_preagg_emit_cell, a->p[3]);
		if (old != NULL)
			MemoryContextSwitchTo(old);
	}
	else if (op == 13)
	{
		const SiftScopeEntity *e = a->p[0];
		if (a->n[0] == 0 && e != NULL && e->added_cube != NULL)
			a->b[0] = e->added_cube(e->arg, a->i[0], *(const SiftScopeSpan *) a->p[1], a->p[2]);
		else if (a->n[0] == 1 && e != NULL && e->dead_count != NULL)
			a->n[2] = e->dead_count(e->arg, a->n[1], a->p[1]);
		else if (a->n[0] == 2)
			e->granule_rows(e->arg, a->n[1], a->p[1], a->p[2], a->p[3]);
		else if (a->n[0] == 3 && e->members_cubes != NULL)
			e->members_cubes(e->arg, a->p[1], a->n[1], *(const SiftScopeSpan *) a->p[2], a->p[3], a->p[4]);
		else if (a->n[0] == 3)
			for (uint32 i = 0; i < a->n[1]; i++)
				((bool *) a->p[4])[i] = e->member_cube(e->arg, ((const int64 *) a->p[1])[i], *(const SiftScopeSpan *) a->p[2], &((SiftScopeCubeAcc *) a->p[3])[i]);
		else if (a->n[0] == 4 && e != NULL && e->old_owns != NULL)
			a->b[0] = e->old_owns(e->arg, a->i[0], a->i[1], &a->b[1]);
		else if (a->n[0] == 5)
			a->b[0] = e->owns(e->arg, a->i[0], a->i[1]);
		else if (a->n[0] == 6 && e != NULL && e->part_dirty != NULL)
			a->b[0] = e->part_dirty(e->arg, a->u[0]);
		else if (a->n[0] == 7 && e != NULL && e->strides != NULL)
			a->n[2] = e->strides(e->arg, a->n[1], a->p[1]);
		else if (a->n[0] == 8)
			a->b[0] = (e == NULL || e->live == NULL) ? true : e->live(e->arg, a->n[1], a->n[2]);
		else if (a->n[0] == 9 && e != NULL && e->ring_zone != NULL)
			a->b[0] = e->ring_zone(e->arg, a->n[1], a->n[2], &a->i[0], &a->i[1]);
		else if (a->n[0] == 10 && e != NULL && e->scan_ring != NULL)
			a->n[3] = e->scan_ring(e->arg, a->n[1], a->n[2], a->b[0], a->i[0], a->i[1], a->i[2], a->p[1]);
		else if (a->n[0] == 11 && e != NULL && e->scan_stride != NULL)
			a->n[3] = e->scan_stride(e->arg, a->n[1], a->n[2], a->b[0], a->i[0], a->p[1]);
		else if (a->n[0] == 12)
			e->dead_rows(e->arg, a->n[1], a->p[1], a->p[2]);
		else if (a->n[0] == 13 && (a->b[1] = (e != NULL && e->granule_cube != NULL)))
			a->b[0] = e->granule_cube(e->arg, a->n[1], (int32) a->i[0], a->p[1], a->p[2]);
		else if (a->n[0] == 14)
			a->n[2] = (e != NULL && e->gone_cube != NULL) ? (uint32) e->gone_cube(e->arg, a->i[0], (int32) a->i[1], a->p[1]) : (uint32) SIFT_GONE_MANY;
		else if (a->n[0] == 15)
			a->b[0] = (a->b[1] = (e != NULL && e->any_dirty != NULL)) ? e->any_dirty(e->arg) : true;
		else if (a->n[0] == 16 && e != NULL && e->added_months != NULL)
			a->n[2] = e->added_months(e->arg, a->i[0], a->p[1]);
	}
}
static void
f2a_pg_op_b(uint32 op, SiftF2aPgArgs *a)
{
	if (op == 14)
	{
		if (a->n[0] == 0)
			sift_scope_spill_append(a->p[0], a->p[1], a->u[0]);
		else if (a->n[0] == 1)
			sift_scope_spill_read(a->p[0], a->u[0], a->u[1], a->p[1]);
		else if (a->n[0] == 2)
			sift_scope_spill_seek(a->p[0], a->u[0]);
		else if (a->n[0] == 3)
			sift_scope_spill_seal(a->p[0]);
		else if (a->n[0] == 4)
		{
			SiftScopeSpill *dst = a->p[0], *src = a->p[1];
			uint32		blk = src->blk, i = sift_scope_spill_window(src, a->n[1]), span = spill_encoded_size(src, i, a->n[1], blk);
			sift_scope_spill_seek(src, src->blk_off[i]);
			spill_read_encoded(src, src->blk_off[i], a->p[2], span);
			spill_write(dst, a->p[2], span);
			sift_scope_spill_index(dst, span, src->blk_lz4[i]);
			dst->raw_len += blk;
		}
		else if (a->n[0] == 5)
			sift_scope_spill_read_block(a->p[0], a->n[1], a->n[2], a->p[1], a->p[2], a->p[3]);
		else if (a->n[0] == 6)
			((const SiftScopeSection *) a->p[0])->read(((const SiftScopeSection *) a->p[0])->arg, a->u[0], a->u[1], a->p[1]);
		else if (a->n[0] == 7)
		{
			SiftScopeSpill *s = a->p[0];
			a->n[1] = s->nblks;
			a->n[2] = s->blk;
			a->n[3] = s->wlen;
			a->u[0] = s->raw_len;
			a->p[1] = s->wbuf;
		}
		else if (a->n[0] == 8)
			CHECK_FOR_INTERRUPTS();
	}
	else if (op == 15)
	{
		if (a->n[0] == 0)
			((void (*) (void *)) a->p[0]) (a->p[1]);
		else if (a->n[0] == 1)
			a->b[0] = ((const SiftDsetGone *) a->p[0])->fn(((const SiftDsetGone *) a->p[0])->arg, a->n[1], a->i[0], (int32) a->i[1], a->u[0]);
		else if (a->n[0] == 2)
			*(SiftScopeGranRef *) a->p[3] = ((SiftJoinRefFn) a->p[0]) (a->p[1], *(const SiftScopeGranRef *) a->p[2]);
		else if (a->n[0] == 3)
			((SiftMpostHitCb) a->p[0]) (a->p[1], a->i[0], a->n[1]);
		else if (a->n[0] == 4)
			((SiftPairDiffCb) a->p[0]) (a->p[1], a->i[0], a->i[1], a->u[0], a->u[1]);
		else if (a->n[0] == 5)
			((void (*) (void *, int64, int64)) a->p[0]) (a->p[1], a->i[0], a->i[1]);
		else if (a->n[0] == 6)
			SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_EM);
		else if (a->n[0] == 7)
			sift_colz_require(SIFT_CC_ALG_LZ4, a->p[0]);
		else if (a->n[0] == 8)
			((SiftScopeMergeKeysFn) a->p[0]) (a->p[1], a->p[2], a->b[0], a->p[3], a->p[4], a->p[5]);
		else if (a->n[0] == 9)
			((SiftScopeMergeMonthsFn) a->p[0]) (a->p[1], a->p[2]);
		else if (a->n[0] == 10)
			((const SiftScopeMergeJob *) a->p[0])->range_done();
		else if (a->n[0] == 11)
			((const SiftScopeMergeJob *) a->p[0])->await_ranges(a->p[0], ((const SiftScopeMergeJob *) a->p[0])->range_arg);
		else if (a->n[0] == 12)
			a->b[0] = ((SiftScopeWrite *) a->p[0])->borrow(((SiftScopeWrite *) a->p[0])->arg, a->p[1], a->u[0], a->u[1]);
		else if (a->n[0] == 13)
			((const SiftScopePartSource *) a->p[0])->write(((const SiftScopePartSource *) a->p[0])->arg, a->p[1]);
		else if (a->n[0] == 14)
			((const SiftScopePartSource *) a->p[0])->write_owners(((const SiftScopePartSource *) a->p[0])->arg, a->p[1]);
		else if (a->n[0] == 15)
			a->b[0] = ((const SiftScopeBuildSpec *) a->p[0])->rebuild_cost != NULL && ((const SiftScopeBuildSpec *) a->p[0])->rebuild_cost(((const SiftScopeBuildSpec *) a->p[0])->rebuild_arg, a->p[1], a->n[1], a->u[0], a->u[1]);
#ifdef SIFT_TESTING
		else if (a->n[0] == 16 && sift_scope_par_merge_stitch_hook != NULL)
			sift_scope_par_merge_stitch_hook(a->n[1], a->p[0]);
#endif
	}
	else if (op == 16)
	{
		const uint32 action = a->n[0];

		if (action == 0)
			a->b[0] = sift_scope_map_meas_read(a->p[0], a->p[1]);
		else if (action == 1)
			a->b[0] = sift_scope_base_bins_read(a->p[0], a->p[1], a->p[2]);
		else if (action == 2)
			a->b[0] = sift_scope_list_meas_read(a->p[0], a->p[1]);
		else if (action == 3 && (a->b[0] = (((const SiftScopeMapMeasures *) a->p[1])->n > 0)))
			sift_scope_map_meas_write(a->p[0], a->p[1]);
		else if (action == 4 && (a->b[0] = sift_mm_any(((const SiftScopeBaseBins *) a->p[1])->bin_meas)))
			sift_scope_base_bins_write(a->p[0], a->p[1]);
		else if (action == 5 && (a->b[0] = (((const SiftScopeListMeasures *) a->p[1])->n > 0)))
			sift_scope_list_meas_write(a->p[0], a->p[1]);
		else if (action == 6)
			sift_opt_writers_emit_v2(a->p[0], a->p[1], a->p[2], a->p[3]);
		else if (action == 7)
			a->b[0] = sift_slc_merge(a->p[0], a->n[1], a->p[1]);
		else if (action == 8)
			a->b[0] = sift_pair_iter_next(a->p[0], a->p[1]);
		else if (action == 9)
			sift_pair_iter_close(a->p[0]);
		else if (action == 10)
			sift_pck2_walk_touched(a->p[0], a->p[1], a->n[1], a->n[2],
								   a->b[0] ? sift_rs_f2a_refresh_touched_member : sift_f2a_cow_touched_member_cb,
								   a->b[0] ? sift_rs_f2a_refresh_touched_fallback : f2a_cow_touched_fallback_cb, a->p[2]);
		else if (action == 12)
			*(SiftHandoffLen *) a->p[1] = sift_handoff_finish(a->p[0]);
		else if (action == 13)
			sift_handoff_reader_open(a->p[0], a->p[1], *(const SiftHandoffLen *) a->p[4], a->p[2], a->p[3]);
		else if (action == 14)
			sift_handoff_read(a->p[0], a->u[0], a->u[1], a->p[1]);
		else if (action == 15)
			BufFileDeleteFileSet(&((SharedFileSet *) a->p[0])->fs, a->p[1], true);
	}
	else if (op == 17)
	{
		if (a->n[0] == 0)
		{
			static const Oid stypes[12] = {INT2OID, TEXTOID, INT8OID, INT8OID, INT8OID, INT4OID, INT4OID, INT4OID, INT4OID, INT8OID, INT4OID, BOOLOID};
			static const Oid ztypes[5] = {INT2OID, INT8OID, INT8OID, INT8OID, INT8OID};
			FunctionCallInfo fcinfo = a->p[0];
			ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
			SiftApiRel *r = a->p[1];
			InitMaterializedSRF(fcinfo, 0);
			sift_api_check_desc(rsi->setDesc, a->b[0] ? ztypes : stypes, a->b[0] ? 5 : 12, a->b[0] ? 5 : 12);
			*r = sift_api_open(PG_GETARG_OID(0), AccessShareLock);
			if (r->am == SIFT_API_BM25)
				ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is a sift index, which has no scopes", RelationGetRelationName(r->rel))));
			a->n[1] = (r->am == SIFT_API_SCOPE && r->peek.major == SIFT_FORMAT2_MAJOR) ? 1 : (!sift_api_am_is_derived(r->am) && r->peek.major == SIFT_FORMAT2_MAJOR) ? 2 : 0;
			a->p[2] = rsi;
			a->p[3] = r->rel;
		}
		else if (a->n[0] == 1)
		{
			SiftApiRel *r = a->p[0];
			Relation	heap = table_open(sift_rel_must_exist(IndexGetRelation(RelationGetRelid(r->rel), false)), NoLock);
			SiftDerivedBase *base = a->p[1];
			*base = sift_derived_bind(heap, r->rel);
			a->p[2] = heap;
			a->p[3] = base->rel;
			if (base->rel != NULL)
			{
				sift_horizon_vacuum_read_begin(r->rel);
				a->b[0] = sift_scope_am_ref(&(SiftScopeStorage) {.base = base->rel, .summaries = r->rel}, a->p[4]);
			}
		}
		else if (a->n[0] == 2)
		{
			SiftColMetaPageData meta = sift_col_meta_read(((SiftApiRel *) a->p[0])->rel);
			int			nref = 0;
			a->p[1] = sift_manifest_read_scopes(((SiftApiRel *) a->p[0])->rel, &meta, &nref);
			a->n[1] = (uint32) nref;
		}
		else if (a->n[0] == 3)
		{
			Relation	rel = a->p[0];
			const SiftManifestScopeRef *ref = a->p[1];
			SiftPart   *part = sift_part_open(rel, ref->header_blk, ref->meta_gen, 0);
			SiftScopeMeta *m = a->p[2];
			if (!sift_f2_scope_open_part(rel, part, m, SIFT_SMETA_OPEN_LAZY_TOPK))
				SIFT_DAMAGE_INDEX(rel, errmsg("the summary of scope %u of \"%s\" is not readable", ref->scope_ord, RelationGetRelationName(rel)));
			a->u[0] = part->hdr.stream_bytes;
			if (m->chunk_reader != NULL)
			{
				const ScopeChunkReader *pk = m->chunk_reader;
				a->u[1] = pk->monthmap.blob_len;
				a->u[2] = pk->em_len;
				a->b[0] = pk->cow == NULL && m->monthmap.len > 0;
				a->u[0] = pk->cow != NULL ? pk->cow->len : (pk->nextents > 0 ? pk->sec->len : a->u[0]);
				for (uint32 i = 0; i < pk->nextents; i++)
					a->u[0] += pk->extents[i].len;
			}
		}
		else if (a->n[0] == 4)
		{
			ReturnSetInfo *rsi = a->p[0];
			Relation	rel = a->p[1], base = a->p[2];
			const SiftManifestScopeRef *ref = a->p[3];
			SiftScopeMeta *m = a->p[4];
			if (a->b[0])
				tuplestore_putvalues(rsi->setResult, rsi->setDesc, (Datum[]) {Int16GetDatum(ref->scope_ord), Int64GetDatum(m->monthmap.len), Int64GetDatum(a->u[1]), Int64GetDatum(m->entity_month.len), Int64GetDatum(a->u[2])}, (bool[]) {false, false, a->b[1], false, false});
			else
			{
				SiftScopeSpecs *specs = sift_scope_specs(rel);
				bool		no_name = specs == NULL || ref->scope_ord >= specs->n;
				bool		no_cur = base != NULL ? !sift_scope_am_current(base, rel, m) : !sift_f2_scope_current(rel, ref->scope_ord);
				tuplestore_putvalues(rsi->setResult, rsi->setDesc,
									 (Datum[]) {Int16GetDatum((int16) ref->scope_ord), no_name ? 0 : CStringGetTextDatum(specs->s[ref->scope_ord]->key_name), Int64GetDatum((int64) ref->header_blk), Int64GetDatum((int64) ref->meta_gen), Int64GetDatum((int64) m->hdr.nkeys), Int32GetDatum((int32) m->hdr.nl0_slices), Int32GetDatum((int32) m->hdr.nl1_nodes), Int32GetDatum((int32) m->hdr.nkeys), Int32GetDatum((int32) a->i[0]), Int64GetDatum((int64) a->u[0]), Int32GetDatum(0), BoolGetDatum((m->hdr.flags & SIFT_SMETA_CLUSTERED) != 0)},
									 (bool[]) {false, no_name, false, false, false, false, false, false, false, false, no_cur, false});
			}
			sift_scope_meta_close(m);
		}
		else if (a->n[0] == 5)
		{
			if (a->b[0])
				sift_horizon_vacuum_read_end(((SiftApiRel *) a->p[0])->rel);
			if (a->p[1] != NULL)
			{
				sift_derived_base_close(a->p[1], a->p[2]);
				table_close(a->p[2], NoLock);
			}
			sift_api_close(a->p[0], AccessShareLock);
		}
	}
}

SiftStatus
sift_f2a_pg_op(uint32 op, SiftF2aPgArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		if (op < 14)
			f2a_pg_op_a(op, a);
		else
			f2a_pg_op_b(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}
void
sift_f2a_pg_query(uint32 op, SiftF2aPgArgs *a)
{
	if (op == 0)
		f2a_phase_visit(a->n[0]);
	else if (op == 1)
		a->p[1] = MemoryContextSwitchTo(a->p[0]);
	else if (op == 3)
	{
		SiftScopePairProbe *pr = a->p[0];
		if (a->b[3])
		{
#ifdef SIFT_TESTING
			if (pr != NULL && !pr->quiet)
				pr->lookups++;
#endif
		}
		else
		{
			a->n[0] = pr->nsingle;
			a->b[0] = pr->repeat;
			a->b[1] = pr->has_multi;
			a->b[2] = pr->lazy_keys;
			a->i[0] = pr->first_multi;
			a->n[1] = (pr->lower_bound != NULL ? 1U : 0U) | (pr->lookup_member != NULL ? 2U : 0U) | (pr->range_hits != NULL ? 4U : 0U);
		}
	}
	else if (op == 5)
	{
		if (a->n[0] == 0)
		{
			const SiftScopeMeta *m = a->p[0];
			a->n[1] = m != NULL ? m->hdr.flags : 0;
			a->p[1] = m != NULL ? (void *) m->map_meas.slot_cut : NULL;
		}
		else
			a->b[0] = a->p[0] != NULL && ((const SiftScopeEntity *) a->p[0])->meta_excl_covered;
	}
	else if (op == 6)
	{
#ifdef SIFT_TESTING
		if (a->n[0] == 0)
			elog(DEBUG1, "%s", (const char *) a->p[0]);
		else if (a->n[0] == 1)
		{
			const SiftScopePool *p = a->p[0];
			a->u[0] = sizeof(*p) + GetMemoryChunkSpace(p->bytes.data) + GetMemoryChunkSpace(p->spill.file);
			a->i[0] = MyProcPid;
		}
		else if (a->n[0] == 2)
		{
			const SiftEmit *em = a->p[0];
			const SiftScopeSection *sec = &em->l0_entries_sec;
			bool		spilled = sec->read == sift_scpool_read, merged = sec->p == NULL && !spilled;
			a->u[0] = 64 * sizeof(SiftScopeL0SliceEntry) + (merged ? 0 : sizeof(SiftScopePool) + GetMemoryChunkSpace(spilled ? (void *) ((const SiftScopePool *) sec->arg)->spill.file : (void *) sec->p));
			a->u[1] = merged ? 0 : sec->len;
			a->u[2] = sift_scope_l0_entry_bytes(em->l0_entries_untimed);
			a->b[0] = spilled;
			a->b[1] = merged;
			a->i[0] = MyProcPid;
		}
		else if (a->n[0] == 3)
			sift_f2_scope_proj_em_stats.em_sparse_drops++;
		else if (a->n[0] == 4)
			sift_em_test_note_slot_cache_hit();
		else if (a->n[0] == 5)
			sift_f2_scope_opt_stats.fanout_folds += a->u[0];
		else if (a->n[0] == 6)
			sift_f2_scope_opt_stats.membership_spills += a->u[0];
		else if (a->n[0] == 9)
			sift_scope_internal_rebuild(a->p[0], a->p[1]);
		else if (a->n[0] == 10 && a->p[0] != NULL)
		{
			SiftScopeBuildStats *st = a->p[0];
			st->exact_posting_hit_granules += a->u[0];
			st->granules_after_part_expand += a->u[1];
			st->granules_after_key_expand += a->u[2];
			st->em_repair_rows += a->u[3];
		}
		else if (a->n[0] == 11 && a->p[0] != NULL)
			((SiftScopeBuildStats *) a->p[0])->before_evict = Max(((SiftScopeBuildStats *) a->p[0])->before_evict, (Size) a->u[0]);
		else if (a->n[0] == 12 && a->p[0] != NULL)
			((SiftScopeBuildStats *) a->p[0])->internal_rebuild_reason = a->p[1];
#endif
	}
	else if (op == 7)
	{
		if (a->n[0] == 0)
			sift_scope_spill_init_blk(a->p[0], NULL, a->p[1], a->p[2], a->n[1], a->n[2]);
		else if (a->n[0] == 1)
			sift_scope_spill_free(a->p[0]);
		else
		{
			SiftScopePool *p = a->p[0];
			void		(*fn) (BufFile *volatile *) = a->p[1] != NULL ? (void (*)(BufFile *volatile *)) a->p[1] : sift_buffile_close_unwind;
			fn(&p->spill.file);
			fn(&p->spill.offsets);
			fn(&p->spill.flags);
		}
	}
	else if (op == 8)
	{
		if (a->n[0] == 0)
			a->u[0] = (uint64) sift_limit_or(scope_em_budget, Max((Size) a->u[0], SIFT_EM_MIN_BUDGET));
		else if (a->n[0] == 1)
			a->u[0] = (uint64) sift_limit(scope_pool_inline, SIFT_SCOPE_POOL_INLINE);
		else if (a->n[0] == 2)
			a->u[0] = temp_file_limit == 0 ? (uint64) SIFT_MEM_POOL_MAX_INLINE
				: Min(sift_scope_inline_pool_cap((uint64) sift_mem_pool_cap(sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, 1, 1), 8)), (uint64) SIFT_EMIT_STREAM_POOL_CAP);
		else if (a->n[0] == 3)
		{
			Size		pb = a->u[0] > 0 ? (Size) a->u[0] : sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, (int) Max(a->n[1], 1U), 1);
			a->u[2] = (uint64) pb;
			a->u[3] = a->u[1] != 0 ? a->u[1] : sift_scope_inline_pool_cap((uint64) sift_mem_pool_cap(pb, (int) a->n[2]));
		}
		else if (a->n[0] == 5)
			a->p[1] = MemoryContextGetParent(a->p[0]);
	}
	else if (op == 11)
	{
		static const void *const cbs[] = {
			(const void *) f2a_route_write_flat, (const void *) sift_scpool_write_cb, (const void *) sift_scope_write_flat,
			(const void *) sift_buffile_close_unwind, (const void *) sift_handoff_write, (const void *) sift_handoff_read,
			(const void *) f2a_remap_head, (const void *) f2a_remap_cube, (const void *) f2a_remap_tail,
			(const void *) f2a_remap_rows, (const void *) f2a_remap_runs, (const void *) f2a_remap_mmask, (const void *) f2a_remap_preagg,
		};
		a->p[0] = a->n[0] < lengthof(cbs) ? (void *) cbs[a->n[0]] : NULL;
	}
	else if (op == 12)
		sift_buffile_close_unwind((BufFile *volatile *) a->p[0]);
}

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
Datum sift_test_scope_summary(PG_FUNCTION_ARGS)
{
	char	   *name = text_to_cstring(PG_GETARG_TEXT_PP(0)), *out_ptr = NULL;
	uint32_t	out_len = 0;
	SIFT_RS_CALL(NULL, sift_rs_f2a_test_scope_summary(name, PG_GETARG_INT64(1), &out_ptr, &out_len, &_sift_eb));
	PG_RETURN_TEXT_P(cstring_to_text_with_len(out_ptr, (int) out_len));
}
#endif
