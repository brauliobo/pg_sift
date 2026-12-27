#ifndef SIFT_F1_LANE_H
#define SIFT_F1_LANE_H
extern void (*const sift_vtbl_f1_host[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
#include "core/pg.h"
#include "core/f1/page.h"
#include "core/host.h"
#include "core/sift.h"
typedef struct SiftDirInner SiftDirInner;
typedef struct SiftDirChain
{
	BlockNumber root;
	uint32		nall;			/* the entries of the whole directory, which a read of a range leaves some of */
	uint32		ninner;
	SiftDirInner *inner;
	uint32		nleaves;
	SiftChainRef *leaf;
	BlockNumber *blocks;
	int			nblocks;
	int			maxblocks;
} SiftDirChain;
typedef struct SiftDirPart SiftDirPart;
extern int	sift_dirchain_parts(const SiftDirChain *chain, SiftDirPart **parts);
extern int	sift_dirchain_read(Relation index, BlockNumber root, uint64 version, int room, SiftSegEntry **segs, SiftDirChain *chain);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_dir_flat_max;
extern PGDLLIMPORT int sift_test_dir_leaf_max;
extern PGDLLIMPORT int sift_test_dir_root_max;
#endif
typedef struct SiftLanePageHead
{
	BlockNumber next;
	uint16		nrecs;			/* records started on this page (deleted included) */
	uint16		flags;			/* SIFT_WBUFPAGE_* */
} SiftLanePageHead;
StaticAssertDecl(offsetof(SiftWbufPageHeaderData, next) == offsetof(SiftLanePageHead, next) &&
				 offsetof(SiftWbufPageHeaderData, ndocs) == offsetof(SiftLanePageHead, nrecs) &&
				 offsetof(SiftWbufPageHeaderData, flags) == offsetof(SiftLanePageHead, flags),
				 "lane page heads must agree with the store's view of a write buffer page");
#define SiftLaneHdr(page)		((SiftWbufHeaderData *) SiftPageGetData(page))
#define SiftLaneHead(page)		((SiftLanePageHead *) SiftPageGetData(page))
#define SiftLaneRoom(page)		(SIFT_PAGE_PAYLOAD - SiftPageGetUsed(page))
extern void sift_lane_init_page(Page page, Size hdrsize);
extern uint32 sift_lane_npages(const SiftWbufHeaderData *hdr);
extern Buffer sift_lane_read_locked(Relation index, BlockNumber blk, int mode);
extern void sift_lane_read_header(Relation index, const SiftSegEntry *e, SiftWbufHeaderData *hdr);
#define sift_lane_seal ((uint64 (*)(Relation index, bool force, Size hdrsize, uint16 format, uint16 flags, uint32 limit, bool (*has_records) (Relation, const SiftSegEntry *))) sift_vtbl_f1_host_pg[42])
extern uint64 sift_lane_rotate(Relation index, Size hdrsize, uint16 format, uint16 flags);
extern Buffer sift_lane_lock_tail(Relation index, uint64 gen, const BlockNumber *tail, int nlanes, int *lane);
typedef void (*SiftLaneFill) (Page cur, Page np, Page hp, void *arg);
extern Buffer sift_lane_grow(Relation index, uint64 gen, BlockNumber hdr_blk, int lane, Buffer cur, Size hdrsize, uint32 limit, SiftLaneFill fill, void *arg, bool *crossed);
typedef void (*SiftLaneLinkFill) (Page cur, Page np, void *arg);
#define SIFT_EDIT_HEAD	96
#define SIFT_EDIT_EXTRA	64
#define SIFT_EDIT_PAGES	3
typedef struct SiftPageEdit
{
	Buffer		buf;
	Page		page;
	const char *before;
	Size		headlen;
	uint16		lower;
	Size		extra_off;
	Size		extra_len;
	SiftPageOpaqueData special;	/* the special space before: a change does not touch it */
	char		head[SIFT_EDIT_HEAD];
	char		extra[SIFT_EDIT_EXTRA];
#ifdef USE_ASSERTION_CHECKING
	char		image[BLCKSZ];		/* the page before: the logged regions must rebuild the page from it */
#endif
} SiftPageEdit;
extern void sift_page_edit_begin(SiftPageEdit *e, Buffer buf, Size headlen);
extern void sift_page_edit_extra(SiftPageEdit *e, Size off, Size len);
extern void sift_page_edit_end(Relation index, SiftPageEdit *e, int n);
typedef struct SiftLaneIter
{
	Relation	index;
	const SiftSegEntry *entry;
	BlockNumber head[SIFT_LANES];
	int			lane;			/* next lane to start */
	BlockNumber nextblk;		/* next page of the current lane */
	BlockNumber blk;			/* the page last copied */
	bool		(*skip) (void *arg, Page src);	/* judged on the page in the buffer: true copies only its head (skipped is set) */
	void	   *skip_arg;
	bool		skipped;
} SiftLaneIter;
extern void sift_lane_iter_init(SiftLaneIter *it, Relation index, const SiftSegEntry *entry);
extern bool sift_lane_iter_next(SiftLaneIter *it, Page dst, Size hdrsize);
typedef int (*SiftLaneCollect) (void *arg, Page page, Size *offs, ItemPointerData *tids);
typedef void (*SiftLaneFlag) (Page page, Size off);
extern int64 sift_lane_bulkdelete(Relation index, const SiftSegEntry *entry, Size hdrsize, Size minrec, Page scratch,
								  SiftLaneCollect collect, SiftLaneFlag flag, void *arg,
								  IndexBulkDeleteCallback cb, void *cbstate, IndexBulkDeleteResult *stats);
extern BlockNumber *sift_lane_blocks(Relation index, const SiftSegEntry *entry, int *n);
extern SiftExtent *sift_lane_extents(Relation index, const SiftSegEntry *entry, int *n);
typedef struct SiftPartOf SiftPartOf;
typedef struct SiftDirParts
{
	SiftPartOf *of;
	int			n;
	int			max;
} SiftDirParts;
extern void sift_dirpart_mutate(SiftDirParts *e, const SiftDirChange *chg, SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra);
#define sift_dirpart_leave ((void (*)(SiftDirParts *e)) sift_vtbl_f1_host[23])
extern int	sift_dir_parts_read(Relation index, const SiftDirSnapshot *snap, SiftSegEntry **segs, SiftDirPart **parts);
#include "access/transam.h"
#include "datatype/timestamp.h"
#include "storage/bufmgr.h"
#include "storage/bulk_write.h"
#include "core/runtime.h"
#define META(page)	((SiftMetaPageData *) SiftPageGetData(page))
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
static inline Buffer
read_share_locked(Relation index, BlockNumber blkno)
{
	Buffer		buf = ReadBufferExtended(index, MAIN_FORKNUM, blkno, RBM_NORMAL, sift_maint_ring);
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	return buf;
}
static inline Buffer
new_locked(Relation index, BlockNumber blkno)
{
	return ReadBufferExtended(index, MAIN_FORKNUM, blkno, RBM_ZERO_AND_LOCK, sift_maint_ring);
}
extern Buffer lock_meta(Relation index, int mode);
extern void store_update(Relation index, const SiftDirChange *chg, bool publish, SiftWriteTarget *published);
extern BlockNumber alloc_blocks(Relation index, Buffer metabuf, uint32 want, uint32 min, uint32 *got);
extern BlockNumber alloc_blocks_below(Relation index, Buffer metabuf, uint32 want, uint32 min, BlockNumber limit, uint32 *got);
#include "postgres.h"
#ifdef SIFT_TESTING
#include "access/generic_xlog.h"
#include "access/relation.h"
#include "funcapi.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/inval.h"
#include "utils/timestamp.h"
#include "core/ffi.h"
#include "core/f1/page.h"
#include "core/scan_types.h"
#define MAINT_LOCK(index, mode)	LockPage(index, SIFT_MAINT_LOCK_BLKNO, mode)
#define MAINT_UNLOCK(index, mode) UnlockPage(index, SIFT_MAINT_LOCK_BLKNO, mode)
extern int64 sweep(Relation index);
#define sift_test_dir_parts_srf ((int (*)(FunctionCallInfo fcinfo, Relation index, SiftSegEntry **segs, SiftDirPart **parts)) sift_vtbl_runtime_host_pg_testing[17])
#endif							/* SIFT_TESTING */
#endif /* SIFT_F1_LANE_H */
