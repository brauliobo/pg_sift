#ifndef SIFT_DERIVED_LEDGER_DIR_INT_H
#define SIFT_DERIVED_LEDGER_DIR_INT_H

#include "col/f2/derived/ledger_dir.h"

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

typedef struct DerivedPayloadSlice
{
	int					start;
	int					count;
	int					prior_leaf;
	BlockNumber			block;
	DerivedBranchEntry	sep;
	bool				reused;
} DerivedPayloadSlice;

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
sift_derived_record_max_subkey(const SiftDerivedLedger *ledger, const SiftDerivedRecord *r)
{
	if (ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS)
		return (uint64) r->granule + sift_derived_granule_span(r) - 1;
	if (ledger->header.link_mode == SIFT_DERIVED_MULTI_GEN)
		return r->link.derived_gen;
	return 0;
}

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
extern int sift_derived_epoch_tree_max_pages(uint32 n);
extern uint64 sift_derived_epoch_digest(const SiftDerivedEpoch *epochs, uint32 count);
extern Size sift_derived_inline_epochs(const SiftDerivedWatermark *mark);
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
extern void sift_derived_flush_pages(Relation index, BlockNumber *pending, int *nwrites,
									 void (*fill) (char *image, int p, const BlockNumber *blocks, int nblocks, void *arg),
									 void *arg);
extern void sift_derived_v3_apply_root_fields(Relation index, BlockNumber blk, const GranuleDirPage *page,
											  const DerivedRootV3 *root, int nrecords, SiftDerivedLedger *ledger);
extern void sift_derived_read_root_branches_raw(Relation index, BlockNumber root_blk, uint64 gen,
												uint32 magic, Size root_ext_sz, DerivedBranchEntry *out, int n);
#ifdef SIFT_TESTING
extern void sift_test_derived_read_state(Oid relid, SiftDerivedLedger *ledger, int *levels_out, int *nleaves_out);
#endif
extern void sift_derived_v3_decode_root(Relation index, BlockNumber blk, const GranuleDirPage *page,
										int nrecords, SiftDerivedLedger *ledger, uint32 *leaves_out);
extern void sift_derived_v3_encode_root(const SiftDerivedLedger *ledger, const SiftDerivedWatermark *validated,
										DerivedRootV3 *out);
extern void sift_derived_v4_decode_root(Relation index, BlockNumber blk, const GranuleDirPage *page,
										int nrecords, SiftDerivedLedger *ledger, uint32 *leaves_out);
extern void sift_derived_v4_encode_root(const SiftDerivedLedger *ledger, const SiftDerivedWatermark *validated,
										uint64 epoch_digest, uint16 epoch_levels, uint32 epoch_pages,
										DerivedRootV4 *out);
extern void sift_derived_v4_read_root_branches(Relation index, BlockNumber root_blk, uint64 gen,
											   DerivedBranchEntry *out, int n);
extern void sift_derived_v4_leaf_decode(Relation index, BlockNumber blk, const char *payload, Size payload_len,
										int n, SiftDerivedRecord *out, Size *used_out);
extern void sift_derived_v4_leaf_decode_one(Relation index, BlockNumber blk, const char *payload, Size payload_len,
											int n, int idx, SiftDerivedRecord *out);
extern BlockNumber sift_derived_v4_dir_write(Relation index, const SiftDerivedLedger *ledger,
											 const SiftDerivedLedger *previous, uint64 gen,
											 SiftUncommittedGuard *guard, BlockNumber **blocks, int *nblocks,
											 BlockNumber below);
extern void sift_derived_v3_check_branch(Relation index, BlockNumber blk, const DerivedBranchEntry *entries,
										 int n, bool root, int total_records);
extern void sift_derived_v3_read_root_branches(Relation index, BlockNumber root_blk, uint64 gen,
											   DerivedBranchEntry *out, int n);
extern DerivedBranchEntry sift_derived_v3_branch_summary(const DerivedBranchEntry *children, int n, BlockNumber blk);
extern bool sift_derived_v3_branch_reusable(const DirShape *shape, const DirShape *old, const BlockNumber *pages,
											const BlockNumber *old_blocks, int level, int at, int n);
extern const SiftDerivedRecord *sift_derived_v3_cursor_find(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger,
															uint64 gen, uint32 granule, SiftDerivedRecord *result,
															void (*load_child)(SiftDerivedCursor *cursor,
																			   const SiftDerivedLedger *ledger,
																			   BlockNumber blk, int level, int at));

#endif
