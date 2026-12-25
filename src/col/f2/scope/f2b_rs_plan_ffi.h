/*
 * col/f2/scope/f2b_rs_plan_ffi.h - C-to-Rust FFI declarations for fused build,
 * refresh policies, decode/overlay helpers, and hook algorithmic blocks backed
 * by sift-f2-scope-store.
 */
#ifndef SIFT_F2B_RS_PLAN_FFI_H
#define SIFT_F2B_RS_PLAN_FFI_H

#include "host_pg/ffi_pg.h"
#include "col/f2/scope/int.h"

/* build_fused.c */
typedef struct F2bFuseSpecHoldC
{
	int16		excl;
	int16		fs_excl;
	uint32		spec_flags;
	uint32		fs_flags;
	uint8		spec_ntopk_rings;
	uint8		fs_ntopk_rings;
	uint8		spec_ndsets;
	uint8		fs_ndsets;
	int16		spec_dset_filter_meas;
	int16		fs_dset_filter_meas;
	int16		spec_extra_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int16		fs_extra_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	bool		dims_hold;
	uint8		pad[7];
	uint64		parts_rows;
	uint64		fs_nrows;
} F2bFuseSpecHoldC;

extern bool sift_rs_f2b_fuse_plan_header_layout(Size hdr_base_off, Size scope_elem_size, Size n,
												Size max_p, const Size *pair_bytes, Size max_alloc,
												Size *pairs_offs_out, Size *lens_off_out, Size *total_out);
extern bool sift_rs_f2b_fuse_plan_dim_pack(Size cur_size, uint32 n, const uint32 *ndicts,
										   const Size *plan_bytes, Size max_alloc,
										   Size *lens_offs_out, Size *data_offs_out, Size *total_out);
extern uint64 sift_rs_f2b_fuse_builder_budget(uint64 total, Size header, int32 nparticipants,
											  int32 nscopes, uint64 blcksz);
extern void sift_rs_f2b_fuse_flush_order(const uint32 *nkeys, uint32 n, int32 *order_out);
extern bool sift_rs_f2b_fuse_part_align(uint32 ngranules, uint32 part_align_grans,
										bool legacy_f2, int32 nranges);
extern bool sift_rs_f2b_fuse_parts_covered(const uint64 *manifest_gens, const uint32 *manifest_ngs,
										   uint32 nmanifest, const uint64 *seen_gens,
										   const uint32 *seen_ngs, uint32 nseen);
extern bool sift_rs_f2b_fuse_spec_holds(const F2bFuseSpecHoldC *chk);
extern bool sift_rs_f2b_fuse_can_use_phase3(bool has_sfs, bool has_dsa, bool phase3_ready,
											bool merge_active, bool merge_parts_valid,
											uint32 merge_nparts, uint32 nparts, int32 nsrc,
											uint32 plan_nsrc, const uint8 *parts_bytes,
											const uint8 *merge_parts_bytes, Size byte_len);

/* scope/refresh.c */
extern uint8 sift_rs_f2b_refresh_obj_plan(bool has_parts, uint32 nd, bool is_partial,
										  bool has_chunk_reader, bool *use_rebuild_cost_out);
extern uint32 sift_rs_f2b_refresh_preserve_flags(uint32 old_flags);
extern bool sift_rs_f2b_refresh_delta_journal_ok(bool has_build, bool opt_stream_v2, bool ranged,
												 bool partial, uint32 nchanged, uint32 nretired,
												 uint64 excl_len, uint32 nkeys);
extern bool sift_rs_f2b_refresh_can_defer_rebuild(bool has_sibling, bool partial,
												  bool separate_summaries, bool par_defer_ok);
extern bool sift_rs_f2b_refresh_schema_compatible(bool schema_hash_eq, bool base_bins_ok,
												  bool maps_ok, bool lists_ok, uint16 stored_measures,
												  uint16 cfg_nmeas, bool map_cuts_ok,
												  bool lists_buckets_ok, bool old_has_dsets,
												  uint8 cfg_ndsets, int32 old_dset_filter,
												  int32 cfg_dset_filter);
extern uint64 sift_rs_f2b_refresh_rebuild_steps(const uint64 *entry_bytes, uint32 n, uint64 cap);
extern bool sift_rs_f2b_refresh_stamps_differ(const uint8 (*fresh_raw)[16],
											  const uint8 (*old_raw)[16], uint32 nj);
extern bool sift_rs_f2b_refresh_overlay_skippable(bool composed, bool can_restamp, bool ranged,
												  int32 mode, uint32 nretired, bool has_folded,
												  int32 due_tier);
extern int32 sift_rs_f2b_storage_refresh_classify(bool lock_waiter, bool patched, bool ref_active,
												  bool partial, bool held);

/* ent.c */
typedef struct F2bDecodeSelInC
{
	uint32		need;
	uint32		dflags;
	int32		excl_leaf;
	uint32		g;
	uint32		phys_first;
	uint32		base;
	uint32		mem_gidx;
	int16		dset_filter_meas;
	uint8		ndsets;
	bool		has_at;
	bool		r_want_filter;
	bool		em_needed;
	bool		has_mem_gidx;
	bool		has_pm;
	bool		has_mem_codec;
	uint8		pad[3];
	SiftMeasMask meas_mask;
	SiftMeasMask map_mask;
} F2bDecodeSelInC;

typedef struct F2bDecodeSelPlanC
{
	uint32		project_need;
	bool		want_filter;
	bool		batch;
	bool		reuse;
	bool		member_first;
	uint8		dset_p1;
	uint8		pad[3];
} F2bDecodeSelPlanC;

extern void sift_rs_f2b_plan_decode_sel(const F2bDecodeSelInC *inp, F2bDecodeSelPlanC *out);
extern void sift_rs_f2b_invert_nulls(const uint8 *enl, uint32 n, uint8 *out);
extern uint32 sift_rs_f2b_ent_owns_count_mem(const int64 *member_ids, uint32 nmembers,
											 const uint64 *offsets, const uint32 *key_ordinals,
											 uint64 npairs, const int64 *scope_keys,
											 uint32 nscope_keys, int64 member,
											 const int64 *keys, uint32 nkeys, bool semi);

/* over.c */
extern bool sift_rs_f2b_slab_bounds_meets_span(SiftScopeSpan span, int32 time_leaf, int64 time_unit,
											   int16 time_col0, int16 time_col1, uint32 l0_flags,
											   uint32 has_time0_flag, uint32 has_time1_flag,
											   int64 time_min0, int64 time_max0,
											   int64 time_min1, int64 time_max1);
extern bool sift_rs_f2b_slab_row_in_span(SiftScopeSpan span, bool has_time_leaf, bool time_isnull,
										 int64 raw_time, int64 time_unit);
extern SiftStatus sift_rs_f2b_filter_added_granule(const int64 *members, const uint8 *member_null,
												   const uint8 *excluded, const uint16 *live,
												   uint32 nrows, bool filter_keys,
												   SiftStatus (*owns_cb) (void *, int64, bool *, SiftErrBuf *),
												   void *owns_arg, int64 *members_out,
												   uint16 *rows_out, uint32 *n_out, SiftErrBuf *err);

/* f2b_pg_hooks{7,9,11,13}.c */
typedef struct F2bScopeRefIdC
{
	uint16		scope_ord;
	uint8		flags;
	uint8		pad;
	uint32		header_blk;
	uint64		meta_gen;
} F2bScopeRefIdC;

typedef struct F2bCfgColMetaC
{
	int32		parent;
	uint32		flags;
	uint16		lanes;
	uint16		lane;
	uint8		kind;
	uint8		store;
	uint8		col_type;
	bool		has_path;
	bool		kept;
	bool		is_key_order;
	uint8		pad[2];
} F2bCfgColMetaC;

extern uint32 sift_rs_f2b_build_group_estart(const int64 *counts, const bool *isnull, uint32 nrows,
											 uint32 *estart_out);
extern bool sift_rs_f2b_select_delta_patch_rows(const int16 *patch_atts, const uint32 *patch_rows,
												uint32 npatches, uint32 nrows, bool is_table,
												const int32 *att_first, uint32 natt_first,
												uint32 ncols, bool has_px, const bool *want,
												bool *patched_leaves, uint16 *rows_out,
												uint32 *nrows_out, uint32 *bad_row_out);
extern uint32 sift_rs_f2b_filter_live_replaced(uint32 g, const uint16 *rows, uint32 n,
											   const uint16 *dead_sorted, uint32 ndead,
											   const bool *inserted_ok, uint64 *encoded_out,
											   uint16 *live_out);
extern uint64 sift_rs_f2b_replacement_row_limit(uint64 cap, uint64 eligible);
extern bool sift_rs_f2b_scope_refs_cas_match(const F2bScopeRefIdC *cur, uint32 ncur,
											 const F2bScopeRefIdC *expect, uint32 nexpect);
extern uint32 sift_rs_f2b_scope_refs_superseded(const F2bScopeRefIdC *old, uint32 nold,
												const F2bScopeRefIdC *refs, uint32 nrefs,
												uint8 held_flag, uint32 *old_idx_out,
												uint32 *new_idx_out);
extern bool sift_rs_f2b_cow_dir_patch_headers(const uint64 *span_gens, uint32 *span_blks,
											  uint32 nspans, const uint64 *moved_gens,
											  const uint32 *moved_blks, uint32 nmoved);
extern bool sift_rs_f2b_cow_dir_any_moved(const uint64 *span_gens, uint32 nspans,
										  const uint64 *moved_gens, uint32 nmoved);
extern uint32 sift_rs_f2b_merge_unique_i64(const int64 *a, uint32 na, const int64 *b, uint32 nb,
										   int64 *out);
extern uint32 sift_rs_f2b_pair_pages_bsearch(const int64 *span_ids, uint32 n, int64 target);
extern Size sift_rs_f2b_pair_cache_bytes(Size pair_map_size, uint32 nmembers, uint32 nkeys,
										 uint64 npairs, uint32 nk, uint32 nunk);
extern bool sift_rs_f2b_cfg_is_plain_leaf(const F2bCfgColMetaC *c);
extern int32 sift_rs_f2b_cfg_ring_kind(const F2bCfgColMetaC *c);
extern bool sift_rs_f2b_cfg_is_path_leaf(const F2bCfgColMetaC *c);
extern bool sift_rs_f2b_cfg_is_measure_leaf(const F2bCfgColMetaC *c);
extern bool sift_rs_f2b_cfg_is_mem_leaf(const F2bCfgColMetaC *c);
extern bool sift_rs_f2b_cfg_is_member_ok(bool is_table, const F2bCfgColMetaC *c);
extern bool sift_rs_f2b_cfg_parse_measure_token(const char *input, Size *name_start_out,
												Size *name_len_out, Size *next_off_out,
												bool *has_bins_out, double *cut_out);
extern bool sift_rs_f2b_cfg_validate_measures(const char *val, uint32 max_meas);
extern void sift_rs_f2b_cfg_select_auto(const F2bCfgColMetaC *cols, uint32 ncols,
										int32 member_leaf, int32 time_leaf, bool auto_dims,
										bool auto_meas, uint32 cur_nmeas, uint32 cur_ndims,
										uint32 meas_cap, uint32 dims_cap, int32 *meas_out,
										uint32 *nmeas_out, int32 *dims_out, uint32 *ndims_out);
extern int32 sift_rs_f2b_cfg_null_filter_fast(uint16 chunk_flags, bool want_null);
extern int32 sift_rs_f2b_cfg_null_match(uint8 col_type, bool is_table, bool want_null,
										bool is_null, uint8 tag);
extern int32 sift_rs_f2b_cfg_null_filter_rows(uint8 col_type, bool is_table, bool want_null,
											  const uint8 *prev_excluded, const bool *row_valid,
											  const uint8 *row_tags, uint32 nrows,
											  uint8 *excluded_out);

#endif
