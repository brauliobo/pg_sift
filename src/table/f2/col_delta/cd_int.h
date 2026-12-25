/*
 * table/f2/col_delta/cd_int.h - Internal C declarations for Rust FFI helpers
 * shared across the col_delta PG bridge files.
 */
#ifndef SIFT_TBL_F2_COL_DELTA_INT_H
#define SIFT_TBL_F2_COL_DELTA_INT_H

#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"
#include "table/f2/col_delta/fold_store.h"

struct SiftGranuleColDigest;

/* ---- `flip4_table_f2::cd_disk_ffi` safe-Rust disk directory writer ---- */
typedef struct CDiskOpArg
{
	BlockNumber blk, next_blk;
	uint32		u32_a, u32_b;
	uint64		u64_a, u64_b, u64_c;
	int			i32_a;
	bool		flag_a, flag_b;
	const char *page_out;
	const SiftXlCddirAppend *xl;
	const SiftXlCddirNewHdr *nh;
	const SiftColDeltaDirEntry *ents;
	const SiftCdCoverage *cov;
	const BlockNumber *blks;
} CDiskOpArg;

extern SiftStatus sift_rs_disk_dir_add(void *ctx, Relation rel,
									   SiftStatus (*op_fn) (void *, int, CDiskOpArg *, SiftErrBuf *),
									   uint32 part_id, bool is_index, BlockNumber dh,
									   const BlockNumber *blks, const SiftColDeltaBatch *parts, int n,
									   const BlockNumber *alloc_blks, int nalloc, bool has_capture,
									   BlockNumber tail_blk, BlockNumber *head_out, SiftErrBuf *err);
extern bool sift_rs_cddir_promote_fits_v2(int npages, uint32 ncov);
extern void sift_rs_cddir_cov_page_init_payload(char *page, BlockNumber next_dir_blk, uint32 pages_before, uint32 part_id);

typedef struct CPointRecInfo
{
	uint64		part_gen;
	uint32		granule_id;
	uint16		row_ordinal;
	uint16		pad;
	uint64		move_tid;
} CPointRecInfo;

typedef struct CVisitPageStats
{
	uint64		records;
	uint64		batches_skipped;
	uint64		granule_records;
} CVisitPageStats;

extern SiftStatus sift_rs_cdc_page_recs_extract(const char *page, int idx, uint32 skip, uint32 count,
												uint8 **recs_out, uint32 **offs_out, uint32 *n_out, SiftErrBuf *err);
extern bool sift_rs_cdc_decode_col_attnums(const uint8 *rec, uint16 rec_bytes, uint8 ncols, int16 *out);
extern SiftStatus sift_rs_cdp_scan_page_postings(const char *page, CPointRecInfo **out, uint32 *n_out, SiftErrBuf *err);
extern SiftStatus sift_rs_cdp_visit_page(const char *pg, bool rev, SiftColDeltaTarget *t, const void *ops,
										 SiftColDeltaCollector *col,
										 SiftStatus (*vis_try) (const void *, TransactionId, CommandId, bool *, SiftErrBuf *),
										 SiftStatus (*collect_try) (SiftColDeltaCollector *, const uint8 *, const SiftColDeltaEntryHdr *, SiftErrBuf *),
										 CVisitPageStats *stats_out, SiftErrBuf *err);
extern void sift_rs_decode_head_mask_page(const char *page, bool is_dir, uint32 *used_out, uint32 *magic_out,
										  uint16 *ver_out, uint16 *flags_out, uint32 *count_out, uint32 *mask_out);
extern void sift_rs_decode_head_page_stamp(const char *page, uint64 *gen_out, uint64 *lsn_out, uint32 *used_out, uint32 *crc_out);
extern void sift_rs_decode_cd_page_prev_xids(const char *page, BlockNumber *prev_out, uint64 *lo_out, uint64 *hi_out);
extern uint8 sift_rs_time_col_flags_for_att(int attno, int time_col0_attno, int time_col1_attno);
extern bool sift_rs_point_tail_cache_hit(bool cacheable, uint64 cached_ver, uint64 cached_gen, uint64 cached_part_id,
										 uint64 cached_appends, BlockNumber cached_tail_blk,
										 uint64 ver, uint64 gen_id, uint64 part_id, uint64 appends, BlockNumber tail_blk);

/* ---- `flip4_table_f2::cd_bridge` safe-Rust helpers ---- */
extern void sift_rs_cddir_apply_tail_anchor(SiftColDeltaAnchor *anchor, BlockNumber dblk, uint32 ntot,
											uint16 rec_flags, uint64 rec_min_xid, uint64 rec_max_xid);
extern uint32 sift_rs_cd_page_append_room(uint16 page_flags, uint32 page_used);
extern bool sift_rs_disk_new_page_data_alloc(bool is_index, uint64 total_bytes, uint16 depth, bool meta_has_spare);
extern SiftStatus sift_rs_cdf_stage_by_part_blocks(SiftColDeltaStage *cd, bool pressure, bool serializable,
												   int **ord_out, int *nlive_out, BlockNumber **pages_out,
												   int *npages_out, SiftErrBuf *err);
extern bool sift_rs_cdf_run_fast_check(const SiftColDeltaStage *cd, const int *ord, int lo, int hi, uint64 manifest_gen);
extern bool sift_rs_cdf_run_gens_in(const SiftColDeltaStage *cd, const int *ord, int lo, int hi, const uint64 *live_gens, int nlive);
extern SiftStatus sift_rs_cdf_build_batch(const SiftColDeltaStage *cd, const int *ord, int lo, int hi, uint64 next_fxid,
										  SiftColDeltaBatch *batch, SiftErrBuf *err);
extern SiftStatus sift_rs_cdf_release_run(SiftColDeltaStage *cd, const int *ord, int lo, int hi, SiftErrBuf *err);
extern SiftStatus sift_rs_cdf_split_fallback(SiftColDeltaStage *cd, const int *ord, int lo, int hi, uint32 rem,
											 int *sp_out, SiftErrBuf *err);
extern SiftStatus sift_rs_cddir_chain_read_full(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader,
												const SiftColDeltaPrune *prune, SiftColDeltaChain *out,
												const char **why_out, SiftErrBuf *err);
extern void sift_rs_fold_apply_row_tids(const SiftColDeltaGranMap *gm, uint64 *tids, uint32 n);
extern SiftColDeltaReason sift_rs_cdi_admit_plan(int live_attrs, bool row_in_part, bool after_update_triggers,
												 int nchanged, bool hits_index, bool hits_protected, bool overflow,
												 const SiftColDeltaCol *cols, uint32 chain_pages,
												 const SiftColDeltaStage *stg, uint64 part_id, uint64 page_room);
extern SiftStatus sift_rs_mc_collect_page(BlockNumber blk, const char *pg, uint32 from, uint64 spg, uint64 rpg,
										  uint32 rng, uint32 g, uint32 sg, const void *sk_fn, void *sk_ctx,
										  SiftColDeltaCollector *c, SiftColDeltaCollector *tail, const void *ops,
										  const void *tail_ops, const void *for_gen_fn, void *for_gen_ctx,
										  char **cut_pg_io, BlockNumber *cut_blk_io, uint32 *cut_used_io,
										  bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_fold_idx_gran_build(SiftColDeltaFoldIdx *x, int gen_idx, uint32 granule_id, uint32 win_hi,
											  int npages, uint32 nrecords, bool tid_remap_only,
											  SiftStatus (*page_read_try) (void *, void *, int, uint32 *, uint32 *, const char **, SiftErrBuf *),
											  void *page_fn, void *page_ctx,
											  SiftStatus (*collect_rec_try) (SiftColDeltaCollector *, const uint8 *, const SiftColDeltaEntryHdr *, SiftErrBuf *),
											  const SiftColDeltaGranMap **gm_out, SiftErrBuf *err);
extern SiftStatus sift_rs_watch_read_run(BlockNumber manifest_blk, uint64 manifest_gen, BlockNumber tail_blk,
										 const SiftColDeltaAnchor *anchor, const SiftColDeltaDirEntry *entries,
										 const SiftColDeltaWatch *w, const SiftColDeltaPrune *prune,
										 const SiftColDeltaPageReader *reader,
										 SiftStatus (*read_page_try) (const SiftColDeltaPageReader *, BlockNumber, char *, const char **, SiftErrBuf *),
										 SiftStatus (*visit_try) (void *, void *, BlockNumber, const char *, uint32, bool *, SiftErrBuf *),
										 void *visit_fn, void *visit_arg, SiftColDeltaWatchRead *r, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_walk_reverse_run(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader,
										   SiftStatus (*read_try) (const SiftColDeltaPageReader *, bool, BlockNumber, char *, const char **, SiftErrBuf *),
										   SiftStatus (*visit_try) (void *, void *, const char *, int, SiftErrBuf *),
										   void *visit_fn, void *visit_arg, const char **why_out, SiftErrBuf *err);
extern uint64 sift_rs_fold_idx_gran_digest(uint32 granule_id, const SiftColDeltaGranMap *gm);
extern bool sift_rs_fold_idx_gran_state_from_gm(const SiftColDeltaGranMap *gm, uint64 *delta_cut, uint64 *hash_lo,
												uint64 *hash_hi, struct SiftGranuleColDigest **cols_out, uint32 *ncols_out);
extern void sift_rs_foreign_visit_page_recs(const char *page, uint32 from_used, uint64 part_gen, uint32 granule,
											TransactionId tx_xmin, bool (*xid_precedes) (TransactionId, TransactionId));
extern SiftStatus sift_rs_trail_open(uint64 part_id, const SiftColDeltaAnchor *anchor, const SiftColDeltaDirEntry *entries,
									 const BlockNumber *dir_blks, int ndir, const void *pre,
									 SiftStatus (*read_fn) (void *, BlockNumber, char *, const char **, SiftErrBuf *),
									 void *read_ctx, void **out_handle, const char **why_out, SiftErrBuf *err);
extern void sift_rs_trail_free(void *ptr);
extern SiftStatus sift_rs_trail_read_page(void *ptr, int idx,
										  SiftStatus (*read_fn) (void *, BlockNumber, char *, const char **, SiftErrBuf *),
										  void *read_ctx, const char **page_out, uint32 *nrec_out, uint32 *first_seq_out,
										  const char **why_out, SiftErrBuf *err);
extern void sift_rs_trail_info(const void *ptr, int *npages_out, int *ndir_out, int *from_out,
							   uint32 *nrecords_out, uint64 *head_gen_out, uint64 *min_xid_out, bool *prefix_held_out);
extern void sift_rs_trail_set_from(void *ptr, int from);
extern BlockNumber sift_rs_trail_page_meta(const void *ptr, int idx, uint32 *nrec_out);
extern BlockNumber sift_rs_trail_dir_blk_at(const void *ptr, int idx);
extern SiftExtent *sift_rs_trail_extents(const void *ptr, int from, int count, int *n_out);
extern BlockNumber *sift_rs_trail_copy_dir_blks(const void *ptr, int *ndir_out);
typedef struct CPartDensityIn
{
	uint64		part_gen;
	uint64		nbytes;
	bool		is_remote;
} CPartDensityIn;

typedef struct CFoldDensity
{
	uint64		part_gen, bytes, patches, remaps;
} CFoldDensity;

typedef struct CGcOpArg
{
	bool		flag;
	uint32		u32_a, u32_b;
	uint64		u64_a;
	int			i32_a, i32_b;
} CGcOpArg;

extern SiftStatus sift_rs_cdfo_fold_gens_collect(void *trail, const CPartDensityIn *parts, int nparts,
												 const SiftColDeltaHorizon *hz,
												 SiftStatus (*read_fn) (void *, BlockNumber, char *, const char **, SiftErrBuf *),
												 void *read_ctx, CFoldDensity **rank_out, int *nrank_out,
												 const char **why_out, SiftErrBuf *err);
extern SiftStatus sift_rs_fold_open_scan(void *trail, const uint64 *gens, int ngens, const uint64 *live, int nlive,
										 const SiftColDeltaHorizon *hz, SiftColDeltaFoldIdx *idx, bool *folded_leaf, int ncols,
										 SiftStatus (*read_fn) (void *, BlockNumber, char *, const char **, SiftErrBuf *),
										 void *read_ctx,
										 SiftStatus (*hook_fn) (void *, bool, const SiftColDeltaPatch *, int16, int *, SiftErrBuf *),
										 void *hook_ctx, bool *has_folds_out, uint64 *delta_cut_out, uint32 *nrecords_out,
										 const char **why_out, SiftErrBuf *err);
extern SiftStatus sift_rs_cdfo_gc_run(void *ctx,
									  SiftStatus (*op_fn) (void *, int, CGcOpArg *, SiftErrBuf *),
									  bool *gone_out, uint64 *bytes_out, SiftErrBuf *err);
extern bool sift_rs_replace_segment_release_valid(int nstruct_release, int t_ndir, int d_nreplace,
												  BlockNumber replace_blk0, BlockNumber dir_blk_at_ndir);
extern bool sift_rs_all_gens_present_sorted(const uint64 *pre_live, int npre, const uint64 *live, int nlive);
extern uint8 sift_rs_stage_plan_record_flags(uint8 plan_flags, int nest_level, int nchanged);
extern void *sift_rs_tid_remap_new(void);
extern void sift_rs_tid_remap_free(void *ptr);
extern uint64 sift_rs_tid_remap_resolve(const void *ptr, uint64 orig_tid);
extern void sift_rs_tid_remap_record(void *ptr, uint64 orig_tid, uint64 new_tid);
extern void *sift_rs_mc_gens_new(void);
extern void *sift_rs_mc_gens_find(void *ptr, uint64 part_gen, uint32 granule_id);
extern void sift_rs_mc_gens_insert(void *ptr, uint64 part_gen, void *collector, uint32 granule_id);
extern int	sift_rs_mc_gens_snapshot(const void *ptr, uint64 *pg_out, void **col_out, uint32 *mg_out, int cap);
extern void sift_rs_mc_gens_free(void *ptr);
extern int	sift_rs_mc_gens_len(const void *ptr);

/* ---- Shared `r3_tbl2_ffi` externs across split PG bridge files ---- */
extern void sift_rs_cddir_parts_summary(const SiftColDeltaBatch *parts, int n,
										FullTransactionId *lo, FullTransactionId *hi, uint16 *tbits);
extern SiftStatus sift_rs_col_delta_flush_stage_loop(Relation rel, SiftF2Store *store, SiftTxnStage *st,
													 SiftColDeltaStage *cd, bool pressure, uint64 next, SiftErrBuf *err);
extern SiftStatus sift_rs_col_delta_stage_event(Relation rel, SiftTxnStage *st, int ev,
												SubTransactionId sub, SubTransactionId par, SiftErrBuf *err);
extern SiftStatus sift_rs_col_delta_gc(Relation rel, uint64 pid, const uint8 *klo, uint64 ofx,
									   SiftColDeltaGc *out, SiftErrBuf *err);
extern SiftStatus sift_rs_col_delta_min_xid(Relation rel, const SiftPartitionEntry *e, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_col_delta_fold_gens(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *p,
											  int np, uint64 hz, bool fs, uint64 *g, int ng, int *out_ng, SiftErrBuf *err);

#endif							/* SIFT_TBL_F2_COL_DELTA_INT_H */
