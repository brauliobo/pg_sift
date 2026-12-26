#ifndef SIFT_COL_F2_ROOT_RS_FFI_H
#define SIFT_COL_F2_ROOT_RS_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* ---- cache.c / cache_views.c ---- */

struct SiftManifestScopeRef;

typedef struct F2RsCardKeepMetaC
{
	bool		card_built;
	bool		card_view_present;
	uint64_t	card_version;
	uint64_t	card_live_rows;
	uint32_t	card_nparts;
	uint64_t	old_manifest_version;
	uint64_t	old_total_rows;
	uint64_t	old_total_dead;
	uint64_t	old_total_bytes;
	uint64_t	new_manifest_version;
	uint64_t	new_total_rows;
	uint64_t	new_total_dead;
	uint64_t	new_total_bytes;
	uint32_t	old_npartitions;
	uint32_t	new_npartitions;
	uint32_t	new_nparts;
} F2RsCardKeepMetaC;

typedef struct F2RsPartKeyC
{
	uint64_t	part_gen;
	uint32_t	header_blk;
} F2RsPartKeyC;

typedef struct F2RsPartFpEntryC
{
	uint64_t	part_gen;
	uint32_t	header_blk;
	uint64_t	min_xid;
	uint32_t	dv_blk;
	uint64_t	dv_gen;
	uint16_t	flags;
	uint8_t		ext_flags;
} F2RsPartFpEntryC;

typedef struct F2RsPlanPartStatInC
{
	uint32_t	nparts;
	uint64_t	uncomp_raw;
	bool		has_tail;
} F2RsPlanPartStatInC;

typedef struct F2RsPlanPartStatsOutC
{
	uint64_t	nparts;
	uint64_t	uncompacted;
	uint64_t	tails;
} F2RsPlanPartStatsOutC;

extern uint32_t sift_f2rs_part_id_table_len(int32_t n);
extern void sift_f2rs_build_part_id_table(const uint64_t *part_ids, int32_t n, uint32_t *ht, uint32_t ht_len);
extern void sift_f2rs_match_reused_partlists(const uint64_t *src_pids, const uint64_t *src_gens, int32_t src_n,
											const uint32_t *src_ht, uint32_t src_ht_len, uint32_t src_mask,
											const uint64_t *new_pids, const uint64_t *new_gens, int32_t new_n,
											int32_t *match_out, bool *reused_out);
extern bool sift_f2rs_should_keep_card_view(const F2RsCardKeepMetaC *meta, const bool *reused, int32_t reused_n,
										   const F2RsPartKeyC *sampled, int32_t nsampled,
										   const F2RsPartKeyC *live, int32_t nlive,
										   uint64_t *card_ver_out);
extern void sift_f2rs_match_next_scope_maps(const bool *old_loaded, const uint16_t *old_ords, const uint64_t *old_gens, int32_t nold,
										   const uint16_t *new_ords, const uint64_t *new_gens, int32_t nnew,
										   int32_t *out_old_idx);
extern void sift_f2rs_fingerprint_plan_parts(const uint64_t *part_ids, const uint32_t *nparts_per, int32_t npartitions,
											const F2RsPartFpEntryC *parts, int32_t total_parts,
											uint64_t *parts_fp_out, uint64_t *vis_fp_out, uint64_t *visited_out);
extern uint64_t sift_f2rs_admit_directory_bytes(int32_t npartitions, int32_t nscopes, const uint32_t *nparts_per,
											   size_t snap_sz, size_t scope_ref_sz, size_t part_list_sz,
											   size_t part_entry_sz, size_t part_desc_sz);
extern int32_t sift_f2rs_scope_ord_position(const struct SiftManifestScopeRef *scopes, int32_t nscopes, int32_t ord, uint64_t *steps_out);
extern void sift_f2rs_aggregate_plan_part_stats(const F2RsPlanPartStatInC *entries, int32_t n, F2RsPlanPartStatsOutC *out);
extern const void *sift_f2rs_plan_snap_memo_get(uint64_t epoch, uint32_t spc_oid, uint32_t db_oid,
											   uint32_t rel_number, uint64_t inval, uint32_t cid);
extern void sift_f2rs_plan_snap_memo_put(uint64_t epoch, uint32_t spc_oid, uint32_t db_oid,
										uint32_t rel_number, uint64_t inval, uint32_t cid, const void *snap);

/* ---- pack.c ---- */

typedef struct F2RsPackGroupC
{
	uint64_t	part_id;
	int32_t		slots[16];
	int32_t		n;
} F2RsPackGroupC;

typedef struct F2RsPackSwapMatchC
{
	int32_t		slot_idx;
	int32_t		live_part_idx;
	uint32_t	release_blk;
} F2RsPackSwapMatchC;

extern int32_t sift_f2rs_filter_pack_cands(const uint32_t *from_blks, const uint16_t *lens, int32_t n,
										  uint32_t page_payload, int32_t *keep_out);
extern int32_t sift_f2rs_group_pack_slots(const uint64_t *part_ids, int32_t n, F2RsPackGroupC *groups_out);
extern void sift_f2rs_summarize_pack_bins(const uint16_t *lens, const int32_t *assigned, int32_t n,
										 int32_t nbins, uint32_t *used_out, int32_t *counts_out);
extern int32_t sift_f2rs_plan_next_pack_batch(const uint32_t *from_blks, int32_t total_cands,
											 const int32_t *bin_counts, int32_t nbins,
											 int32_t start_bin, int32_t start_at, int32_t *bins_used_out);
extern int32_t sift_f2rs_match_swap_cands(const uint64_t *cand_gens, const uint32_t *cand_blks,
										 const uint32_t *cand_from, int32_t ncands,
										 const int32_t *slots, int32_t nslots,
										 const uint64_t *live_gens, const uint32_t *live_blks, int32_t nlive,
										 F2RsPackSwapMatchC *matched_out);

/* ---- order.c / choices.c ---- */

typedef struct F2RsAutoCandSummaryC
{
	int16_t		hatt;
	bool		is_time;
	bool		is_entity;
	bool		is_fk;
	bool		is_unique;
	uint32_t	nn;
	uint32_t	ndv;
} F2RsAutoCandSummaryC;

extern bool sift_f2rs_ends_in_id(const char *name);
extern void sift_f2rs_sample_range_blocks(uint32_t i, uint32_t ranges, uint32_t pages,
										 uint32_t page_budget, uint32_t capacity, double tuples,
										 uint32_t *start_out, uint32_t *len_out);
extern void sift_f2rs_auto_order_pick(const F2RsAutoCandSummaryC *cands, int32_t n, uint32_t rows,
									 bool catalog_only, int32_t *entity_out, int32_t *time_out);
extern const char *sift_f2rs_encoding_label(uint16_t enc);
extern uint32_t sift_f2rs_tier_of_level(uint8_t level);
extern int32_t sift_f2rs_top_k_encodings(const uint64_t *counts, int32_t ncounts, int32_t k,
										uint16_t *enc_out, uint64_t *cnt_out);

/* ---- par.c / pin_win.c ---- */

extern size_t sift_f2rs_plan_window_bytes(size_t partdir_max_level, size_t blcksz, size_t stream_fixed);
extern uint32_t sift_f2rs_par_part_flags(bool inserts_settled, bool has_dv, bool has_pend_del, bool has_col_delta);
extern bool sift_f2rs_pin_win_note_zone(bool has_zone, int64_t min_v, int64_t max_v,
									   bool *zones_ok, int64_t *zmin, int64_t *zmax);
extern size_t sift_f2rs_pin_win_slab_cap(size_t cur_cap, size_t need);

/* ---- check_aux.c / check_chunks.c ---- */

typedef struct F2RsAuxPartC
{
	uint32_t	ngranules;
	uint16_t	ncols;
	uint16_t	nderived;
	uint32_t	derived_n[2];
	const uint8_t *dir_raw;
	const uint32_t *dict_n;
	bool		compact_vers;
} F2RsAuxPartC;

typedef void (*F2RsPushBytesFn) (void *ctx, const uint8_t *bytes, uint32_t len);

typedef struct F2RsAuxHooksC
{
	const char *(*check_vers_v2) (const uint8_t *sec, uint64_t len, uint64_t rows);
	bool		(*check_dist_packed) (const uint8_t *ref_bytes, const uint8_t *set, uint32_t len);
	bool		(*check_sketch_spec) (const uint8_t *spec_bytes, uint16_t ncols);
	bool		(*check_sketch_blob) (bool is_hll, const uint8_t *blob, uint32_t len);
	bool		(*unpack_byte_dir_gran) (bool is_soa, const uint8_t *cd_raw, const uint8_t *raw, uint32_t raw_len,
										 void *push_ctx, F2RsPushBytesFn push_fn, uint32_t *gc_out);
	bool		(*preagg_compat) (uint16_t version, uint32_t ngranules, const uint8_t *cd_raw, uint64_t *sketches_off_out);
	void		(*unpack_group_hdr) (uint16_t version, const uint8_t *raw, uint16_t *null_mask_out, int64_t *keys_out);
} F2RsAuxHooksC;

typedef struct F2RsAuxSchemaOutC
{
	int32_t		ncols;
	int32_t		nsort;
	uint16_t	sort_cols[8];
	uint8_t		sort_flags[8];
	bool		has_ids;
	uint64_t	ids_off;
} F2RsAuxSchemaOutC;

extern uint8_t sift_f2rs_chunk_val_class(uint16_t enc);
extern uint8_t sift_f2rs_check_fsst(int32_t nnonnull, int32_t checkpoint_rows,
								   const uint32_t *checkpoints, const uint32_t *offs,
								   const uint32_t *lens, uint32_t raw_bytes, uint64_t *detail_out);
extern uint8_t sift_f2rs_check_list_len(uint32_t nrows, const uint8_t *body, uint32_t body_len,
									   uint32_t layout_nelems, uint32_t max_gran_rows,
									   const uint32_t *block_elem_off);
extern uint8_t sift_f2rs_check_key_rows(uint32_t nrows, uint16_t mode, uint16_t count,
									   uint32_t npresent, const uint8_t *bitmap, uint32_t *counted_out);
extern bool sift_f2rs_check_int_zone(uint32_t z_flags, int64_t z_min, int64_t z_max,
									const int64_t *vals, int32_t nn);
extern bool sift_f2rs_check_f8_zone(uint32_t z_flags, double z_fmin, double z_fmax,
								   const double *vals, int32_t nn);
extern uint8_t sift_f2rs_check_zone_meta(uint32_t z_nnull, uint32_t z_flags, uint16_t enc,
										uint32_t nrows, uint32_t nnonnull);

/* ---- cost.c ---- */

typedef struct F2RsNativeOrderColC
{
	int16_t		attno;
	int16_t		indkey;
	int16_t		indoption;
	uint16_t	flags;
	int32_t		cell_kind;
	uint8_t		col_type;
	uint8_t		lane;
	uint8_t		col_kind;
	uint8_t		sort_flags;
	bool		path_empty;
	uint8_t		pad[3];
} F2RsNativeOrderColC;

#endif
