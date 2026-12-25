#ifndef SIFT_DERIVED_LEDGER_DIR_INT_H
#define SIFT_DERIVED_LEDGER_DIR_INT_H

#include "col/f2/derived/ledger_dir.h"
#include "core/sift_rs_ffi.h"

#define GRANULE_DIR_MAGIC		UINT32_C(0x50474431)
#define KEYED_DIR_MAGIC			UINT32_C(0x50474432)
#define DERIVED_DIR_V3_MAGIC	UINT32_C(0x50474433)
#define DERIVED_DIR_V4_MAGIC	UINT32_C(0x50474434)
#define EPOCH_MAGIC				UINT32_C(0x50474531)
#define EPOCH_REV_MAGIC			UINT32_C(0x50474532)
#define EPOCH_TREE_MAGIC		UINT32_C(0x50474533)

#define KEYED_LINK_MODE			0x80
#define HAS_DV_LINK_MODE		0x40
#define RESUME_LINK_MODE		0x20
#define HAS_LOOKUP_CERT_MODE	0x10
StaticAssertDecl((HAS_LOOKUP_CERT_MODE & (KEYED_LINK_MODE | HAS_DV_LINK_MODE | RESUME_LINK_MODE)) == 0,
				 "lookup certification requires a distinct directory flag");

#define DERIVED_ROOT_V3_HAS_VALIDATED	(UINT32_C(1) << 0)
#define DERIVED_ROOT_V3_HAS_RESUME		(UINT32_C(1) << 1)
#define DERIVED_ROOT_V3_HAS_LOOKUP_CERT	(UINT32_C(1) << 2)
#define DERIVED_ROOT_V3_HAS_DV			(UINT32_C(1) << 3)
#define DERIVED_ROOT_V3_HAS_CORR_ACK	(UINT32_C(1) << 4)
#define DERIVED_ROOT_V3_HAS_DIAG		(UINT32_C(1) << 5)	/* gated on SIFT_F24_DERIVED_DIAGNOSTICS (bit 48) */
#define DERIVED_ROOT_V3_DIAG_VERSION	1
#define DERIVED_ROOT_V3_KNOWN_FLAGS		(DERIVED_ROOT_V3_HAS_VALIDATED | DERIVED_ROOT_V3_HAS_RESUME | \
										 DERIVED_ROOT_V3_HAS_LOOKUP_CERT | DERIVED_ROOT_V3_HAS_DV | \
										 DERIVED_ROOT_V3_HAS_CORR_ACK | DERIVED_ROOT_V3_HAS_DIAG)

#define GRANULE_DIR_LEVELS		4
#define LOOKUP_CERT_BYTES		(2 * sizeof(SiftConnStamp))

typedef struct GranuleDirPage
{
	uint32		magic;
	uint16		level;
	uint16		n;
	uint32		crc32c;
	uint32		ordinal;
	SiftDerivedLinkHeader root;
	char		entries[FLEXIBLE_ARRAY_MEMBER];
} GranuleDirPage;

typedef struct DerivedBranchEntry
{
	uint64		max_src_gen;
	uint64		max_subkey;
	BlockNumber child_blk;
	uint32		subtree_records;
} DerivedBranchEntry;

typedef struct DerivedRootV3
{
	SiftDerivedWatermark	validated;
	SiftDerivedResumeCursor resume;
	SiftConnStamp			certified_lookup[2];
	uint32					flags;
	uint32					next_slice_id;
	uint64					corr_ack_seq;
	uint64					total_slack_bytes;
	uint32					diag_version;
	uint32					diag_dirty_granules;
} DerivedRootV3;

typedef struct DerivedRootV4
{
	DerivedRootV3			v3;
	uint64					epoch_digest;
	uint16					epoch_levels;
	uint16					v4_flags;
	uint32					epoch_pages;
} DerivedRootV4;

#define V4_LEAF_FLAG_LZ4			(UINT16_C(1) << 0)

typedef struct DerivedV4LeafHeader
{
	uint16					ncompact;
	uint16					nfull;
	uint16					nstamps;
	uint16					flags;
} DerivedV4LeafHeader;

#define DERIVED_SLICE_FULL_PART		(UINT16_C(1) << 0)
#define DERIVED_SLICE_HAS_STAMPS	(UINT16_C(1) << 1)
#define DERIVED_SLICE_NO_PART		UINT16_MAX

typedef struct SiftDerivedSliceRecord
{
	uint64					src_gen;
	uint64					derived_gen;
	uint64					src_dv_gen;
	uint32					src_ndead;
	uint32					flags;
	uint32					granule;
	uint32					payload_slice;
	uint32					nrows_lo;
	uint16					part_slot;
	uint16					slice_flags;
} SiftDerivedSliceRecord;

typedef struct DerivedCompactPart
{
	BlockNumber				header_blk;
	uint32					nbytes;
	uint16					ngranules;
	uint16					section_flags;
	uint16					flags;
	uint8					level;
	uint8					ext_flags;
} DerivedCompactPart;

StaticAssertDecl(sizeof(SiftDerivedRecord) == 384, "granule directory record must be 384 bytes");
StaticAssertDecl(sizeof(DerivedBranchEntry) == 24, "DerivedBranchEntry must be 24 bytes");
StaticAssertDecl(sizeof(DerivedRootV3) == 96, "DerivedRootV3 must be 96 bytes");
StaticAssertDecl(sizeof(DerivedRootV4) == 112, "DerivedRootV4 must be 112 bytes");
StaticAssertDecl(sizeof(DerivedV4LeafHeader) == 8, "DerivedV4LeafHeader must be 8 bytes");
StaticAssertDecl(sizeof(SiftDerivedSliceRecord) == 48, "SiftDerivedSliceRecord must be 48 bytes");
StaticAssertDecl(sizeof(DerivedCompactPart) == 16, "DerivedCompactPart must be 16 bytes");
StaticAssertDecl(offsetof(GranuleDirPage, crc32c) == SIFT_PAGE_CRC_OFF, "granule directory CRC offset");

#define DIR_HEADER			offsetof(GranuleDirPage, entries)
#define LEAF_CAP			((SIFT_PAGE_PAYLOAD - DIR_HEADER) / sizeof(SiftDerivedRecord))
#define V4_LEAF_PAYLOAD		(SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedV4LeafHeader))
#define V4_ROOT_LEAF_PAYLOAD (SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV4) - sizeof(DerivedV4LeafHeader))
#define V4_LEAF_CAP			(V4_LEAF_PAYLOAD / sizeof(SiftDerivedSliceRecord))
#define V4_LEAF_LZ4_CAP		576
#define CERT_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark) - LOOKUP_CERT_BYTES) / sizeof(SiftDerivedRecord))
#define V3_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV3)) / sizeof(SiftDerivedRecord))
#define BRANCH_CAP			((SIFT_PAGE_PAYLOAD - DIR_HEADER) / sizeof(BlockNumber))
#define KEYED_BRANCH_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark)) / sizeof(BlockNumber))
#define CERT_BRANCH_CAP		((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark) - LOOKUP_CERT_BYTES) / sizeof(BlockNumber))
#define V3_BRANCH_CAP		((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV3)) / sizeof(DerivedBranchEntry))
#define V4_BRANCH_CAP		((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV4)) / sizeof(DerivedBranchEntry))

StaticAssertDecl(V4_LEAF_CAP >= 168, "V4 leaf capacity must be at least 168 48-byte slice records");
StaticAssertDecl(V4_BRANCH_CAP <= V3_BRANCH_CAP, "V4 branch fanout fits V3 cursor branch array");

StaticAssertDecl(DIR_HEADER + LEAF_CAP * sizeof(SiftDerivedRecord) + sizeof(SiftDerivedWatermark) <= SIFT_PAGE_PAYLOAD,
				 "the validation watermark fits the directory root");
StaticAssertDecl(sizeof(SiftDerivedResumeCursor) == sizeof(SiftDerivedWatermark),
				 "the resume cursor fits the validation watermark slot");
StaticAssertDecl(DIR_HEADER + CERT_ROOT_LEAF_CAP * sizeof(SiftDerivedRecord) + sizeof(SiftDerivedWatermark) + LOOKUP_CERT_BYTES <= SIFT_PAGE_PAYLOAD,
				 "the validation watermark and lookup certification fit a certified directory root");
StaticAssertDecl(DIR_HEADER + sizeof(DerivedRootV3) + V3_ROOT_LEAF_CAP * sizeof(SiftDerivedRecord) <= SIFT_PAGE_PAYLOAD,
				 "DerivedRootV3 fits a single-page root leaf");
StaticAssertDecl(DIR_HEADER + sizeof(DerivedRootV3) + V3_BRANCH_CAP * sizeof(DerivedBranchEntry) <= SIFT_PAGE_PAYLOAD,
				 "DerivedRootV3 fits a V3 branch root");

typedef struct DirShape
{
	int		nrecords;
	int		fan;
	bool	keyed;
	bool	v3;
	bool	v4;
	int	   *end;
	int	   *prior;
	int		levels;
	int		npages;
	int		count[GRANULE_DIR_LEVELS];
	int		offset[GRANULE_DIR_LEVELS];
} DirShape;

typedef struct LeafFence
{
	int		ordinal;
	uint64	first;
	uint32	start;
	uint64	gen;
	uint64	end;
} LeafFence;

struct SiftDerivedCursor
{
	Relation	index;
	uint64		generation;
	DirShape	shape;
	bool		packed;
	bool		slices;
	int			ordinal[GRANULE_DIR_LEVELS];
	int			branch_n[GRANULE_DIR_LEVELS - 1];
	union
	{
		BlockNumber			v2[GRANULE_DIR_LEVELS - 1][BRANCH_CAP];
		DerivedBranchEntry	v3[GRANULE_DIR_LEVELS - 1][V3_BRANCH_CAP];
	} branch;
	LeafFence	fence[64];
	uint64		wanted;
	uint32		granule;
	int			count;
	SiftDerivedRecord result[2];
	SiftDerivedRecord leaf[FLEXIBLE_ARRAY_MEMBER];
};

static inline uint64
sift_derived_record_end(const SiftDerivedLedger *ledger, const SiftDerivedRecord *r)
{
	return ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS ?
		(uint64) r->granule + sift_derived_granule_span(r) : 1;
}

static inline const SiftDerivedRecord *
sift_derived_cursor_leaf_bsearch(const SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger,
								 uint64 gen, uint32 granule, SiftDerivedRecord *result)
{
	int			lo = 0;
	int			hi = cursor->count;

	sift_phase_visit(sift_resource_id(col_derived_v3, cursor_leaf_bsearch_visits, count));

	while (lo < hi)
	{
		const int	mid = lo + (hi - lo) / 2;
		const SiftDerivedRecord *r = &cursor->leaf[mid];

		if (r->link.src_gen < gen ||
			(r->link.src_gen == gen && sift_derived_record_end(ledger, r) <= granule))
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo < cursor->count)
	{
		const SiftDerivedRecord *r = &cursor->leaf[lo];

		if (r->link.src_gen == gen && r->granule <= granule &&
			sift_derived_record_end(ledger, r) > granule)
		{
			*result = *r;
			return result;
		}
	}
	return NULL;
}

extern int sift_derived_epoch_pages(uint32 n);
extern uint64 sift_derived_epoch_digest(const SiftDerivedEpoch *epochs, uint32 count);
extern bool sift_derived_read_epochs(Relation index, const SiftDerivedWatermark *mark,
									 const SiftDerivedEpoch *check, SiftDerivedLedger *ledger);
extern bool sift_derived_read_epoch_tree(Relation index, const SiftDerivedWatermark *mark,
										 uint16 levels, uint32 expected_pages,
										 const SiftDerivedEpoch *check, SiftDerivedLedger *ledger);
extern BlockNumber sift_derived_write_epochs(Relation index, const SiftDerivedLedger *ledger,
											 const SiftDerivedLedger *old, uint64 gen,
											 SiftUncommittedGuard *guard, BlockNumber *pages, BlockNumber below);
extern BlockNumber sift_derived_write_epoch_tree(Relation index, const SiftDerivedLedger *ledger,
												 const SiftDerivedLedger *old, uint64 gen,
												 SiftUncommittedGuard *guard, BlockNumber *pages,
												 BlockNumber below, uint16 *levels_out, uint32 *npages_out);

extern void sift_derived_tree_shape_levels(int fan, int max_levels, int leaves,
										   int *count, int *offset, int *levels_out, int *npages_out);
extern void sift_derived_read_root_branches_raw(Relation index, BlockNumber root_blk, uint64 gen,
												uint32 magic, Size root_ext_sz, DerivedBranchEntry *out, int n);
#ifdef SIFT_TESTING
extern void sift_test_derived_read_state(Oid relid, SiftDerivedLedger *ledger, int *levels_out, int *nleaves_out);
#endif
extern void sift_derived_v4_read_root_branches(Relation index, BlockNumber root_blk, uint64 gen,
											   DerivedBranchEntry *out, int n);
extern BlockNumber sift_derived_v4_dir_write(Relation index, const SiftDerivedLedger *ledger,
											 const SiftDerivedLedger *previous, uint64 gen,
											 SiftUncommittedGuard *guard, BlockNumber **blocks, int *nblocks,
											 BlockNumber below);
extern void sift_derived_v3_check_branch(Relation index, BlockNumber blk, const DerivedBranchEntry *entries,
										 int n, bool root, int total_records);
extern void sift_derived_v3_read_root_branches(Relation index, BlockNumber root_blk, uint64 gen,
											   DerivedBranchEntry *out, int n);
extern DerivedBranchEntry sift_derived_v3_branch_summary(const DerivedBranchEntry *children, int n, BlockNumber blk);
extern const SiftDerivedRecord *sift_derived_v3_cursor_find(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger,
															uint64 gen, uint32 granule, SiftDerivedRecord *result,
															void (*load_child)(SiftDerivedCursor *cursor,
																			   const SiftDerivedLedger *ledger,
																			   BlockNumber blk, int level, int at));

extern SiftStatus sift_rs_derived_tree_shape_levels(int fan, int max_levels, int leaves,
													int *count, int *offset,
													int *levels_out, int *npages_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_v3_check_branch(const DerivedBranchEntry *entries, int n,
												  bool is_root, int total_records, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_v3_branch_summary(const DerivedBranchEntry *children, int n,
													BlockNumber blk, DerivedBranchEntry *out,
													SiftErrBuf *err);
extern SiftStatus sift_rs_derived_v3_branch_bsearch(const DerivedBranchEntry *entries, int n,
													uint64 src_gen, uint32 granule,
													int *out_idx, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_fence_compare(uint64 first_gen, uint32 first_gran,
												uint64 last_gen, uint64 last_end,
												uint64 src_gen, uint32 granule,
												int *out_cmp, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_record_cmp(uint8 link_mode, const SiftDerivedRecord *a,
											 const SiftDerivedRecord *b, int *out_cmp,
											 SiftErrBuf *err);
extern SiftStatus sift_rs_derived_check_legacy_link_header(size_t page_used, size_t link_header_size,
														   size_t legacy_record_bytes, size_t link_cap,
														   uint16 n, uint8 derived_state, uint8 link_mode,
														   bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_payload_slack(uint64 derived_gen, uint64 nbytes,
												uint64 *out_slack, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_cursor_before(const SiftDerivedResumeCursor *cursor,
												uint64 src_gen, bool *out_before, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_epoch_cmp(const SiftDerivedEpoch *a, const SiftDerivedEpoch *b,
											int *out_cmp, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_epoch_of(uint32 part_id, const SiftPartDesc *part,
										   SiftDerivedEpoch *out_epoch, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_merge_settled_epochs(const SiftDerivedEpoch *previous, uint32 nprev,
													   const SiftDerivedEpoch *settled, uint32 nsettled,
													   SiftDerivedEpoch *out, uint32 *out_n,
													   bool *out_has_dv, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_ledger_publish_meta(uint64 *compat_flags, uint64 *ro_compat_flags,
													  uint16 *format_minor, bool directory, bool v3,
													  bool v4, bool has_diag, bool has_lookup_refs,
													  bool has_slices, bool has_contrib_node,
													  uint8 link_mode, uint64 corr_ack_seq,
													  uint32 next_slice_id, bool links_base_rows,
													  bool scope_absorbed, bool f25_write_allowed,
													  bool f24_write_allowed, SiftErrBuf *err);

typedef SiftStatus (*SiftPageReadTryFn) (void *ctx, BlockNumber blk, uint8 *out, SiftErrBuf *err);
typedef SiftStatus (*SiftMetaAllocTryFn) (void *ctx, BlockNumber *out, SiftErrBuf *err);
typedef SiftStatus (*SiftPagesWriteTryFn) (void *ctx, const BlockNumber *blks, const uint8 *imgs, int n, SiftErrBuf *err);
typedef SiftStatus (*SiftRecGetTryFn) (void *ctx, int idx, uint8 *out, SiftErrBuf *err);
typedef SiftStatus (*SiftRecNextTryFn) (void *ctx, uint8 *out, bool *found, SiftErrBuf *err);
typedef SiftStatus (*SiftRecPutTryFn) (void *ctx, const uint8 *raw, SiftErrBuf *err);
typedef SiftStatus (*SiftRetirePutFn) (void *ctx, uint64 derived_gen, const uint8 *data, uint32 len, SiftErrBuf *err);

typedef struct SiftCursorNodeOutC
{
	int			level;
	int			count;
	uint64		fence_first_gen;
	uint32		fence_first_gran;
	uint32		_pad0;
	uint64		fence_last_gen;
	uint64		fence_last_end;
	bool		store_leaf;
	uint8		_pad1[7];
	uint64		epoch_pages_read;
} SiftCursorNodeOutC;

typedef struct SiftFinishSourceOutC
{
	uint64		add_scanned_bytes;
	uint64		add_written_bytes;
	uint64		next_cursor_gen;
	uint64		preagg_stat_merges;
	uint64		preagg_stat_granules;
	uint32		next_cursor_granule;
	bool		inc_reused_batches;
	bool		set_yielded;
	bool		set_more;
	bool		copy_suffix;
} SiftFinishSourceOutC;

typedef struct SiftDerivedIoHostC
{
	void	   *ctx;
	SiftPageReadTryFn read_page;
	SiftMetaAllocTryFn alloc_meta;
	SiftPagesWriteTryFn write_pages;
} SiftDerivedIoHostC;

typedef struct SiftDerivedPgIoCtx
{
	Relation	index;
	SiftUncommittedGuard *guard;
} SiftDerivedPgIoCtx;

extern SiftDerivedIoHostC sift_derived_io_host_make(SiftDerivedPgIoCtx *ctx, Relation index, SiftUncommittedGuard *guard);
extern SiftStatus sift_derived_rec_get_try(void *ctx, int idx, uint8 *out, SiftErrBuf *err);
extern SiftStatus sift_derived_bsort_next_try(void *ctx, uint8 *out, bool *found, SiftErrBuf *err);

extern SiftStatus sift_rs_derived_read_epochs_io(const SiftDerivedIoHostC *host, const SiftDerivedWatermark *mark,
												 const SiftDerivedEpoch *check, SiftDerivedLedger *ledger,
												 bool *same_out, uint64 *pages_read_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_read_epoch_tree_io(const SiftDerivedIoHostC *host, const SiftDerivedWatermark *mark,
													 uint16 levels, uint32 expected_pages,
													 const SiftDerivedEpoch *check, SiftDerivedLedger *ledger,
													 bool *same_out, uint64 *pages_read_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_write_epochs_io(const SiftDerivedIoHostC *host, const SiftDerivedLedger *ledger,
												  const SiftDerivedLedger *old, uint64 generation, BlockNumber below,
												  BlockNumber *pages_out, BlockNumber *head_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_write_epoch_tree_io(const SiftDerivedIoHostC *host, const SiftDerivedLedger *ledger,
													  const SiftDerivedLedger *old, uint64 generation,
													  BlockNumber below, bool allow_lz4, BlockNumber *pages_out,
													  uint16 *levels_out, uint32 *npages_out, BlockNumber *root_out,
													  SiftErrBuf *err);
extern SiftStatus sift_rs_derived_v4_dir_write_stream(const SiftDerivedIoHostC *host, const SiftDerivedLedger *ledger,
													  void *stream_ctx, SiftRecNextTryFn stream_next,
													  uint64 generation, bool allow_lz4, BlockNumber **blocks_out,
													  int *nblocks_out, BlockNumber *root_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_v4_dir_write_cow(const SiftDerivedIoHostC *host, const SiftDerivedLedger *ledger,
												   const SiftDerivedLedger *previous, void *cur_ctx,
												   SiftRecGetTryFn cur_get, void *prev_ctx, SiftRecGetTryFn prev_get,
												   bool validate_only, const DerivedBranchEntry *root_branches,
												   int nroot_branches, uint64 generation, BlockNumber below,
												   bool allow_lz4, BlockNumber **blocks_out, int *nblocks_out,
												   uint64 *reused_out, BlockNumber *root_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_dir_touched_pages(const SiftDerivedLedger *previous, const SiftDerivedRecord *records,
													const uint64 *moved_gens, int nmoved, BlockNumber below,
													uint32 *out_touched, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_v2_v3_dir_write(const SiftDerivedIoHostC *host, const SiftDerivedLedger *ledger,
												  const SiftDerivedLedger *previous, void *cur_ctx,
												  SiftRecGetTryFn cur_get, void *stream_ctx, SiftRecNextTryFn stream_next,
												  void *prev_ctx, SiftRecGetTryFn prev_get, bool v3, bool legacy_21,
												  bool validate_only, const DerivedBranchEntry *root_branches,
												  int nroot_branches, uint64 generation, BlockNumber below,
												  BlockNumber **blocks_out, int *nblocks_out, uint64 *reused_out,
												  BlockNumber *root_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_dir_read_io(const SiftDerivedIoHostC *host, BlockNumber root_blk,
											  uint64 root_gen, uint32 nrecords, bool packed, bool slices,
											  bool expect_v3, bool expect_v4, bool header_only,
											  SiftDerivedRecord *first_out, void *sink_ctx, SiftRecPutTryFn sink_put,
											  SiftDerivedLedger *ledger, uint64 *pages_read_out,
											  uint64 *epoch_pages_read_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_cursor_read_node_io(const SiftDerivedIoHostC *host, BlockNumber blk,
													  uint64 root_gen, DirShape *shape, SiftDerivedLedger *ledger,
													  bool packed, bool slices, int level, int at,
													  uint64 wanted_gen, uint32 wanted_granule,
													  DerivedBranchEntry *v3_branch_out, BlockNumber *v2_branch_out,
													  SiftDerivedRecord *leaf_out, SiftCursorNodeOutC *node_out,
													  SiftErrBuf *err);
extern SiftStatus sift_rs_derived_lower_io(SiftDerivedLedger *ledger, SiftRecGetTryFn get_fn,
										   uint64 target_gen, int *pos_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_granule_pos_io(const SiftDerivedLedger *ledger, SiftRecGetTryFn get_fn,
												 uint64 src_gen, uint32 granule, int *pos_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_ledgers_equal_io(const SiftDerivedLedger *a, const SiftDerivedLedger *b,
												   SiftRecGetTryFn get_fn, bool payloads_only,
												   bool *same_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_retirement_diff_io(const SiftDerivedLedger *ledger,
													 const SiftDerivedLedger *previous, SiftRecGetTryFn get_fn,
													 void *sink_ctx, SiftRetirePutFn sink_put, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_finish_source(bool is_preagg, uint8 link_mode, uint64 src_gen,
												uint64 src_nbytes, uint32 src_ngranules, bool has_old,
												uint64 delta_bytes, uint64 delta_written, uint64 before_scanned,
												uint64 cur_scanned, bool merged, bool build_yielded,
												uint32 yield_granule, bool budget_hit,
												SiftFinishSourceOutC *out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_unsettled_carry_ok(const SiftDerivedLedger *previous, SiftRecGetTryFn get_fn,
													 int start_pos, uint64 src_gen, bool by_granule,
													 bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_reclaim_pre_coarse(BlockNumber blocks, bool is_preagg, uint64 reusable,
													 uint64 quarantine, uint64 struct_pending, uint64 total,
													 uint64 min_blocks, uint64 pre_bloat_pct, uint64 free_pct,
													 bool *clean_out, bool *need_bloat_out, bool *q_bloat_out,
													 SiftErrBuf *err);
extern SiftStatus sift_rs_derived_is_fresh_tail(BlockNumber nblocks, BlockNumber blocks_before,
												BlockNumber high_water, uint64 post_free, uint64 min_blocks,
												bool *out_fresh, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_eval_tail_cut(BlockNumber eff_hw, uint64 reusable, uint64 avail2,
												BlockNumber top, BlockNumber rehome_cut, uint64 min_blocks,
												uint64 pieces_pct, uint64 free_pct, uint64 move_blocks,
												BlockNumber *cut_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_derived_full_part_dirty_rows(bool has_old, uint64 src_nrows, uint64 src_ndead,
													   uint64 old_ndead, uint32 lookup_dirty_granules,
													   uint16 rebuild_reasons, bool patched,
													   uint64 *dirty_rows_out, uint16 *reasons_out,
													   SiftErrBuf *err);

#endif
