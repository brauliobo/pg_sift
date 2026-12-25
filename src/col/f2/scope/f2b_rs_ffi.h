/*
 * col/f2/scope/f2b_rs_ffi.h - internal C-to-Rust FFI declarations for
 * safe Rust migrations in sift-f2-scope-store.
 */
#ifndef SIFT_F2B_RS_FFI_H
#define SIFT_F2B_RS_FFI_H

#include "host_pg/ffi_pg.h"
#include "col/f2/scope/int.h"

typedef struct F2bRsLeafShapeAcc
{
	uint64		nrows, nnull, nzones, nrise;
	int64		min, max, prev;
	bool		has_range, started, present, absent;
	uint32		pad;
} F2bRsLeafShapeAcc;

typedef struct F2bRsDualExclCand
{
	int16		leaf;
	bool		is_ts;
	uint8		pad[5];
	uint64		nrows;
	uint64		nnull;
} F2bRsDualExclCand;

typedef struct F2bRsPartRunSlot
{
	uint64		part_gen;
	uint32		slot_idx;
	uint32		phys_first;
	uint32		ng;
	uint32		pad;
} F2bRsPartRunSlot;

typedef struct F2bRsParBudgetOut
{
	bool		found;
	uint8		pad[3];
	int32		nworkers;
	uint64		handoff_bytes;
	uint64		merge_handoff_bytes;
	Size		share;
	Size		merge_share;
} F2bRsParBudgetOut;

typedef struct F2bRsCowBlockRef
{
	uint32		header_blk;
	uint32		pad;
	uint64		part_gen;
} F2bRsCowBlockRef;

typedef struct F2bRsPairBtreeCand
{
	uint32		oid;
	bool		ok;
	bool		named;
	bool		has_pred;
	bool		is_unique;
} F2bRsPairBtreeCand;

/* dims.c */
extern int64 sift_rs_f2b_plan_dict_find(const char *const *strs, const uint32 *lens, uint32 n,
										const char *target, uint32 tlen);
extern void sift_rs_f2b_decode_int_dim(const int64 *vals, const bool *nulls, uint32 nr,
									   const uint16 *at, uint32 nsel, int64 *out);
extern void sift_rs_f2b_decode_dict_coded(const uint32 *codes, const bool *nulls, uint32 nr,
										  const int64 *cmap, uint32 ndict, const uint16 *at, uint32 nsel, int64 *out);
extern void sift_rs_f2b_decode_key_exists(const bool *kp, const bool *pnl, uint32 nr,
										  const uint16 *at, uint32 nsel, int64 *out);
extern uint8 sift_rs_f2b_match_flag_bits(const char *s, uint32 len, const char *const *fstr,
										 const uint32 *flen, uint8 nf);
extern void sift_rs_f2b_decode_arr_flags_coded(const uint32 *eoff, uint32 nr, const uint32 *codes,
											   const bool *cnull, uint32 ne, const uint8 *fbit, uint32 ndict,
											   const uint16 *at, uint32 nsel, int64 *out);
extern void sift_rs_f2b_decode_arr_flags_cells(const uint32 *eoff, uint32 nr, const SiftStrCell *cells,
											   uint32 ne, const char *const *fstr, const uint32 *flen, uint8 nf,
											   const uint16 *at, uint32 nsel, int64 *out);
extern SiftStatus sift_rs_f2b_list_elem_offsets(const int64 *lens, const bool *len_null,
												uint32 nr, uint32 *eoff_out, SiftErrBuf *err);
extern bool sift_rs_f2b_dim_slab_dict_exact(const uint8 *tags, uint32 nrows);
extern bool sift_rs_f2b_dim_slab_arr_exact(uint32 nrows, const uint32 *estart, const uint8 *ptags, const uint8 *etags);
extern bool sift_rs_f2b_dim_kex_selective(const uint16 *nrows, const uint32 *zflags, uint32 n);

/* ent.c & slot.c */
extern uint32 sift_rs_f2b_tail_ring_topk(const int64 *vals, const uint8 *nulls, uint32 nrows, uint32 max, SiftScopeTail *out);
extern uint32 sift_rs_f2b_dedup_nonnull_i64(const int64 *vals, const uint8 *nulls, uint32 n, int64 *out);
extern void sift_rs_f2b_scale_i64_inplace(int64 *vals, uint32 n, int64 unit);
extern bool sift_rs_f2b_has_u16_row(const uint16 *rows, uint32 n, uint32 row);
extern void sift_rs_f2b_mark_dead_flags(const uint16 *ords, uint32 nd, uint8 *flags, uint32 nrows);
extern void sift_rs_f2b_rewrite_overflow_nulls(const uint8 *orig_null, const uint8 *tags, uint32 nrows,
											   const uint16 *at, uint32 nsel, uint8 *out);
extern void sift_rs_f2b_leaf_shape_step(F2bRsLeafShapeAcc *acc, uint32 nrows, uint32 nnull,
										uint32 zflags, int64 zmin, int64 zmax);
extern uint32 sift_rs_f2b_gen_map_cap(uint32 expected);
extern uint32 sift_rs_f2b_gen_map_put(uint64 *gens, uint32 *vals, uint32 mask, uint64 gen, uint32 val);
extern bool sift_rs_f2b_gen_map_find(const uint64 *gens, const uint32 *vals, uint32 mask, uint64 gen, uint32 *val_out);
extern bool sift_rs_f2b_exact_mask(const uint32 *exc_cols, uint32 nexc, uint32 phys, uint64 *mask_out);
extern bool sift_rs_f2b_slot_bisect(const uint8 *slots_base, Size slot_stride, Size base_off, Size ng_off,
									Size phys_first_off, const int *slot_order, uint32 n, uint32 gidx,
									uint32 *slot_idx_out, uint32 *phys_g_out);
extern uint32 sift_rs_f2b_extract_replaced_rows(const uint64 *replaced, uint32 nreplaced, uint32 g,
												uint16 *out, uint32 cap);
extern bool sift_rs_f2b_match_single_day_meas(const int32 *scope_phys, uint32 nmeas,
											  const uint16 *cube_leaves, uint32 ncube_meas, int32 *out_idx);

/* build.c, build_par.c, scope.c, cur.c */
extern int16 sift_rs_f2b_select_dual_excl(const F2bRsDualExclCand *cands, uint32 n);
extern uint32 sift_rs_f2b_distinct_i64_count(const int64 *vals, uint32 n);
extern SiftStatus sift_rs_f2b_sum_part_runs_rows(const F2bRsPartRunSlot *slots, uint32 n,
												 SiftStatus (*shape_cb) (void *, uint32, uint32 *, uint64 *, SiftErrBuf *),
												 SiftStatus (*gran_cb) (void *, uint32, uint32, uint64 *, SiftErrBuf *),
												 void *cb_arg, uint64 *rows_out, SiftErrBuf *err);
extern uint64 sift_rs_f2b_apportion_pages(uint64 pages, uint32 g, uint32 ng);
extern void sift_rs_f2b_solve_par_budget(uint32 max_np, Size budget, Size held, Size slice_min,
										 Size sort_bytes, uint64 obj_limit, uint32 nkeys,
										 uint64 key_bytes_per_key, uint64 spill_blk,
										 Size base_layout_bytes, Size handoff_len_size,
										 uint64 builder_part, F2bRsParBudgetOut *out);
extern bool sift_rs_f2b_base_bins_match(bool has_meta_bins, SiftMeasMask meta_mask, const double (*meta_cuts)[2],
										SiftMeasMask base_mask, const double (*base_cuts)[2], uint32 nmeas);
extern bool sift_rs_f2b_snapshot_same(uint32 a_xmin, uint32 a_xmax, uint32 a_curcid, bool a_subovf,
									  const uint32 *a_xip, uint32 a_xcnt, const uint32 *a_subxip, int32 a_subxcnt,
									  uint32 b_xmin, uint32 b_xmax, uint32 b_curcid, bool b_subovf,
									  const uint32 *b_xip, uint32 b_xcnt, const uint32 *b_subxip, int32 b_subxcnt);
extern bool sift_rs_f2b_delta_journal_answers(bool why_ok, bool why_overflow, uint32 nraw, uint32 parked_cap, uint32 cap);

/* bridge.c, am.c, col/scope/decl.c */
extern uint64 sift_rs_f2b_part_dv_sig(uint64 part_gen, uint32 dv_blk, uint32 stream_len, uint64 dv_gen, uint64 ndead);
extern bool sift_rs_f2b_extents_overlap(const SiftExtent *extents_pairs, uint32 n, uint32 start, uint32 nblocks);
extern void sift_rs_f2b_bridge_propagate_named(const uint64 *const *old_ptrs, const uint32 *old_lens,
											   const uint64 *const *new_ptrs, const uint32 *new_lens,
											   bool *named, uint32 n, uint32 max_hops);
extern bool sift_rs_f2b_bhold_has_room(void);
extern void sift_rs_f2b_bhold_push(int32 slot);
extern void sift_rs_f2b_bhold_defer(int32 slot, uint32 subxid);
extern void sift_rs_f2b_bhold_remove(int32 slot);
extern uint32 sift_rs_f2b_bhold_drain(int32 *out, uint32 cap);
extern uint32 sift_rs_f2b_bhold_subxact(bool is_abort, uint32 my_subid, uint32 parent_subid, int32 *released_out, uint32 cap);
extern double sift_rs_f2b_stored_share(bool ready, uint64 covered_raw, uint64 base_total_rows);
extern SiftStatus sift_rs_f2b_diff_cow_superseded(const F2bRsCowBlockRef *old_spans, uint32 nold,
												  const uint32 *new_blks, uint32 nnew, uint32 invalid_blk,
												  F2bRsCowBlockRef **out_refs, uint32 *n_out, SiftErrBuf *err);
extern uint32 sift_rs_f2b_btree_memo_get(uint32 index_oid, uint32 rel_oid, int16 member, int16 key);
extern void sift_rs_f2b_btree_memo_put(uint32 slot, uint32 index_oid, uint32 index_hash, uint32 btree_hash,
									   uint32 rel_oid, int16 member, int16 key, uint32 btree_oid);
extern void sift_rs_f2b_btree_memo_inval(uint32 hashvalue);
extern int32 sift_rs_f2b_select_pair_btree(const F2bRsPairBtreeCand *cands, uint32 n, bool want_named, uint32 *oid_out);
extern int32 sift_rs_f2b_find_dup_hop(uint32 r0, int16 a0, int16 b0, uint32 r1, int16 a1, int16 b1,
									  uint32 r2, int16 a2, int16 b2);

/* build_fused.c */
extern SiftStatus sift_rs_f2b_fuse_clustering(uint32 want_flags, bool member_leads_key, uint32 nmembers,
											  uint32 nkeys, uint64 total_rows, uint64 gran_rows,
											  SiftStatus (*first_key_cb) (const void *, uint32, int64 *, SiftErrBuf *),
											  const void *cb_arg, uint32 *flags_out, SiftErrBuf *err);

/* lineage_handoff.c */
struct SiftLineageGranMap;
struct ScopeGenerationRunV3;
struct ScopePartitionV3;
struct SiftScopeGenSwap;

/* list_meas.c */
typedef struct ListEnumLeafFfi
{
	int32		phys;
	bool		is_code;
	uint8		pad[3];
	const uint32 *code;
	const bool *cnull;
	const SiftStrCell *cells;
	const uint8 *tags;
	int32		target_code[SIFT_SCOPE_LIST_ENUM_MAX];
} ListEnumLeafFfi;

extern SiftStatus sift_rs_f2b_list_fold_granule(uint32 nrows, const uint16 *at, const uint32 *eoff, uint32 nelem,
												const uint8 *ptags, const uint8 *vtags, const bool *vnull, bool is_float,
												const double *fvals, const int64 *ivals, const ListEnumLeafFfi *el, uint32 nel,
												const int32 *el_of_enum, const char *const *enum_vals, const uint32 *enum_lens,
												uint32 nenums, bool want_avg, bool want_cnt, const bool *want_enum,
												int64 *avg_meas, uint8 *avg_nl, int64 *cnt_meas, uint8 *cnt_nl,
												int64 *const *enum_meas, uint8 *const *enum_nl, SiftErrBuf *err);
extern bool sift_rs_f2b_list_slab_exact(uint32 nrows, const uint32 *estart, const uint8 *ptags, const uint8 *vtags,
										const bool *vnull, bool is_float, const double *fvals, const bool *row_ok,
										const uint8 *const *enum_tags, uint32 nenum_tags);
extern void sift_rs_f2b_list_slab_row(uint32 e0, uint32 e1, const bool *vnull, const uint8 *vtags, bool is_float,
									  const double *fvals, const int64 *ivals, uint8 kind,
									  const uint8 *enum_tags, const bool *enum_null, const char *const *enum_s,
									  const uint32 *enum_slen, const char *target_val, uint32 target_len,
									  int64 *val_out, uint8 *isnull_out);

/* over.c & over_delta.c */
typedef struct DvSigStampFfi
{
	uint64		part_gen;
	uint64		dv_gen;
	uint64		lsn;
	uint64		count;
	uint32		pages;
	uint32		pad;
} DvSigStampFfi;

extern uint32 sift_rs_f2b_rowset_run_of(const int64 *members, uint32 nrows, const uint32 *run_first, uint32 nruns, int64 member);
extern SiftStatus sift_rs_f2b_key_runs(const int64 *key_val, const uint32 *key_off, uint32 nkeys,
									   const uint32 *key_run, uint32 nkey_run,
									   const int64 *members, uint32 nrows, const uint32 *run_first, uint32 nruns,
									   const int64 *pair_changed, uint32 npair_changed, int64 key,
									   SiftStatus (*owns_cb) (void *, int64, int64, bool *, SiftErrBuf *), void *owns_arg,
									   uint32 **runs_out, uint32 *n_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_added_months(const uint32 *runs, uint32 nruns_sel, const uint32 *run_first, uint32 nruns_total,
										   const int64 *time, const uint8 *time_null, uint32 nrows,
										   int32 **months_out, uint32 *n_out, SiftErrBuf *err);
extern uint64 sift_rs_f2b_overlay_rows(uint64 object_rows);
extern uint32 sift_rs_f2b_live_granule_rows(uint32 nrows, const uint16 *gone, uint32 ngone, uint16 *live_out);
extern bool sift_rs_f2b_span_meets_scaled(SiftScopeSpan span, int64 time_min, int64 time_max, int64 unit);
extern uint8 sift_rs_f2b_slab_meas_null(bool is_null, bool has_tag, uint8 tag);
extern bool sift_rs_f2b_slab_path_exact(const uint8 *tags, uint32 nrows, SiftScopeSpan span,
										int64 time_unit, const int64 *time_vals, const bool *time_null);
extern uint64 sift_rs_f2b_cached_slab_count(uint32 nrows, SiftScopeSpan span, bool has_time,
											int64 time_min, int64 time_max, const int64 *time, const uint8 *time_null);
extern uint64 sift_rs_f2b_live_dv_sig(const DvSigStampFfi *stamps, uint32 n);

/* route.c */
struct SiftScopeRoutePart;
typedef SiftStatus (*RouteReadSecFn) (void *rel, const void *part, const void *sec, uint64 off, uint64 len, uint8 *dst, SiftErrBuf *err);
typedef SiftStatus (*RouteZstdDecompFn) (const uint8 *src, Size clen, uint8 *dst, Size rawlen, bool *ok_out, SiftErrBuf *err);
typedef uint32 (*RouteCrc32cFn) (const uint8 *data, Size len);

extern SiftStatus sift_rs_f2b_route_reader_open(void *rel, const void *part, const void *sec, uint64 sec_len,
												RouteReadSecFn read_sec, RouteZstdDecompFn zstd_decomp, RouteCrc32cFn crc32c,
												bool *ok_out, uint64 *rawlen_out, void **handle_out, SiftErrBuf *err);
extern void sift_rs_f2b_route_reader_bind(void *handle, void *rel);
extern void sift_rs_f2b_route_reader_free(void *handle);
extern SiftStatus sift_rs_f2b_route_reader_read(void *handle, uint64 off, uint64 len, uint8 *out, SiftErrBuf *err);
extern void sift_rs_f2b_route_sort_parts(struct SiftScopeRoutePart *parts, uint32 n);
extern bool sift_rs_f2b_route_mask_worth(uint64 kept, uint32 n);
extern bool sift_rs_f2b_route_time_safe(int64 unit, const bool *has_time, const int64 *mins, const int64 *maxs, uint32 n);
extern bool sift_rs_f2b_i64_in_sorted(const int64 *arr, uint32 n, int64 val);

/* sibling_preagg.c */
typedef struct SiblingMatchInFfi
{
	uint8		cd_flags;
	uint8		cd_ndims;
	uint8		cd_nmeas;
	uint8		cd_bin_meas;
	uint32		pad0;
	const uint16 *cd_dim_leaf;
	const uint8 *cd_dim_kind;
	const uint16 *cd_meas_leaf;
	const uint8 *cd_meas_kind;
	double		cd_bin_cut[2];
	int32		member_leaf;
	int32		time_leaf;
	bool		time_is_date;
	bool		has_maps;
	uint16		map_first_slot;
	int32		map_key_leaf;
	int32		map_val_leaf;
	uint16		scope_ndims;
	uint16		scope_nmeas;
	const int16 *dim_leaves;
	const uint8 *dim_kinds;
	const bool *dim_is_date;
	const int16 *meas_leaves;
	SiftMeasMask float_meas;
	SiftMeasMask map_slot_mask;
	uint32		nmap_checks;
	uint32		pad1;
	const bool *map_has_bins;
	const double (*map_bin_cuts)[2];
} SiblingMatchInFfi;

typedef struct SiblingMatchOutFfi
{
	bool		matched;
	uint8		pad0[3];
	int32		member_dim;
	int32		time_dim;
	int32		key_dim;
	int32		map_meas_idx;
	int32		dim_map[SIFT_SCOPE_DIMS_CAP];
	int32		meas_map[SIFT_SCOPE_MEAS_CAP];
	int32		meas_from_dim[SIFT_SCOPE_MEAS_CAP];
} SiblingMatchOutFfi;

extern SiftStatus sift_rs_f2b_sibling_match_cube(const SiblingMatchInFfi *inp, SiblingMatchOutFfi *out, SiftErrBuf *err);
extern int32 sift_rs_f2b_sibling_cmp_cand(uint8 a_gran, uint64 a_bytes, uint32 a_nblocks, uint32 a_ndims,
										  uint8 b_gran, uint64 b_bytes, uint32 b_nblocks, uint32 b_ndims);
extern bool sift_rs_f2b_preagg_step_gran(uint32 g, uint32 phys_hi, uint32 desc_ngranules,
										 uint32 rec_granule, uint32 rec_span, uint64 rec_nbytes,
										 uint32 rec_part_ngranules, uint32 *take_out, uint64 *bytes_out);

/* twohop.c */
struct SiftScopeSpool;
struct SiftMemTracker;
extern SiftStatus sift_rs_f2b_spool_join_via(struct SiftScopeSpool *groups, struct SiftScopeSpool *hop,
											 struct SiftScopeSpool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_spool_remap_codes(struct SiftScopeSpool **pairs_io, struct SiftMemTracker *mem,
												const uint32 *member_codes, const uint32 *key_codes, SiftErrBuf *err);

/* lineage_handoff.c full exec */
struct SiftLineageEvent;
struct SiftLineageLog;
struct SiftHandoffAffPart;
struct SiftHandoffRemap;
struct ScopeRootV3;
struct SiftScopeNewPart;

typedef struct CLineageHandoffOut
{
	bool		ok;
	bool		any_remapped;
	uint8		pad0[2];
	uint32		new_nparts;
	uint64		new_total_g;
	uint64		new_max_gen;
	uint32		nproduced_added;
	uint32		nextra_added;
	uint32		min_extra_added;
	uint32		ngen_swaps;
	uint32		nrem_retired;
	uint32		affected_count;
	uint32		runs_read;
	uint32		v3_part_dir_len;
	struct SiftScopeNewPart *extra_added;
	uint64	   *extra_added_bytes;
	uint64	   *rem_retired;
	struct SiftScopeGenSwap *gen_swaps;
	SiftScopePartMapEntry *new_parts;
	uint64	   *owners;
	uint32	   *remap;
	uint8	   *v3_part_dir_data;
} CLineageHandoffOut;

typedef SiftStatus (*LhMapHoldsFn) (const struct SiftLineageEvent *ev, const struct SiftLineageGranMap *gm,
									const void *absorbed, uint64 read_bloom, bool *ok_out, SiftErrBuf *err);
typedef SiftStatus (*LhV3FindPartFn) (const void *old, uint64 part_id, bool *found_out, uint64 *pidx_out,
									  struct ScopePartitionV3 *pdir_out, SiftErrBuf *err);
typedef SiftStatus (*LhV3RemapFn) (const void *old, const struct SiftF2PartDiff *diff, const struct SiftLineageLog *log,
								   struct SiftHandoffAffPart *aff, uint32 naff, uint32 naff_runs,
								   struct ScopeGenerationRunV3 *runs, uint64 read_bloom, bool *ok_out,
								   struct SiftHandoffRemap *out, SiftErrBuf *err);
typedef uint32 (*LhV3CrcFn) (const uint8 *buf, uint64 len);

extern SiftStatus sift_rs_f2b_lineage_plan_v3_exec(const void *old, const SiftScopeSection *part_dir,
												   const struct ScopeRootV3 *root_v3, uint32 old_nparts,
												   uint64 old_total_g, uint64 old_max_gen,
												   const struct SiftF2PartDiff *diff, const struct SiftLineageLog *log,
												   const void *absorbed, uint64 read_bloom, bool allow_extra,
												   LhMapHoldsFn map_holds_cb, LhV3FindPartFn find_part_cb,
												   LhV3RemapFn remap_cb, LhV3CrcFn crc_cb,
												   CLineageHandoffOut *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_plan_map_exec(const SiftScopeSection *partmap, const SiftScopeSection *part_owner,
													uint32 old_nparts, uint64 old_total_g, uint64 old_max_gen,
													const struct SiftF2PartDiff *diff, const struct SiftLineageLog *log,
													const void *absorbed, uint64 read_bloom, bool allow_extra,
													LhMapHoldsFn map_holds_cb, CLineageHandoffOut *out, SiftErrBuf *err);

/* sibling_preagg.c full decode & eligibility */
typedef struct PreaggGranWireFfi
{
	uint32		cell_size;
	uint32		cd_ndims;
	uint32		cd_nmeasures;
	uint32		member_dim;
	uint32		time_dim;
	uint32		key_dim;
	int32		map_meas_idx;
	uint32		scope_ndims;
	uint32		scope_nmeas;
	bool		has_maps;
	bool		has_time;
	uint8		pad0[2];
	int64		time_unit;
	SiftMeasMask float_meas;
	SiftMeasMask bin_meas;
	SiftMeasMask map_slot_mask;
	int32		dim_map[SIFT_SCOPE_DIMS_CAP];
	uint8		dim_kinds[SIFT_SCOPE_DIMS_CAP];
	int32		meas_map[SIFT_SCOPE_MEAS_CAP];
	int32		meas_from_dim[SIFT_SCOPE_MEAS_CAP];
} PreaggGranWireFfi;

extern SiftStatus sift_rs_f2b_preagg_measures_to_leaves(const uint8 *grp_bytes, uint32 grp_len,
														const int32 *meas_map, uint16 nmeas,
														SiftMeasMask float_meas, uint8 extra_zflags,
														SiftScopeLeafAgg *leaves_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_preagg_decode_gran(const uint8 *raw_cells, uint32 ncells,
												 const PreaggGranWireFfi *wire,
												 const int64 *const *dim_codes, const uint32 *dim_lens,
												 const int16 *key_to_slot, uint32 key_n,
												 bool *ok_out, SiftScopePreaggCell **cells_out,
												 uint32 *ncells_out, SiftErrBuf *err);
extern bool sift_rs_f2b_sibling_scope_eligible(int32 excl_leaf, bool has_mem, uint8 ndsets, uint16 nlist_meas,
											   SiftMeasMask path_meas, SiftMeasMask bin_meas, uint16 scope_nmeas,
											   const uint8 *dim_kinds, uint16 ndims, int32 ncols,
											   const int32 *col_parents, const uint16 *map_val_leaves,
											   const uint16 *map_key_leaves, const uint16 *map_slots, uint16 nmaps,
											   bool *has_maps_out, int32 *map_group_out, int32 *map_key_out,
											   int32 *map_val_out, SiftMeasMask *map_mask_out);

/* list_meas.c full exec */
typedef struct ListColMetaFfi
{
	int32		parent;
	uint32		flags;
	uint8		kind;
	uint8		store;
	uint8		col_type;
	bool		is_map_key;
	bool		kept;
	bool		selected;
	bool		has_cut;
	uint8		pad0;
	double		bin_cut[2];
} ListColMetaFfi;

typedef struct ListP1ColFfi
{
	bool		dict_overflow;
	bool		has_exc;
	uint8		pad0[2];
	uint32		dict_n;
	const uint64 *dict_freq;
	const char *const *dict_str;
	const uint32 *dict_len;
} ListP1ColFfi;

typedef void (*ListEnumAddFn) (void *add_ctx, uint32 cand_idx, const char *s, uint32 len);
typedef SiftStatus (*ListScanPartCb) (void *ctx, uint32 part_idx, uint16 parent_leaf, uint16 val_leaf,
									  const uint16 *cand_leaves, uint32 ncands, bool *cand_bad, bool *cand_exact,
									  void *add_ctx, ListEnumAddFn add_fn, SiftErrBuf *err);

extern bool sift_rs_f2b_list_value_leaf(const ListColMetaFfi *cols, uint32 ncols, int32 leaf);
extern bool sift_rs_f2b_lists_possible(bool has_parent, uint16 cur_nmeas, const ListColMetaFfi *cols, uint32 ncols);
extern bool sift_rs_f2b_list_reads(bool has_parent, const ListColMetaFfi *cols, uint32 ncols, int32 leaf);
extern bool sift_rs_f2b_lists_validate_bind(const ListColMetaFfi *cols, uint32 ncols, uint16 base_nmeas,
											const SiftScopeListMeasures *lists);
extern bool sift_rs_f2b_lists_buckets_match(bool has_parent, const ListColMetaFfi *cols, uint32 ncols,
											uint16 base_nmeas, uint16 map_n, const SiftScopeListMeasures *lists);
extern SiftStatus sift_rs_f2b_lists_from_p1(bool has_parent, uint16 base_nmeas, const ListColMetaFfi *cols,
											uint32 ncols, const ListP1ColFfi *p1_cols, uint32 np1,
											SiftScopeListMeasures *lists_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lists_infer(bool has_parent, uint16 base_nmeas, uint32 nparts,
										  const ListColMetaFfi *cols, uint32 ncols, void *scan_ctx,
										  ListScanPartCb scan_cb, SiftScopeListMeasures *lists_out, SiftErrBuf *err);
extern void sift_rs_f2b_list_plan_decode_enums(const SiftScopeListMeasure *m, SiftMeasMask list_mask,
											   uint16 *unique_out, int32 *el_of_enum_out, int32 *nel_out);
extern bool sift_rs_f2b_list_find_slot(const SiftScopeListMeasures *lists, uint16 slot,
									   int32 *entry_idx_out, uint8 *kind_out, int32 *enum_idx_out);
extern SiftMeasMask sift_rs_f2b_list_entry_mask(const SiftScopeListMeasure *m);

/* over.c, over_delta.c, route.c rowset/cache/probe exec */
struct SiftF2ScopeRowSet;
struct SiftSlabCacheEntry;
struct SiftDvDeltaEntry;

typedef SiftStatus (*SlabOwnsAnyFn) (void *arg, int64 member, bool *owns_out, SiftErrBuf *err);
typedef SiftStatus (*RouteEditedOwnsFn) (void *ctx, int64 member, const int64 *skeys, uint32 nkeys, bool *hit_out, SiftErrBuf *err);
typedef SiftStatus (*RouteCkptLookupFn) (void *ctx, int64 member, int64 *buf, uint32 cap, uint32 *got_out, SiftErrBuf *err);

extern SiftStatus sift_rs_f2b_rowset_room(struct SiftF2ScopeRowSet *a, uint32 extra, bool has_time,
										  uint32 nrings, uint16 ndims, uint16 nmeas, SiftErrBuf *err);
extern void sift_rs_f2b_rowset_put_rows(struct SiftF2ScopeRowSet *a, const SiftScopeRows *r,
										const uint16 *rows_arr, uint32 n, uint32 single_i, uint32 single_row,
										uint32 nrings, uint16 ndims, uint16 nmeas);
extern SiftStatus sift_rs_f2b_rowset_finish_cols(struct SiftF2ScopeRowSet *a, uint32 nrings, uint16 ndims,
												 uint16 nmeas, uint8 dset_filter_meas_p1, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_rowset_copy_cached_part(struct SiftF2ScopeRowSet *a, const struct SiftSlabCacheEntry *c,
													  int32 slot, bool has_time, uint32 nrings, uint16 ndims,
													  uint16 nmeas, SiftErrBuf *err);
extern void sift_rs_f2b_rowset_to_cache_entry(const struct SiftF2ScopeRowSet *a, uint32 at, uint8 nrings,
											  struct SiftSlabCacheEntry *out);
extern SiftStatus sift_rs_f2b_rowset_append_cached_slab(struct SiftF2ScopeRowSet *a, const struct SiftSlabCacheEntry *c,
														uint32 cidx, uint32 matched, SiftScopeSpan span,
														SlabOwnsAnyFn owns_cb, void *owns_arg, bool has_time,
														uint32 nrings, uint16 ndims, uint16 nmeas, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_slab_entry_alloc(struct SiftSlabCacheEntry *val, uint32 cap, bool has_time,
											   uint32 nrings, uint16 ndims, uint16 nbase, SiftErrBuf *err);
extern void sift_rs_f2b_slab_entry_free(struct SiftSlabCacheEntry *val, uint32 nrings, uint16 ndims, uint16 nbase);
extern SiftStatus sift_rs_f2b_dv_entry_alloc(struct SiftDvDeltaEntry *out, uint32 total, bool retain_selection,
											 SiftScopeNeedMask need, SiftErrBuf *err);
extern bool sift_rs_f2b_match_slab_tids(const uint64 *want_tids, uint32 nwant, const uint64 *rb_tids,
										uint32 nrb, uint32 *at_out, uint64 *missing_tid_out);
extern bool sift_rs_f2b_entry_meets_span(SiftScopeSpan span, int32 time_leaf, int64 time_unit,
										 int16 time_col0, int16 time_col1, uint32 entry_flags,
										 uint32 has_time0_flag, uint32 has_time1_flag,
										 uint32 dirty_time0_flag, uint32 dirty_time1_flag,
										 int64 time_min0, int64 time_max0, int64 time_min1, int64 time_max1,
										 bool has_col_delta, uint32 cd_flags);
extern SiftStatus sift_rs_f2b_route_probe_members(const int64 *keys, uint32 nkeys, const int64 *changed,
												  uint32 nchanged, const int64 *members, uint32 nmembers,
												  void *cb_ctx, RouteEditedOwnsFn edited_cb,
												  RouteCkptLookupFn ckpt_cb, bool *keep_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_route_collect_members(const int64 *vals, const bool *nulls, uint32 n,
													int64 **out_ptr, uint32 *out_n, SiftErrBuf *err);

/* dims.c, slot.c, ent.c exec */
typedef struct DimColMetaFfi
{
	int32		parent;
	uint32		flags;
	uint16		lanes;
	uint16		lane;
	uint8		parent_kind;
	uint8		kind;
	uint8		store;
	uint8		col_type;
	bool		is_present;
	bool		is_map_key;
	bool		has_path;
	bool		is_jkey;
	bool		is_key_order;
	bool		kept;
	bool		plain_leaf;
	bool		inexact;
	bool		present;
	bool		absent;
	uint8		pad0[6];
} DimColMetaFfi;

typedef SiftStatus (*EntOwnsFn) (void *arg, int64 member, int64 key, bool *owns_out, SiftErrBuf *err);

extern bool sift_rs_f2b_dim_zones(const DimColMetaFfi *col, int32 leaf, int32 member_leaf, int32 time_leaf,
								  bool explicit_dims, bool in_explicit);
extern bool sift_rs_f2b_dim_reads(const DimColMetaFfi *col, bool has_key_leaf_array);
extern bool sift_rs_f2b_dims_validate_explicit(const DimColMetaFfi *cols, uint32 ncols,
											   const int32 *explicit_leaves, uint32 nexplicit);
extern bool sift_rs_f2b_single_day_time(uint32 zflags, uint32 nnull, int64 zmin, int64 zmax, int64 time_unit,
										int64 *tmin_out, int64 *tmax_out, int32 *day_out, int32 *month_out);
extern void sift_rs_f2b_slot_plan_project(uint64 base_off, uint32 nchunks, const uint32 *chunk_offs,
										   const uint32 *chunk_lens, const uint16 *chunk_flags,
										   const bool *have_chunk, bool *want, SiftByteRange *ranges_out,
										   int32 *n_out, Size *bytes_out);
extern int32 sift_rs_f2b_plan_header_batch(uint64 sec_off, uint32 hdrlen, uint32 max_count, Size room,
										   const uint64 *data_offs, const uint32 *data_lens, const bool *fits,
										   SiftByteRange *ranges_out, uint32 *n_out);
extern void sift_rs_f2b_project_want_base(bool *want, uint32 ncols, int32 member_leaf, int32 time_leaf,
										  int32 excl_phys, bool need_member, bool need_time, bool need_meas,
										  SiftMeasMask meas_mask, const int32 *base_meas_leaves, uint32 nbase_meas,
										  const int32 *ring_leaves, uint32 nextra_rings, uint8 want_extra);
extern SiftStatus sift_rs_f2b_ent_scan_stride(uint32 gidx, uint32 stride, bool impure, int64 key, uint32 n,
											  const int64 *times, const uint8 *time_null, const uint8 *excluded,
											  const uint16 *dead, uint32 ndead, const int64 *members,
											  const uint8 *member_null, EntOwnsFn owns_cb, void *owns_arg,
											  SiftScopeNewest *out, uint32 *n_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_ent_scan_ring(uint32 gidx, bool impure, int64 key, int64 lo, int64 hi, uint32 n,
											const int64 *vals, const uint8 *val_null, const uint8 *excluded,
											const uint16 *gone, uint32 ngone, const int64 *members,
											const uint8 *member_null, EntOwnsFn owns_cb, void *owns_arg,
											SiftScopeNewest *out, uint32 *n_out, SiftErrBuf *err);
extern uint32 sift_rs_f2b_select_granule_cube_rows(uint32 n, int32 month, const uint8 *excluded,
												   const int64 *times, const uint8 *time_null, uint32 *out_rows);
extern void sift_rs_f2b_scale_tstrides_inplace(uint8 *base, uint32 n, Size stride_bytes, Size min_off,
											   Size max_off, int64 unit);
extern SiftStatus sift_rs_f2b_gather_dead_rows(const SiftScopeRows *all, const uint16 *ords, uint32 nd,
											   bool few, uint16 ndims, uint16 nmeas, SiftScopeRows **out_ptr,
											   SiftErrBuf *err);

/* refresh.c helpers */
extern bool sift_rs_f2b_restamp_parse_trailer(const uint8 *trailer, uint32 *nsec_out, uint64 *dir_off_out);
extern bool sift_rs_f2b_restamp_find_hdr(const uint8 *dir_bytes, uint32 nsec, uint64 min_hdr_len, uint64 *hdr_off_out);
extern uint64 sift_rs_f2b_storage_refresh_cap(uint64 cap, uint64 pub_cost);
extern uint32 sift_rs_f2b_maint_lru_slots(Size room, Size chunk_bytes, uint32 max_slots);
extern bool sift_rs_f2b_rebuild_smaller_precheck(uint64 reread, uint64 live);

/* ctree_open, fast_flip, mpost v3 extract */
struct ScopeChunkTreeHdr;
struct ScopeChunkReader;
struct F2bFlipSpan;

extern bool sift_rs_f2b_ctree_validate_hdr(const uint8 *first, uint64 packed_len, bool has_cow, uint32 nextents,
										   struct ScopeChunkTreeHdr *hdr_out, uint32 *nspans_out);
extern SiftStatus sift_rs_f2b_ctree_populate_reader(struct ScopeChunkReader *r, const uint8 *hbuf, uint32 nspans,
													uint64 packed_len, bool has_cow, bool *ok_out, SiftErrBuf *err);
extern bool sift_rs_f2b_fast_flip_inplace_check(const struct ScopeChunkReader *r, uint64 sec_off, uint64 sec_len,
												bool sec_inline, bool part_inline, uint32 total_extents,
												uint64 stream_bytes, uint32 new_len, uint64 *hsp_out);
extern bool sift_rs_f2b_fast_flip_find_hdr(const uint8 *hraw, uint32 hraw_len, uint64 hot_hdr_start,
										   uint64 dict_start, uint64 tail_start, uint64 rawlen,
										   uint64 min_hdr_len, uint64 *off_out);
extern SiftStatus sift_rs_f2b_fast_flip_build_plan(const struct ScopeChunkReader *r, uint32 hlz4_len,
												   uint32 new_hot_hdr_crc, uint8 **pfx_out, uint64 *pfx_len_out,
												   struct F2bFlipSpan *spans_out, int32 *nspans_out,
												   uint64 *total_pos_out, bool *ok_out, SiftErrBuf *err);
extern bool sift_rs_f2b_mpost_extract_v3(const uint8 *v3_data, uint32 v3_len, uint32 new_nparts,
										 SiftScopePartMapEntry *parts_out, uint64 *owners_out);
extern bool sift_rs_f2b_handoff_gen_stays(const struct SiftScopeGenSwap *swaps, uint32 nswaps, uint64 gen_id);

/* cur.c, am.c, scope.c, bridge.c state machines */
typedef SiftStatus (*BridgeCovLookupFn) (void *ctx, uint64 gen_id, bool *found_out, uint64 *old_gens_out,
										 uint64 *old_rows_out, uint32 *nold_out, uint64 *new_gens_out,
										 uint32 *nnew_out, SiftErrBuf *err);

extern bool sift_rs_f2b_watermark_ahead(RelFileLocator loc, uint64 gen_id, const uint8 *meta_stamps_24, uint32 nj);
extern void sift_rs_f2b_watermark_resolve(RelFileLocator loc, uint64 gen_id, const uint8 *meta_stamps_24,
										  uint32 nj, uint8 *out_stamps_16);
extern void sift_rs_f2b_watermark_set(RelFileLocator loc, uint64 gen_id, const uint8 *stamps_16);
extern void sift_rs_f2b_range_resume_record(RelFileLocator loc, int32 ord, uint64 gen_id, int64 after_member,
											bool has_stamps, const uint8 *stamps_16);
extern void sift_rs_f2b_range_resume_clear(RelFileLocator loc, int32 ord);
extern bool sift_rs_f2b_range_resume_match(RelFileLocator loc, int32 ord, uint64 meta_gen,
										   int64 *start_member_out, uint8 *stamps_16_out);
extern void sift_rs_f2b_range_resume_invalidate(void);
extern uint32 sift_rs_f2b_cur_filter_edits(int64 *keys, const bool *kept, uint32 n, uint32 nkeys_filter);
extern bool sift_rs_f2b_am_root_cache_get(RelFileLocator loc, BlockNumber link_blk, uint32 nlinks, uint64 link_gen,
										  uint8 *header_out, Size hdr_len, uint8 *root_out, Size root_len, bool *found_out);
extern void sift_rs_f2b_am_root_cache_put(RelFileLocator loc, BlockNumber link_blk, uint32 nlinks, uint64 link_gen,
										  bool found, const uint8 *header, Size hdr_len, const uint8 *root, Size root_len);
extern void sift_rs_f2b_layout_apply_base_bins(uint32 base_nmeas, bool has_base_bins, SiftMeasMask meta_bin_meas,
											   const double (*meta_bin_cuts)[2], SiftMeasMask *cfg_bin_meas,
											   double (*cfg_bin_cuts)[2]);
extern SiftStatus sift_rs_f2b_bridge_coverage_walk(const uint64 *retired, uint32 nretired, const uint64 *live_gens,
												   uint32 nlive, const uint64 *named_gens, uint32 nnamed,
												   uint32 max_hops, void *ctx, BridgeCovLookupFn lookup_cb,
												   uint64 **covered_out, uint32 *ncovered_out, uint64 *unnamed_rows_out,
												   bool *ok_out, SiftErrBuf *err);

/* hooks_exec_ffi: map measures, handoff L1/L0, dims P1, lineage, fast-flip fill, impact, slice budget */
struct SiftScopeMapMeasure;
struct SiftStrCell;
struct SiftScopeL1Node;
struct SiftP1ScopeCol;
struct SiftDimCand;
struct SiftLineageEvent;
struct SiftLineageLogHdr;
struct SiftScopeImpactPlan;

typedef struct FlipFillOpC
{
	uint8		kind;
	uint8		pad[7];
	uint64		src_off;
	uint64		dst_off;
	uint64		len;
} FlipFillOpC;

typedef struct ImpactPartInfoC
{
	uint64		part_gen;
	uint32		ngranules;
	uint32		dirty_granules;
	uint64		nrows;
	uint64		ndead;
	uint64		nbytes;
	bool		has_col_delta;
	uint8		pad[7];
} ImpactPartInfoC;

typedef struct InputSliceAccC
{
	uint64		rows;
	uint64		pages;
	uint64		max_gen;
	uint32		granules;
	uint32		ndistinct_parts;
	uint64		first_part_id;
	uint64		last_part_id;
	bool		multi_part_ids;
	uint8		pad[7];
} InputSliceAccC;

extern void sift_rs_f2b_mm_rank_finalize(const struct SiftScopeMapMeasure *items_m, const uint64 *items_cnt,
										 uint32 nitems, const uint16 *pre_inexact, uint32 npre, uint16 base_nmeas,
										 bool allow_spare, const bool *leaf_has_cut, const double (*leaf_cuts)[2],
										 uint32 nleaves, struct SiftScopeMapMeasure *out_entries, uint16 *out_n,
										 uint16 *out_built_n);
extern bool sift_rs_f2b_mm_raw_add_granule(uint8 (*keys)[64], uint32 *lens, uint64 *cnts, uint32 *n_io,
										   const struct SiftStrCell *cells, uint32 ne);
extern bool sift_rs_f2b_mm_key_append(struct SiftScopeMapMeasure *entries, uint16 *n_io, double (*slot_cuts)[2],
									  const struct SiftScopeMapMeasure *rep, const uint8 *key_ptr, uint32 key_len,
									  bool allow_append);
extern SiftStatus sift_rs_f2b_handoff_patch_l1_node(struct SiftScopeL1Node *node, uint8 *blk, uint32 blk_len,
													uint32 orig_slen, uint32 orig_ref_len, uint64 at,
													uint32 *hi_out, bool *is64_out, SiftErrBuf *err);
extern void sift_rs_f2b_handoff_remap_l0_slices(uint8 *entries, uint32 nentries, const uint32 *remap, uint32 nremap);
extern SiftStatus sift_rs_f2b_dims_from_p1_select(const DimColMetaFfi *cols, const struct SiftP1ScopeCol *p1_cols,
												  const uint64 *non_null, uint32 ncols, uint64 total_rows,
												  int32 member_leaf, int32 time_leaf, int32 excl_leaf,
												  struct SiftDimCand *out_cands, uint32 *out_n, SiftErrBuf *err);
extern bool sift_rs_f2b_lineage_eval_folded(const uint64 *retired, uint32 nret,
										    const struct SiftLineageEvent *events, uint32 nev,
										    uint32 flag_mask, bool count_rows, uint64 *rows_out);
extern bool sift_rs_f2b_lineage_eval_lossless(const uint64 *retired, uint32 nret, const uint64 *added, uint32 nadd,
												 const uint32 *xform_flags, const uint32 *xform_src_offs,
												 const uint32 *xform_src_lens, const uint64 *xform_srcs,
												 uint32 nxform, uint32 nxform_srcs, uint32 xform_bad_mask,
												 const struct SiftLineageEvent *legacy_events, uint32 nlegacy,
												 uint32 legacy_bad_mask);
extern SiftStatus sift_rs_f2b_lineage_prune_encode(const uint64 *named, uint32 nnamed,
												   const struct SiftLineageLogHdr *hdr,
												   const struct SiftLineageEvent *events, uint32 nev,
												   uint8 **buf_out, uint32 *len_out, uint32 *kept_out,
												   SiftErrBuf *err);
extern bool sift_rs_f2b_fast_flip_fill_plan(uint64 mlen, uint64 hlen, const struct F2bFlipSpan *spans, uint32 nspans,
											int32 *cur_io, uint64 off, uint64 len, FlipFillOpC *ops_out,
											uint32 max_ops, uint32 *nops_out, uint64 *bad_off_out);
extern void sift_rs_f2b_impact_base(const uint64 *all_added, uint32 nall, const uint64 *dirty_added, uint32 ndirty,
									const ImpactPartInfoC *parts, uint32 nparts, bool have_handoff, uint32 nretired,
									bool any_col_delta, uint64 meta_part_dir_len, uint64 meta_hdr_bytes,
									uint64 ledger_first_nbytes, struct SiftScopeImpactPlan *out);
extern void sift_rs_f2b_impact_pair(struct SiftScopeImpactPlan *out, uint8 kind, uint32 changed_n, uint32 ocr_nchunks,
									uint32 marked_dirty_chunks, uint64 marked_est_bytes, uint32 ndirty_keys,
									uint32 meta_nkeys, uint64 total_linked_rows, uint64 total_derived_bytes);
extern uint32 sift_rs_f2b_input_slice_take(const uint64 *nbytes, uint32 nparts, uint64 blcksz, uint64 cap,
										   uint64 *bytes_out);
extern uint32 sift_rs_f2b_input_slice_accum(InputSliceAccC *acc, uint64 part_gen, uint64 nrows, uint64 nbytes,
											uint32 ngranules, uint64 part_id, uint64 page_payload);

/* hooks_exec2_ffi: absorb, cow extents/root, v3 scan, pair pages/patch, member batch, readiness/tail */
struct SiftScopeAbsorbedCell;
struct ScopeChunkExtent;
struct ScopePartitionV3;
struct SiftScopeMemberKey;

typedef struct V3ManifestItemC
{
	uint64		part_id;
	uint64		manifest_gen;
	uint64		total_rows;
	uint32		nparts;
	bool		at_watermark;
	uint8		pad[3];
} V3ManifestItemC;

typedef struct V3ReadBatchC
{
	uint64		runs_off;
	uint32		runs_cnt;
	uint32		pad;
} V3ReadBatchC;

extern uint32 sift_rs_f2b_absorb_fresh_rows(const uint16 *dg_rows, const bool *dg_settled, uint32 ndg,
											const uint16 *absorbed_old, uint32 na, bool inject_live,
											uint16 *out_rows);
extern bool sift_rs_f2b_verify_absorbed_subset(const uint16 *absorbed, uint32 na, const uint16 *dg_rows,
											   uint32 ndg, uint16 *bad_row_out);
extern SiftStatus sift_rs_f2b_diff_absorbed_cells(const struct SiftScopeAbsorbedCell *old_cells, uint32 nold,
												  const struct SiftScopeAbsorbedCell *new_cells, uint32 nnew,
												  uint64 **moved_out, uint32 *nmoved_out, SiftErrBuf *err);
extern bool sift_rs_f2b_plain_meas_leaf(int32 leaf, int32 member_leaf, int32 time_leaf, int32 excl_leaf,
										const int32 *ring_leaves, uint32 nrings, const int32 *dim_leaves, uint32 ndims);
extern SiftStatus sift_rs_f2b_cow_unretained_extents(const struct ScopeChunkExtent *extents, uint32 nextents,
													 const struct ScopeChunkExtent *keep, uint32 nkeep,
													 bool owned_only, uint64 owner_gen, uint64 part_gen,
													 uint64 first_gen, uint32 **idx_out, uint32 *nidx_out,
													 SiftErrBuf *err);
extern uint8 sift_rs_f2b_cow_validate_root_hdr(uint32 magic, uint32 expected_magic, uint32 nextents,
											   uint32 min_ext, uint32 max_ext, uint64 first_gen, uint64 owner_gen,
											   uint64 hdr_bytes, uint64 ext_bytes, uint64 sec_len);
extern SiftStatus sift_rs_f2b_v3_scan_plan(const struct ScopePartitionV3 *pdirs, uint32 npd,
										   const V3ManifestItemC *mr, uint32 nmr, const uint64 *force_pids,
										   uint32 nfp, bool l2_only, uint64 max_part_gen, bool *mr_dirty_out,
										   V3ReadBatchC **batches_out, uint32 *nbatches_out, uint32 *total_runs_out,
										   uint32 *dirty_parts_out, uint32 *skipped_parts_out, uint32 *dirty_nman_out,
										   uint64 *skipped_rows_out, uint64 *skipped_nparts_out, SiftErrBuf *err);
extern uint32 sift_rs_f2b_sort_dedup_mkeys(struct SiftScopeMemberKey *pairs, uint32 n);
extern uint64 sift_rs_f2b_obj_from_meta_flat(const int64 *live_members, uint32 nmembers, const uint64 *live_offsets,
											 const uint32 *live_ords, uint64 npairs, const int64 *live_keys,
											 uint32 nkeys, const int64 *changed_sorted, uint32 nchanged,
											 const struct SiftScopeMemberKey *old_pairs, uint32 nold_pairs,
											 struct SiftScopeMemberKey *flat_out);
extern void sift_rs_f2b_pair_pages_layout(uint32 nmembers, uint32 fan, int32 *top_out, uint32 *cnt_out, uint64 *base_out);
extern void sift_rs_f2b_pair_share_stats(const uint64 *offsets, uint32 nmembers, const uint32 *ords, uint64 npairs,
										 uint32 *nsingle_out, bool *repeat_out);
extern uint32 sift_rs_f2b_match_member_batch(const int64 *members_query, uint32 nquery, const int64 *r_member,
											 const uint8 *r_member_null, const uint8 *r_excluded, uint32 nrows,
											 const uint16 *gone_sorted, uint32 ngone, int64 *sm_out, uint16 *rw_out,
											 uint16 *ow_out);
extern bool sift_rs_f2b_readiness_retired(const uint64 *live_gens, uint32 nlive, const uint64 *meta_gens,
										  uint32 nmeta, int32 npartitions, uint64 *ret_out, uint32 *nret_out);

#include "col/f2/scope/f2b_rs_plan_ffi.h"

#endif
