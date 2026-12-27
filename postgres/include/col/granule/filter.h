#ifndef SIFT_GRANULE_FILTER_H
#define SIFT_GRANULE_FILTER_H
extern void (*const sift_vtbl_col_gran[])(void);
extern void (*const sift_vtbl_col_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_storage_col_delta[])(void);
extern void (*const sift_vtbl_f2_storage_storage_compact_exec_core[])(void);
#include "postgres.h"
#include "storage/block.h"
#include "access/genam.h"
#include "access/transam.h"
#include "col/f2/f2.h"
#include "core/maint/ffi.h"
#include "core/f2/meta.h"
typedef struct SiftVmDirtySet
{
	BlockNumber nheap_blocks;
	uint64	   *blocks;
	uint64	   *nonempty;
	bool		all_dirty;
} SiftVmDirtySet;
#define sift_vm_dirty_free ((void (*)(SiftVmDirtySet *ds)) sift_vtbl_f2_storage_host_pg[433])
#define sift_vm_dirty_overlaps ((bool (*)(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi)) sift_vtbl_f2_storage_host_pg[434])
#ifndef SIFT_S49_STANDALONE
#include "access/visibilitymapdefs.h"
#include "storage/bufpage.h"
#include "utils/rel.h"
#define SIFT_VM_MAPSIZE (BLCKSZ - MAXALIGN(SizeOfPageHeaderData))
#define sift_vm_dirty_build ((void (*)(SiftVmDirtySet *ds, Relation heap)) sift_vtbl_f2_storage_storage_compact_exec_core[9])
#ifdef SIFT_TESTING
extern uint64 sift_vm_page_reads;
#endif
#endif
struct SiftPartitionEntry;
extern bool sift_f2_fold_due(Relation rel, SiftColDeltaAnchor anchor, uint64 bytes);
typedef enum SiftF2VacuumMode
{
	SIFT_F2_VACUUM_CLEANUP,
	SIFT_F2_VACUUM_MAINTAIN,
	SIFT_F2_VACUUM_FULL,
	SIFT_F2_VACUUM_MERGE_ALL
} SiftF2VacuumMode;
extern IndexBulkDeleteResult *sift_f2_vacuum_run(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, SiftF2VacuumMode mode);
extern IndexBulkDeleteResult *sift_f2_vacuum_run_step(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, SiftF2VacuumMode mode, SiftMaintStep *step_out);
extern SiftMaintStep sift_f2_maint_step(Relation rel, const SiftMaintClaim *claim);
#define sift_f2_maint_request ((bool (*)(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo)) sift_vtbl_f2_storage_host_pg[135])
extern void sift_f2_maint_request_settle(Relation rel, uint64 part_id, const uint8 *key_lo);
extern SiftCompactPolicy sift_f2_compact_policy(Relation rel);
extern void sift_f2_queue_refresh(Relation index, Oid base, SiftRefreshPolicy policy);
extern void sift_f2_queue_refresh_wake(Relation index, Oid base, SiftRefreshPolicy policy);
#define sift_f2_maint_wake ((bool (*)(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo)) sift_vtbl_f2_storage_host_pg[137])
extern void sift_f2_maint_note_parts(Relation rel, const struct SiftPartitionEntry *entries, int n, bool after_fold);
extern void sift_f2_maint_note_flushes(Relation rel, const struct SiftPartitionEntry *entries, int n);
extern bool sift_f2_l0_crowded(Relation rel);
extern bool sift_f2_request_tail_if_due(Relation rel);
extern void sift_f2_rescan_rel(Relation rel);
extern bool sift_maint_par_commit_lock(void);
extern void sift_maint_par_commit_unlock(uint32 holdoff);
#if PG_VERSION_NUM >= 190000
#define SIFT_VALIDATION_VM_FLAG VISIBILITYMAP_ALL_FROZEN
#else
#define SIFT_VALIDATION_VM_FLAG VISIBILITYMAP_ALL_VISIBLE
#endif
extern BlockNumber sift_vm_dirty_capture(SiftVmDirtySet *ds, Relation heap, uint8 vm_flag, BlockNumber limit);
#include "col/f2/preagg/v2.h"
#include "core/store/ops.h"
#include "col/f2/part/ffi.h"
#include "col/granule/granule.h"
#include "core/runtime.h"
#include "table/f2/ffi.h"
#ifndef SIFT_S49_STANDALONE
#include "access/htup.h"
#include "catalog/index.h"
#include "executor/executor.h"
#include "col/f2/f2.h"
typedef struct SiftF2DiffEnv
{
	const SiftF2KeyRange *range;
	Relation	heap;
	Relation	index;
	SiftF2Rel  *f;
	bool		direct;			/* the columns of the index are columns of the table: no predicate, no expression */
	IndexInfo  *info;
	EState	   *estate;
	TupleTableSlot *slot;
	ExprState  *pred;
	MemoryContext cx;			/* the strings of the cells of the result live here */
} SiftF2DiffEnv;
#endif
typedef void (*SiftCdGroupCellFn) (uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *ctx);
extern void sift_cdi_walk_group(const SiftColDeltaPatch *p, SiftCdGroupCellFn fn, void *ctx);
typedef struct SiftCdRemapMap SiftCdRemapMap;
#ifndef SIFT_S49_STANDALONE
struct F2Scan;
struct SiftColSchema;
typedef struct SiftCdiScan SiftCdiScan;
typedef struct SiftCdiMapSlot SiftCdiMapSlot;
extern bool sift_cdi_map_patch(const SiftColDeltaPartMap *map, const struct SiftColSchema *schema, uint32 g, ColView *views, uint64 *tids, int n, MemoryContext cx);
#define sift_cdi_map_remap_tids ((void (*)(const SiftColDeltaPartMap *map, uint32 g, uint64 *tids, int n)) sift_vtbl_f2_storage_storage_col_delta[2])
extern const SiftColDeltaGranMap *sift_cdi_map_granule(const SiftColDeltaPartMap *map, uint32 g);
extern bool sift_cdi_stage_update(bool queued, const SiftF2DiffEnv *env, struct SiftTxnStage *st, HeapTuple oldt, HeapTuple newt, uint64 old_tid, bool index_unchanged);
extern void sift_cdi_flush_remapped_delete(Relation index, struct SiftTxnStage *st, uint64 tid);
typedef struct SiftCdiValidation SiftCdiValidation;
extern SiftCdiValidation *sift_cdi_validation_begin(Snapshot snapshot);
extern void sift_cdi_validation_end(SiftCdiValidation *c);
extern bool sift_cdi_validation_holds(Relation index, SiftCdiValidation *c, uint64 tid);
extern void sift_f2_track_note_unchanged(Relation index, ItemPointer new_tid);
typedef struct SiftDeltaPart
{
	Relation	rel;
	const SiftPartitionEntry *entry;
	const SiftPartTailView *tail;
	uint64		version;
	const SiftPart *part;
	SiftXidCache *xc;
	const SiftColDeltaMapObserver *observer;
} SiftDeltaPart;
extern const SiftDeltaOps sift_f2_delta_ops;
static inline SiftColDeltaPartMap *
sift_cdi_snapshot_map(SiftDeltaPart part)
{
	SiftDeltaReader reader = {.snapshot = part.xc->snap};
	sift_f2_delta_ops.open(&reader, &part);
	return reader.source;
}
extern SiftCdRemapMap *sift_cdi_remap_load(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 snap_manifest_ver);
#endif
typedef void (*SiftCdLoadLeavesFn)(void *ctx, const int *leaves, int nleaves);
extern void sift_cdi_patch_granule(const SiftColDeltaGranMap *gm, int ncols, const int16 *parent, ColView *views, uint64 *tids, int n, MemoryContext cx, SiftCdLoadLeavesFn load_leaves, void *load_ctx);
extern uint64 *sift_cdi_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g, const SiftColDeltaGranMap *gm);
extern void sift_cdi_remap_tids(const SiftColDeltaGranMap *gm, uint64 *tids, int n);
static inline bool
sift_cdi_gran_remaps(const SiftColDeltaGranMap *gm)
{
	return gm != NULL && (gm->attnum_bloom & sift_cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0;
}
#include "core/host.h"
#include "col/hll.h"
#include "core/sift.h"
#include "col/col.h"
#define SIFT_GRANULE_BYTES_MAX	((uint64) MaxAllocSize / 4)
#define SIFT_FSST_CHECKPOINT_ROWS 256
#define sift_chunk_open ((void (*)(const SiftGranuleView *v, int idx, SiftChunk *c)) sift_vtbl_col_host_pg[10])
static inline void
sift_granule_check_col(const SiftGranuleView *v, int col)
{
	if (col < 0 || col + 1 >= v->hdr->nchunks)
		SIFT_FAIL_INVALID("sift: column %d is not in the granule", col);
}
static inline void
sift_chunk_open_col(const SiftGranuleView *v, int col, SiftChunk *c)
{
	sift_granule_check_col(v, col);
	sift_chunk_open(v, col + 1, c);
}
#define sift_chunk_close ((void (*)(SiftChunk *c)) sift_vtbl_f2_storage_host_pg[10])
extern uint32 sift_chunk_validity_len(const SiftChunkRef *ref, int nrows);
#define sift_chunk_nonnull_rows ((uint16 (*)(const SiftChunkRef *ref, const char *p, uint32 len, int nrows, uint16 *out, uint16 cap)) sift_vtbl_col_host_pg[9])
#define sift_chunk_exc_mask ((const uint64 *(*)(const SiftChunk *c)) sift_vtbl_col_host_pg[6])
#define sift_chunk_f8 ((void (*)(const SiftChunk *c, int k0, int k1, double *out)) sift_vtbl_col_host_pg[7])
#define sift_chunk_f8_sel ((void (*)(const SiftChunk *c, const uint32 *idx, int m, double *out)) sift_vtbl_col_host_pg[8])
#define sift_fsst_chunk_range ((void (*)(const SiftChunk *c, int k0, int k1, const char **out, uint32 *len, void **own)) sift_vtbl_col_host_pg[29])
#define sift_chunk_strs ((void (*)(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len)) sift_vtbl_col_host_pg[12])
#define sift_chunk_dict ((void (*)(const SiftChunk *c, SiftGranuleDict *d, const char **codes, uint32 *codes_len)) sift_vtbl_col_host_pg[5])
typedef struct SiftTidBlockHeader
{
	uint8		mode;			/* SiftTidMode */
	uint8		flags;			/* SIFT_TID_OFFS_GUESSED, SIFT_TID_PFOR_ZSTD */
	uint16		param0;			/* BLK_DICT, BLK_BITMAP: the distinct blocks; PFOR_MINI: the rows of a frame; LINEAR: the largest offset */
	uint32		n_patches;		/* PFOR_MINI: the rows held apart */
} SiftTidBlockHeader;
StaticAssertDecl(sizeof(SiftTidBlockHeader) == 8, "SiftTidBlockHeader must be 8 bytes");
extern void sift_chunk_tids_head(const SiftChunk *c, int n, int w, uint64 *out);
typedef struct SiftChunkOpts
{
	SiftCompressTier tier;
	int			alg;
	const SiftDictEnc *dict;	/* the part's dictionary of the column, or NULL */
	const struct SiftFsst *fsst;	/* the table of symbols of the column over the whole part, or NULL */
	const void *cdict;			/* the zstd dictionary of the column over the whole part, or NULL */
	bool		framed;			/* the strings of a block and the doubles of a split-bits chunk go in frames of SIFT_FRAME_ROWS values (SIFT_ENC_FRAMED): a part of a sift_table */
	bool		framed_large;	/* Format 2.5 sift_col: frame large chunks (>= 16 KB) for partial frame I/O */
} SiftChunkOpts;
#define sift_chunk_framed ((bool (*)(const SiftChunk *c)) sift_vtbl_f2_storage_host_pg[12])
#define sift_put_cc_ints ((int (*)(StringInfo s, const int64 *vals, int n, const SiftChunkOpts *opt)) sift_vtbl_col_host_pg[73])
extern void sift_alp_put(StringInfo s, const StringInfoData *blob, const double *vals, const int64 *keys, int nn, uint32 npatch);
#define sift_chunk_put ((void (*)(StringInfo body, const SiftColIn *col, int n, SiftChunkRef *ref, const SiftChunkOpts *opt)) sift_vtbl_col_host_pg[11])
extern void sift_chunk_put_tids(StringInfo s, const uint64 *tid, int n, SiftChunkRef *ref, const SiftChunkOpts *opt);
extern bool sift_promo_infer(const SiftColIn *col, int n, const SiftDictEnc *dict, SiftColPromo *out);
extern void sift_promo_zone(const SiftColPromo *pm, const SiftColIn *col, int n, SiftZone *z);
#define sift_promo_strs ((void (*)(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len)) sift_vtbl_col_host_pg[72])
typedef struct SiftPromoPrefix SiftPromoPrefix;
extern void sift_prefix_put_head(StringInfo s, const SiftPromoPrefix *cx);
extern Size sift_prefix_get_head(const char *b, const char *end, SiftPromoPrefix *cx);
#define sift_promo_prefix_infer ((bool (*)(const SiftColIn *col, int n, const SiftDictEnc *dict, SiftColPromo *out)) sift_vtbl_f2_storage_host_pg[305])
extern void sift_cc_policy_tier(SiftCcPolicy *pol, SiftCompressTier tier, int alg);
extern uint32 sift_part_dict_max(uint64 nn);
#define sift_dict_enc_build ((SiftDictEnc *(*)(const SiftColIn *col, int n)) sift_vtbl_col_host_pg[24])
#define sift_chunk_open_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int idx, SiftChunk *c)) sift_vtbl_f2_storage_host_pg[13])
#define sift_chunk_close_a ((bool (*)(SiftArena *a, SiftErr *err, SiftChunk *c)) sift_vtbl_f2_storage_host_pg[11])
#define sift_granule_ints_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, int64 *out, bool *isnull)) sift_vtbl_f2_storage_host_pg[217])
#define sift_granule_f8_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, double *out, bool *isnull)) sift_vtbl_f2_storage_host_pg[215])
#define sift_granule_strs_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, SiftStrCell *out)) sift_vtbl_f2_storage_host_pg[228])
#define sift_granule_str_codes_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint32 *codes, bool *isnull, SiftGranuleDict *dict, bool *coded)) sift_vtbl_f2_storage_host_pg[227])
#define sift_granule_tags_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint8 *tag)) sift_vtbl_f2_storage_host_pg[229])
#define sift_granule_chunk_len_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, int *len)) sift_vtbl_f2_storage_host_pg[214])
#define sift_granule_nonnull_rows_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint16 *out, uint16 cap, uint16 *count)) sift_vtbl_f2_storage_host_pg[218])
#define sift_granule_point_ints_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull)) sift_vtbl_f2_storage_host_pg[221])
#define sift_granule_point_f8_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, double *out, bool *isnull)) sift_vtbl_f2_storage_host_pg[220])
#define sift_granule_point_strs_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out)) sift_vtbl_f2_storage_host_pg[224])
#define sift_granule_point_str_codes_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, uint32 *codes, bool *isnull, SiftGranuleDict *dict, bool *coded)) sift_vtbl_f2_storage_host_pg[223])
#define sift_granule_point_str_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint16 row, const char **p, uint32 *len, bool *valid)) sift_vtbl_f2_storage_host_pg[222])
#define sift_granule_point_tag_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint16 row, uint8 *tag)) sift_vtbl_f2_storage_host_pg[225])
typedef enum SiftCfiltResult
{
	SIFT_CFILT_ALL_FALSE,		/* no row passes: out_mask is not written */
	SIFT_CFILT_ALL_TRUE,		/* every row of the granule passes: out_mask is not written */
	SIFT_CFILT_BITS,			/* out_mask holds the rows */
	SIFT_CFILT_UNSUPPORTED		/* the chunk or the predicate is one the decoder must take */
} SiftCfiltResult;
typedef struct SiftDictPredCache
{
	uint32		dict_n;
	uint32		n_matches;		/* 0 with n_maybe 0: no row of the part can pass */
	uint32		n_maybe;		/* an extended predicate (SIFT_COLOP_IS_EXT): the codes the stored bytes cannot decide, bits of maybe_bits; the matches of bits are exact */
	uint32		min_match;
	uint32		max_match;
	bool		is_contiguous;	/* the matches are min_match .. max_match, as they are for a comparison and a prefix of the sorted dictionary */
	bool		is_all;
	uint32		nwords64;
	uint64	   *bits;
	uint64	   *maybe_bits;		/* NULL unless the predicate is an extended one */
} SiftDictPredCache;
extern SiftDictPredCache *sift_dict_pred_prepare(const SiftColPred *p, uint32 n, const uint32 *off, const char *bytes);
typedef struct SiftFsstPredCache SiftFsstPredCache;
typedef struct SiftFsstChunk
{
	const struct SiftFsst *t;
	struct SiftFsst *own;		/* the table of the chunk when it keeps one */
	SiftCc	   *lens;
	const uint8 *coded;			/* the coded strings, one after the other */
	uint32		coded_bytes;
	uint32		raw_bytes;		/* what they decode to */
	int64	   *clen;			/* NULL until sift_fsst_chunk_offsets / _for */
	uint32	   *off;			/* nn + 1 */
	const uint32 *checkpoint;
	uint64		frame_ready;	/* bit fr set: checkpoint frame fr's clen/off are decoded */
	bool		all_offsets;	/* true when all nn offsets were decoded */
} SiftFsstChunk;
#define sift_fsst_chunk_open ((bool (*)(const SiftChunk *c, SiftFsstChunk *f)) sift_vtbl_col_host_pg[28])
#define sift_fsst_chunk_close ((void (*)(SiftFsstChunk *f)) sift_vtbl_f2_storage_host_pg[213])
typedef struct SiftCfiltPred
{
	const SiftColDef *def;
	const SiftColPred *pred;
	bool		nulltest;		/* IS NULL, IS NOT NULL */
	bool		key_exists;		/* SIFT_COLOP_KEY_EXISTS */
	bool		numeric;		/* ct: the predicate as a test of the keys of the leaf */
	SiftCTest	ct;
	bool		str;
	bool		utf8_ic;		/* SIFT_COLOP_ICONTAINS on a non-C UTF-8 collation */
	const SiftDictPredCache *part;	/* of the dictionary of the part of the leaf, when the scan has made it */
	const SiftFsstPredCache *fsst_part;	/* of the table of symbols of the part of the leaf, when the scan has made it */
} SiftCfiltPred;
#define sift_cfilt_compile ((bool (*)(SiftCfiltPred *cp, const SiftColDef *def, const SiftColPred *p)) sift_vtbl_col_host_pg[1])
typedef struct SiftStrMemo SiftStrMemo;
#define SIFT_CFILT_WORDS		(SIFT_GRANULE_ROWS / 64)
#define sift_granule_filter_compressed ((SiftCfiltResult (*)(const SiftGranuleView *v, const SiftCfiltPred *cp, uint64 *out_mask)) sift_vtbl_col_host_pg[39])
#define sift_granule_filter_compressed_live ((SiftCfiltResult (*)(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask)) sift_vtbl_col_host_pg[40])
#define sift_granule_filter_compressed_live_ex ((SiftCfiltResult (*)(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask, uint64 *recheck_mask, bool *has_recheck)) sift_vtbl_col_gran[11])
#define sift_granule_filter_compressed_live_a ((bool (*)(SiftArena *a, SiftErr *err, SiftStrMemo *memo, const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask, SiftCfiltResult *res)) sift_vtbl_f2_storage_host_pg[216])
#ifdef SIFT_TESTING
extern void sift_cfilt_shm_ensure(void);
#endif
#include "core/cpu.h"
#include "col/f2/portable.h"
#include "col/ffi.h"
typedef struct SiftCfSimdOps SiftCfSimdOps;
extern const SiftCfSimdOps *sift_cf_simd;
#define sift_cf_simd_for ((const SiftCfSimdOps *(*)(SiftSimdLevel level)) sift_vtbl_f2_storage_host[0])
extern void sift_cf_simd_init(void);
typedef struct SiftCfCcStats
{
	uint64		node[10];		/* by node tag of the codec (SIFT_CCN_*), the root under its wrappers */
	uint64		declined;
} SiftCfCcStats;
extern _Thread_local SiftCfCcStats sift_cf_cc_stats;
#define sift_cf_cc_filter ((bool (*)(const SiftCc *cc, const SiftCfTest *t, uint64 *dense)) sift_vtbl_f2_storage_host_pg[4])
#define sift_cf_cc_filter_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *cc, const SiftCfTest *t, uint64 *dense, bool *handled)) sift_vtbl_f2_storage_host_pg[5])
#define sift_cfstr_bits_live ((bool (*)(const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense)) sift_vtbl_col_host_pg[2])
#define SIFT_STR_MEMO_MAX	8
typedef struct SiftStrMemoEnt
{
	const char *rec;
	int			col;
	const uint32 *offs;
	const char *bytes;
	const uint64 *live;			/* the ranks that were decoded (the others are empty in offs), NULL: all */
} SiftStrMemoEnt;
struct SiftStrMemo
{
	MemoryContext cx;			/* the strings are chunks of cx; NULL: they are the arena's */
	int			n;
	SiftStrMemoEnt e[SIFT_STR_MEMO_MAX];
};
extern void sift_cfstr_memo_open(MemoryContext cx);
extern SiftStrMemo *sift_cfstr_memo_active(void);
#define sift_cfstr_memo_strs_in ((bool (*)(const SiftStrMemo *m, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out)) sift_vtbl_col_host_pg[4])
#define sift_cfstr_bits_live_in ((bool (*)(SiftStrMemo *m, const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense)) sift_vtbl_col_host_pg[3])
#define sift_cfstr_bits_live_a ((bool (*)(SiftArena *a, SiftErr *err, SiftStrMemo *m, const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense, bool *handled)) sift_vtbl_f2_storage_host_pg[9])
#include "utils/relcache.h"
#define SIFT_DICT_KIND_SHIFT		12
#define SIFT_DICT_NCHUNKS_MASK		0x0FFFu
#define SIFT_DICT_PACK_NC(kind, nc)	((uint16) (((uint16) (kind) << SIFT_DICT_KIND_SHIFT) | ((nc) & SIFT_DICT_NCHUNKS_MASK)))
typedef struct SiftDictsEntry
{
	uint16		col;
	uint16		nchunks;			/* SIFT_DICT_PACK_NC */
	uint32		n;
	uint64		off;
	uint64		len;
} SiftDictsEntry;
StaticAssertDecl(sizeof(SiftDictsEntry) == 24, "SiftDictsEntry must be 24 bytes");
struct SiftFsst;
struct SiftFsst;
typedef struct SiftPartCodecs
{
	MemoryContext cx;
	int			ncols;
	int			nentries;		/* the columns with raw bytes: the entries these add to SEC_DICTS */
	struct SiftFsst **fsst;
	void	  **cdict;
	uint8	  **raw;
	uint32	   *rawlen;
} SiftPartCodecs;
#define sift_part_codecs_train ((SiftPartCodecs *(*)(const SiftRows *rows, SiftCompressTier tier, SiftDictEnc *const *dicts, const SiftColPromo *promos, const SiftPartDicts *adopt)) sift_vtbl_f2_storage_host_pg[259])
static inline uint32
sift_part_granule_hdrlen(const SiftPart *part)
{
	return offsetof(SiftGranuleHeader, chunks) + (part->hdr.ncols + 1) * sizeof(SiftChunkRef);
}
struct SiftColStatsBuilder;
struct SiftMStatsBuilder;
struct SiftAggTotalsBuilder;
typedef struct SiftGranuleSummaryState SiftGranuleSummaryState;
typedef struct SiftVersV2Hdr
{
	uint32		magic;
	uint16		version;
	uint8		bit_width;		/* 0, 1, 2, 4, 8, or 16 */
	uint8		flags;			/* 0 */
	uint32		palette_n;		/* 1..SIFT_VERS_V2_PALETTE_MAX */
	uint32		total_rows;		/* sum of nrows of granules stored in SEC_VERS */
} SiftVersV2Hdr;
StaticAssertDecl(sizeof(SiftVersV2Hdr) == 16, "SiftVersV2Hdr must be 16 bytes");
#define sift_vers_v2_encode ((bool (*)(const SiftRowVer *rows, uint64 nrows, char **out_buf, uint64 *out_len)) sift_vtbl_f2_storage_host_pg[422])
#define sift_vers_v2_validate_hdr ((const char *(*)(const void *hdr_bytes, uint64 sec_len, uint64 expect_rows, SiftVersV2Hdr *out_hdr)) sift_vtbl_f2_storage_host_pg[425])
#define sift_vers_v2_validate ((const char *(*)(const void *sec, uint64 len, uint64 expect_rows)) sift_vtbl_f2_storage_host_pg[424])
#define sift_vers_v2_decode_slice ((bool (*)(const SiftRowVer *palette, uint32 palette_n, uint8 bit_width, const uint8 *packed_bytes, uint32 bit_off, uint32 nrows, SiftRowVer *out)) sift_vtbl_f2_storage_host_pg[421])
#define sift_vers_v2_maybe_compact ((bool (*)(bool allow_compact, SiftPartBuf *vers, uint32 *fmt21_flags)) sift_vtbl_f2_storage_host_pg[423])
struct SiftColIn;
struct SiftPart;
struct SiftRows;
typedef struct SiftRangeZone
{
	uint32		granule;
	uint16		col;
	uint16		pad;
	uint32		type;
	uint32		nvalues;
	int64		min[2];
	int64		max[2];
} SiftRangeZone;
StaticAssertDecl(sizeof(SiftRangeZone) == 48, "range zone must be 48 bytes");
extern Oid *sift_range_zone_types(Relation rel, const struct SiftRows *rows);
extern const SiftRangeZone *sift_range_zone_read(Relation rel, const struct SiftPart *part, int *n);
static inline const SiftVariantExcEntry *
sift_exc_entries(const SiftExcHeader *h)
{
	return (const SiftVariantExcEntry *) ((const char *) h + sizeof(SiftExcHeader) + SIFT_EXC_MASK_BYTES(h));
}
#endif /* SIFT_GRANULE_FILTER_H */
