#ifndef SIFT_DERIVED_LEDGER_DIR_INT_H
#define SIFT_DERIVED_LEDGER_DIR_INT_H

#include "col/f2/derived/ledger_dir.h"

#define GRANULE_DIR_MAGIC		UINT32_C(0x50474431)
#define KEYED_DIR_MAGIC			UINT32_C(0x50474432)
#define DERIVED_DIR_V3_MAGIC	UINT32_C(0x50474433)
#define EPOCH_MAGIC				UINT32_C(0x50474531)
#define EPOCH_REV_MAGIC			UINT32_C(0x50474532)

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
StaticAssertDecl(offsetof(GranuleDirPage, crc32c) == SIFT_PAGE_CRC_OFF, "granule directory CRC offset");

#define DIR_HEADER			offsetof(GranuleDirPage, entries)
#define LEAF_CAP			((SIFT_PAGE_PAYLOAD - DIR_HEADER) / sizeof(SiftDerivedRecord))
#define CERT_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark) - LOOKUP_CERT_BYTES) / sizeof(SiftDerivedRecord))
#define V3_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV3)) / sizeof(SiftDerivedRecord))
#define BRANCH_CAP			((SIFT_PAGE_PAYLOAD - DIR_HEADER) / sizeof(BlockNumber))
#define KEYED_BRANCH_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark)) / sizeof(BlockNumber))
#define CERT_BRANCH_CAP		((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark) - LOOKUP_CERT_BYTES) / sizeof(BlockNumber))
#define V3_BRANCH_CAP		((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV3)) / sizeof(DerivedBranchEntry))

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
	SiftDerivedRecord leaf[LEAF_CAP];
	int			count;
	SiftDerivedRecord result[2];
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
extern Size sift_derived_inline_epochs(const SiftDerivedWatermark *mark);
extern bool sift_derived_read_epochs(Relation index, const SiftDerivedWatermark *mark,
									 const SiftDerivedEpoch *check, SiftDerivedLedger *ledger);
extern BlockNumber sift_derived_write_epochs(Relation index, const SiftDerivedLedger *ledger,
											 const SiftDerivedLedger *old, uint64 gen,
											 SiftUncommittedGuard *guard, BlockNumber *pages, BlockNumber below);

extern void sift_derived_v3_decode_root(Relation index, BlockNumber blk, const GranuleDirPage *page,
										int nrecords, SiftDerivedLedger *ledger, uint32 *leaves_out);
extern void sift_derived_v3_encode_root(const SiftDerivedLedger *ledger, const SiftDerivedWatermark *validated,
										DerivedRootV3 *out);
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
