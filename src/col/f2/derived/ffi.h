#ifndef SIFT_COL_F2_DERIVED_FFI_H
#define SIFT_COL_F2_DERIVED_FFI_H

#include "col/f2/ffi.h"
#include "table/f2/ffi.h"
#include "col/f2/derived/derived.h"
#include "col/f2/proj/proj.h"
#include "core/sift_rs_ffi.h"

extern SiftColValue sift_derived_cell_value(const SiftCell *cell, int kind);

typedef struct SiftDerivedOutput
{
	struct SiftSpool *records;
	struct SiftBlockSort *sort;
	struct SiftSpool *pending;
	int			written;
	uint64 last_gen;
	bool lookup_refs;
	bool has_slices;
	bool has_contrib_nodes;
} SiftDerivedOutput;

typedef struct SiftDerivedCursor SiftDerivedCursor;

extern SiftDerivedCursor *sift_derived_cursor_open(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger);
extern const SiftDerivedRecord *sift_derived_cursor_find(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger,
														uint64 gen, uint32 granule, bool baseline);

extern void sift_derived_dir_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only,
								  SiftDerivedRecord *first);
struct SiftU64Set;

extern bool sift_derived_proj_spec(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, bool creating);

#define KEYED_LINK_MODE			0x80
#define HAS_DV_LINK_MODE		0x40
#define RESUME_LINK_MODE		0x20
#define HAS_LOOKUP_CERT_MODE	0x10
StaticAssertDecl((HAS_LOOKUP_CERT_MODE & (KEYED_LINK_MODE | HAS_DV_LINK_MODE | RESUME_LINK_MODE)) == 0,
				 "lookup certification requires a distinct directory flag");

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

typedef struct DerivedV4LeafHeader
{
	uint16					ncompact;
	uint16					nfull;
	uint16					nstamps;
	uint16					flags;
} DerivedV4LeafHeader;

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
#define V4_LEAF_CAP			(V4_LEAF_PAYLOAD / sizeof(SiftDerivedSliceRecord))
#define CERT_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark) - LOOKUP_CERT_BYTES) / sizeof(SiftDerivedRecord))
#define V3_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV3)) / sizeof(SiftDerivedRecord))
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

typedef SiftStatus (*SiftPageReadTryFn) (void *ctx, BlockNumber blk, uint8 *out, SiftErrBuf *err);
typedef SiftStatus (*SiftMetaAllocTryFn) (void *ctx, BlockNumber *out, SiftErrBuf *err);
typedef SiftStatus (*SiftPagesWriteTryFn) (void *ctx, const BlockNumber *blks, const uint8 *imgs, int n, SiftErrBuf *err);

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

#endif	/* SIFT_COL_F2_DERIVED_FFI_H */
