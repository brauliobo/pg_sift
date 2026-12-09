/*
 * core/page.h - on-disk page envelope. Changing anything here
 * requires a SIFT_FORMAT_MAJOR or _MINOR bump.
 *
 * Every page: standard PageHeader + SiftPageOpaqueData special space, and
 * pd_upper == pd_special. Content lives in [SIFT_PAGE_DATA_OFFSET, pd_lower):
 * generic WAL and full-page images treat [pd_lower, pd_upper) as a hole and
 * replay it as zeros, so pd_lower must always cover every used byte.
 * Data pages carry a raw byte stream of SIFT_PAGE_PAYLOAD bytes.
 */
#ifndef SIFT_PAGE_H
#define SIFT_PAGE_H

#include "core/host.h"

#define SIFT_METAPAGE_BLKNO		0

typedef enum SiftPageType
{
	SIFT_PT_META = 1,
	SIFT_PT_DIRECTORY,
	SIFT_PT_SEGHEADER,			/* immutable segment header */
	SIFT_PT_DATA,				/* immutable segment byte stream */
	SIFT_PT_LIVE,				/* liveness bits / dirty-SB bitmap */
	SIFT_PT_WBUFHEADER,			/* write buffer lane headers */
	SIFT_PT_WBUFDATA,			/* write buffer doc records */
	SIFT_PT_FREELIST,			/* free extent records */
	SIFT_PT_FREE,				/* unused, reclaimable */
	SIFT_PT_DIRROOT,			/* root of a chained directory (SiftChainRootData): gen = the directory version that wrote it */
	SIFT_PT_DIRLEAF,			/* run of directory entries of a chained directory (SiftChainLeafData): gen = the directory version that wrote it */
	/* Format major 2 (core/meta.h): the page types of the partitioned manifest, the extent allocator and the mutation layer; META, DATA and FREE are shared with the above */
	SIFT_PT_PARTDIR = 32,		/* level-1 partition directory node (core/manifest.h) */
	SIFT_PT_PARTLIST,			/* level-2 part list of one partition (core/manifest.h) */
	SIFT_PT_PARTHDR,			/* part header with its section directory (col/part_format.h) */
	SIFT_PT_EXTLIST,			/* indirect extent list of a part (core/extent.h) */
	SIFT_PT_DELVEC,				/* deletion vector (col/delvec.h) */
	SIFT_PT_L0_SLAB,			/* OLTP micro-batches of one partition (col/l0_slab.h) */
	SIFT_PT_PEND_DEL,			/* pending deletes of one partition (col/pend_del.h) */
	SIFT_PT_FSM_META,			/* allocator root (core/fsm.h) */
	SIFT_PT_FSM_PAGE,			/* allocator extent list (core/fsm.h) */
	SIFT_PT_SCOPEDIR,			/* copy on write directory of the scope summary parts (core/manifest.h) */
	SIFT_PT_COL_DELTA,			/* reserved */
	SIFT_PT_PACKED_PART,		/* sealed container of up to 16 tiny inline parts (col/part_format.h) */
	/* 44 retired (was SIFT_PT_PROJDIR) */
	SIFT_PT_TIERDIR = 45,		/* chained copy on write directory of the remote parts of a relation and their time to live ("TRDR", core/f2/tier.h) */
	SIFT_PT_KEYJRNL,			/* the key journal of a parent index: its header and the pages of its records ("KJRN", col/f2/journal.h) */
	SIFT_PT_COL_DELTA_DIR,		/* radix-indexed directory of SIFT_PT_COL_DELTA data pages ("CDDR", table/f2/col_delta/dir.h) */
	SIFT_PT_FSM_SLABS,			/* a page of the chain of the metadata slabs that the allocator root has no room for ("FSLB", core/f2/fsm/fsm.h) */
	SIFT_PT_PART_TAIL			/* mutable per-partition tail page ("PTAL", core/f2/manifest/tail.h) */,
	SIFT_PT_DERIVED_LINK = 50	/* "DLNK" */
} SiftPageType;

StaticAssertDecl(SIFT_PT_SCOPEDIR == 41, "SIFT_PT_SCOPEDIR is page type 41");
StaticAssertDecl(SIFT_PT_PACKED_PART == 43, "SIFT_PT_PACKED_PART is page type 43");
StaticAssertDecl(SIFT_PT_TIERDIR == 45, "SIFT_PT_TIERDIR is page type 45");
StaticAssertDecl(SIFT_PT_KEYJRNL == 46, "SIFT_PT_KEYJRNL is page type 46");
StaticAssertDecl(SIFT_PT_COL_DELTA_DIR == 47, "SIFT_PT_COL_DELTA_DIR is page type 47");
StaticAssertDecl(SIFT_PT_FSM_SLABS == 48, "SIFT_PT_FSM_SLABS is page type 48");
StaticAssertDecl(SIFT_PT_PART_TAIL == 49, "SIFT_PT_PART_TAIL is page type 49");
StaticAssertDecl(SIFT_PT_DERIVED_LINK == 50, "SIFT_PT_DERIVED_LINK is page type 50");

typedef struct SiftPageOpaqueData
{
	uint16		type;			/* SiftPageType */
	uint16		flags;
	uint32		part_id;		/* owning partition of a format major 2 page, 0 for the pages that belong to none (meta, allocator) and for all of format major 1 */
	uint64		gen;			/* owning segment generation; 0 for meta/dir */
} SiftPageOpaqueData;

typedef SiftPageOpaqueData *SiftPageOpaque;

#define SiftPageGetOpaque(page) ((SiftPageOpaque) PageGetSpecialPointer(page))
#define SIFT_PAGE_DATA_OFFSET	MAXALIGN(SizeOfPageHeaderData)
#define SIFT_PAGE_PAYLOAD \
	(BLCKSZ - SIFT_PAGE_DATA_OFFSET - MAXALIGN(sizeof(SiftPageOpaqueData)))
/*
 * A byte array that spans pages (a bitmap, a table of fixed-width slots) keeps SIFT_PAGE_PAYLOAD bytes of it on each page: its logical byte b is the
 * byte SIFT_PAYLOAD_OFF(b) of the page SIFT_PAYLOAD_PAGE(b) of the run, and n bytes take SIFT_PAYLOAD_PAGES(n) pages. This is the one place that splits an
 * offset over pages; an offset that is used inside a page without it ends in the special space or past the page (core/xlog.h refuses the write).
 */
#define SIFT_PAYLOAD_PAGE(b)	((b) / SIFT_PAGE_PAYLOAD)
#define SIFT_PAYLOAD_OFF(b)		((b) % SIFT_PAGE_PAYLOAD)
#define SIFT_PAYLOAD_PAGES(n)	(((n) + SIFT_PAGE_PAYLOAD - 1) / SIFT_PAGE_PAYLOAD)
#define SIFT_PAYLOAD_BYTES(np)	((uint64) (np) * SIFT_PAGE_PAYLOAD)
#define SiftPageGetData(page)	((char *) (page) + SIFT_PAGE_DATA_OFFSET)
#define SiftPageGetUsed(page)	((uint32) (((PageHeader) (page))->pd_lower - SIFT_PAGE_DATA_OFFSET))
#define SiftPageSetUsed(page, n) (((PageHeader) (page))->pd_lower = SIFT_PAGE_DATA_OFFSET + (n))

/* A page as the index lays it out: pd_upper == pd_special in front of the special space, and the bytes in use inside the payload */
static inline bool
sift_page_layout_ok(const char *page)
{
	const PageHeaderData *ph = (const PageHeaderData *) page;

	uint16		lower = __atomic_load_n(&ph->pd_lower, __ATOMIC_RELAXED);

	return ph->pd_special == BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData)) && ph->pd_upper == ph->pd_special &&
		lower >= SIFT_PAGE_DATA_OFFSET && lower <= ph->pd_upper;
}

#endif							/* SIFT_PAGE_H */
