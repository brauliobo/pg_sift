/*
 * col/pend_del.h - the pending deletes of a partition (format major 2): rows deleted one at a time are appended as (tid, xmax, cmax) to a chain of pages that hangs from the
 * partition's entry, under the partition's lock, without a read of any part. Readers check the chain (a few pages) for the TIDs they meet; a fold (col/delete.h) resolves the
 * TIDs into the deletion vectors of the parts and drops the chain.
 */
#ifndef SIFT_PEND_DEL_H
#define SIFT_PEND_DEL_H

#include "core/host.h"
#include "core/bounds.h"

#include "col/granule/granule.h"
#include "core/f2/manifest/manifest.h"
#include "core/xlog.h"

#define SIFT_PEND_DEL_MAGIC		0x5044454CU		/* "PDEL" */
#define SIFT_PEND_DEL_SEALED	(UINT16_C(1) << 0)
#define SIFT_PEND_DEL_WAITING	(UINT16_C(1) << 5)
#define SIFT_PEND_DEL_WAIT_INDEX	(UINT16_C(1) << 6)
#define SIFT_PEND_DEL_WAIT_SLAB	(UINT16_C(1) << 7)
#define SIFT_PEND_DEL_WAIT_MASK	(SIFT_PEND_DEL_WAITING | SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB)
#define SIFT_PEND_DEL_PAGES_MASK	UINT16_C(0xFF00)

StaticAssertDecl((SIFT_PEND_DEL_WAIT_MASK & SIFT_PEND_DEL_PAGES_MASK) == 0, "waiting flags must preserve the reverse-chain count");

typedef struct SiftPendDelRec
{
	uint64		tid;			/* (block << 16) | offset */
	TransactionId xmax;
	CommandId	cmax;
} SiftPendDelRec;

StaticAssertDecl(sizeof(SiftPendDelRec) == 16, "SiftPendDelRec must be 16 bytes");

/*
 * An address uses 48 bits. The delete of the version an UPDATE replaced is two adjacent records, never cut by a page: {old | SIFT_PD_TID_UPDATED, xmax, cmax} and the successor
 * {new | SIFT_PD_TID_SUCC, InvalidTransactionId, 0}. A transaction that waited for the row finds where it went there when the lock table has lost it; a fold into the deletion
 * vectors (sift_pend_del_unpair) keeps the pair until the deleter is past every horizon.
 */
#define SIFT_PD_TID_MASK		((UINT64CONST(1) << 48) - 1)

typedef struct SiftPendDelPageData
{
	uint32		magic;
	uint16		flags;
	uint16		nrecs;
	uint32		crc32c;
	union
	{
		BlockNumber next_blk;	/* a forward chain (flags bits 8..15 are 0): the newer page */
		BlockNumber prev_blk;	/* a reverse chain: the older page; flags bits 8..15 are the pages of the chain */
	};
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	SiftPendDelRec recs[FLEXIBLE_ARRAY_MEMBER];
} SiftPendDelPageData;

StaticAssertDecl(offsetof(SiftPendDelPageData, recs) == 32, "SiftPendDelPageData header is 32 bytes");

#define SIFT_PEND_DEL_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftPendDelPageData, recs)) / sizeof(SiftPendDelRec))

typedef struct SiftXlPdAppend
{
	uint64		gen;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	BlockNumber prev_blk;
	uint32		part_id;
	uint16		take;
	uint16		held;
	uint16		add_flags;
	uint16		is_new;
} SiftXlPdAppend;

StaticAssertDecl(sizeof(SiftXlPdAppend) == 40, "SiftXlPdAppend must be 40 bytes");

extern void sift_pd_apply(Page page, const SiftXlPdAppend *rec, const SiftPendDelRec *enc);
extern Buffer sift_pd_lock_page(Relation rel, BlockNumber blk, uint32 part_id, int lockmode);
extern void sift_pd_xlog_append(Relation rel, Buffer buf, const SiftXlPdAppend *rec, const SiftPendDelRec *enc);

/* The records as the last of the tail page of the chain at head, registered in x with its buffer locked; false, with nothing registered, when they do not fit it or the chain has the pages that fold it */
/*
 * A page of the metadata area and the generation it is formatted with, taken before the buffer of a slab or of pending deletes is locked: taking one locks the allocator and Block 0, which the
 * lock order puts before those buffers. A page taken and not written goes back with sift_meta_new_release.
 */
typedef struct SiftMetaNew
{
	BlockNumber blk;
	uint64		gen;
} SiftMetaNew;

/* The records of the chain at head, in order, and the blocks of its pages */
extern SiftPendDelRec *sift_pend_del_read(Relation rel, uint64 part_id, BlockNumber head, int *n, BlockNumber **pages, int *npages);

/* The unsettled records above the settled pages: what a SELECT scan needs (settled update pairs are already in the deletion vectors) */
extern SiftPendDelRec *sift_pend_del_read_live(Relation rel, uint64 part_id, BlockNumber head, int *n);

/* Whether a fold of the chain of the partition would resolve a plain delete or drop a pair: false while every record is a pair whose deleter some snapshot may still wait for */
extern uint16 sift_pend_del_wait_reason(Relation rel, bool slab_busy);
extern void sift_pend_del_request_ready(Relation rel, uint64 part_id, const uint8 *key_lo);
extern void sift_pend_del_request_ready_at(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, bool head_ready);

#ifdef SIFT_TESTING
extern uint64 sift_pend_del_reads;
#endif

/*
 * The addresses a reader met in the pending deletes of a partition and the snapshot sees deleted, as a set: the range and the blocks of the addresses (the blocks as the bloom of a
 * granule's entry in SEC_TID_INDEX does) tell most granules in three comparisons that none of their rows is in it, and the rest ask the hash, not a binary search for each row.
 */
typedef struct SiftPendDelIndex
{
	uint64		tid_min;
	uint64		tid_max;
	uint64		blk_bloom;
	uint32		n;
	uint32		mask;			/* the slots of htab less one: a power of two, at least twice n */
	uint64	   *htab;			/* an address in the slot of its hash, 0 for a free one (an address has an offset, so is not 0) */
	bool		(*lookup) (void *, uint64);
	void	   *arg;
	const struct SiftPendDelIndex *parent;	/* a set built once for a scan (its transaction's staged deletes) that this one adds to; not owned */
} SiftPendDelIndex;

static inline SiftPendDelIndex *
sift_pdel_lookup(bool (*lookup) (void *, uint64), void *arg)
{
	sift_phase_visit(sift_resource_id(col_stage_delete, pdel_lookup_visits, count));
	if (lookup == NULL)
		return NULL;
	SiftPendDelIndex *px = palloc0(sizeof(*px));

	px->lookup = lookup;
	px->arg = arg;
	px->tid_max = px->blk_bloom = PG_UINT64_MAX;
	return px;
}

/* The set of the n addresses (n > 0, in any order) */
extern SiftPendDelIndex *sift_pdel_idx_build(const uint64 *tids, int n);

/* The set of the addresses of disk, added to parent: parent itself when disk is empty (NULL when both are); the envelope of the set is that of both */
extern SiftPendDelIndex *sift_pdel_idx_chain(const uint64 *disk, int ndisk, const SiftPendDelIndex *parent);

/* Frees px unless it is the parent that sift_pdel_idx_chain gave back */
extern void sift_pdel_idx_release(SiftPendDelIndex *px, const SiftPendDelIndex *parent);

static inline bool
sift_pdel_idx_may_hit_granule(const SiftPendDelIndex *px, const SiftTidIndexEntry *ix)
{
	return ix->tid_max >= px->tid_min && ix->tid_min <= px->tid_max && (ix->blk_bloom & px->blk_bloom) != 0;
}

static inline bool
sift_pdel_idx_has(const SiftPendDelIndex *px, uint64 tid)
{
	for (; px != NULL; px = px->parent)
	{
		if (px->lookup != NULL)
			return px->lookup(px->arg, tid);
		for (uint32 slot = (uint32) ((tid * UINT64CONST(0x9E3779B97F4A7C15)) >> 32) & px->mask; px->htab[slot] != 0; slot = (slot + 1) & px->mask)
			if (px->htab[slot] == tid)
				return true;
	}
	return false;
}

#endif							/* SIFT_PEND_DEL_H */
