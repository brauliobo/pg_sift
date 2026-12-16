/*
 * core/f1/store/int.h - shared between the files of the page and extent store (store.c, freelist.c, writer.c, reader.c,
 * relocate.c, verify.c).
 */
#ifndef SIFT_CORE_STORE_INT_H
#define SIFT_CORE_STORE_INT_H

#include "access/transam.h"
#include "datatype/timestamp.h"
#include "storage/bufmgr.h"
#include "storage/bulk_write.h"

#include "core/maint/pacer.h"
#include "core/f1/store/store.h"

#define FIRST_DATA_BLKNO	(SIFT_DIRECTORY_BLKNO + 1)

#define META(page)	((SiftMetaPageData *) SiftPageGetData(page))
#define DIR(page)	((SiftDirectoryData *) SiftPageGetData(page))
#define FL(page)	((SiftFreeListData *) SiftPageGetData(page))
#define DIR_USED(n)	(offsetof(SiftDirectoryData, segs) + (n) * sizeof(SiftSegEntry))
#define DIR_CHAINED_USED	(offsetof(SiftDirectoryData, segs) + sizeof(BlockNumber))
#define FL_USED(n)	(offsetof(SiftFreeListData, ext) + (n) * sizeof(SiftFreeExtent))
#define ULL(x)		((unsigned long long) (x))

#define corrupt SIFT_CORRUPT

struct SiftWriteTarget
{
	Relation	index;
	SiftWriteMode mode;
	BulkWriteState *bulk;		/* BULK, INIT */
	uint16		bulk_pages;
	uint16		bulk_taken;
	uint16		bulk_active;
	BlockNumber next;			/* BULK, INIT: first unused block */
	bool		have_meta;
	SiftMetaPageData meta;		/* BULK, INIT: written at finish */
	SiftExtent *spare;			/* allocated, never written */
	int			nspare;
	int			maxspare;
	SiftExtent *taken;			/* SHARED: every block taken from the store and not given back yet */
	int			ntaken;
	int			maxtaken;
	uint64		expect;			/* SHARED: blocks the streams are expected to need, 0 = unknown */
	bool		paced;
#ifdef SIFT_TESTING
	int			npages;			/* SHARED: pages written, for sift_test_fail_pages */
#endif
};

/* Records to add to the free list, and where they go */
typedef struct FreePlan
{
	SiftFreeExtent *ext;
	int			n;
	Buffer		flbuf;			/* existing page with room, locked */
	BlockNumber newhead;		/* or new pages, already logged */
} FreePlan;

/* The free list read into memory */
typedef struct FreeChain
{
	SiftFreeExtent *ext;		/* every record; those past the horizon are made reusable (safexid cleared) */
	int			n;
	int			maxext;
	BlockNumber *page;			/* the pages of the list itself */
	int			npages;
	int			maxpage;
	int			cleared;		/* records this read made reusable */
	FullTransactionId newest;	/* the newest safexid among them */
	Relation	index;
	FullTransactionId horizon;
} FreeChain;

static inline Buffer
read_locked(Relation index, BlockNumber blkno, int mode)
{
	Buffer		buf = ReadBufferExtended(index, MAIN_FORKNUM, blkno, RBM_NORMAL, sift_maint_ring);

	LockBuffer(buf, mode);
	return buf;
}

/* A block we own: old content is irrelevant, skip the read */
static inline Buffer
new_locked(Relation index, BlockNumber blkno)
{
	return ReadBufferExtended(index, MAIN_FORKNUM, blkno, RBM_ZERO_AND_LOCK, sift_maint_ring);
}

static inline bool
space_fits(const SiftFreeExtent *e, uint32 min, BlockNumber limit)
{
	return e->nblocks >= min && e->start < limit && min <= limit - e->start;
}

/* space mode (freelist.c) */
extern uint64 space_written;
extern bool space_exclusive;
extern BlockNumber space_limit;

/* store.c */
extern Buffer lock_meta(Relation index, int mode);
extern void invalidate_mapping(Relation index);
extern void store_update(Relation index, const SiftDirChange *chg, bool publish, SiftWriteTarget *published);

/* freelist.c */
extern int	cmp_extent(const void *a, const void *b);
extern BlockNumber alloc_blocks(Relation index, Buffer metabuf, uint32 want, uint32 min, uint32 *got);
extern BlockNumber alloc_blocks_below(Relation index, Buffer metabuf, uint32 want, uint32 min, BlockNumber limit, uint32 *got);
extern bool free_blocks_below(Relation index, Buffer metabuf, BlockNumber limit, uint64 need);
extern void read_chain(Relation index, Buffer metabuf, FreeChain *c, FullTransactionId horizon);
extern void free_chain(FreeChain *c);
extern void prepare_free(Relation index, Buffer metabuf, const SiftExtent *release, int nrelease,
						 FullTransactionId safexid, FreePlan *plan);
extern void apply_free(SiftMetaPageData *meta, Page flpage, const FreePlan *plan);

#endif
