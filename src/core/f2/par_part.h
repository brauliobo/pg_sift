#ifndef SIFT_CORE_F2_PAR_PART_H
#define SIFT_CORE_F2_PAR_PART_H

#include "core/f2/manifest/manifest.h"
#include "core/scan_types.h"

/* The worker can reopen a part or L0 slab from its ref without rewalking the manifest. */
#define SIFT_PAR_PART_L0_SLAB		(UINT16_C(1) << 0)
#define SIFT_PAR_PART_ALL_VISIBLE	(UINT16_C(1) << 2)
#define SIFT_PAR_PART_HAS_PEND_DEL	(UINT16_C(1) << 3)

typedef struct SiftParPartRef
{
	SiftParPartHdr hdr;
	SiftPartDesc desc;
	uint64		part_id;
	uint64		manifest_gen;	/* where the chain's anchor is read: the partition's list (core/f2/manifest/manifest.h) */
	uint64		manifest_ver;	/* the version of the manifest the leader read the parts at: a participant's visibility fence starts from it */
	SiftColDeltaAnchor col_delta;	/* hydrated column delta anchor (or anchor_none) */
	BlockNumber l0_slab_blk;
	BlockNumber pend_del_blk;
	uint32		g_base;			/* the first granule of the unit, in its part */
	uint32		entry_flags;	/* SIFT_PARTENTRY_* of its partition: a participant reads the column delta chain the partition has, as the serial scan does */
	BlockNumber manifest_blk;
	BlockNumber l0_head;		/* L0 unit anchor (a slab or one shard) */
	BlockNumber pd_head;		/* hydrated pending-delete head (legacy == pend_del_blk; tail-backed == tv.pd_head) */
	uint8		key_lo[SIFT_BOUND_BYTES];
	uint32		cd_view_off;	/* byte offset of the captured column delta directory in the table's parallel view, zero when absent */
} SiftParPartRef;

StaticAssertDecl(offsetof(SiftParPartRef, hdr) == 0, "the scheduler reads the header at the start of a ref");
StaticAssertDecl(sizeof(SiftParPartRef) == 456, "a scan unit fits within eight cache lines");

static inline uint64
sift_par_part_est_work(const SiftPartDesc *d, uint32 ngranules)
{
	const uint64 denom = d->ngranules > 0 ? d->ngranules : Max(ngranules, 1U);
	const uint64 rows = (d->nrows / denom) * ngranules + (d->nrows % denom) * ngranules / denom;
	const uint64 bytes = (d->nbytes / denom) * ngranules + (d->nbytes % denom) * ngranules / denom;

	return Max((uint64) ngranules, rows + bytes / 64);
}

static inline void
sift_par_part_ref_set_entry(SiftParPartRef *ref, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 manifest_ver)
{
	ref->part_id = e->part_id;
	memcpy(ref->key_lo, e->key_lo, SIFT_BOUND_BYTES);
	ref->l0_slab_blk = e->l0_slab_blk;
	ref->pend_del_blk = e->pend_del_blk;
	ref->entry_flags = tv != NULL
		? ((e->flags & ~SIFT_PARTENTRY_HAS_COL_DELTA) | (tv->has_col_delta ? SIFT_PARTENTRY_HAS_COL_DELTA : 0))
		: e->flags;
	ref->manifest_gen = e->manifest_gen;
	ref->manifest_ver = manifest_ver;
	ref->manifest_blk = e->manifest_blk;
	ref->l0_head = tv != NULL ? tv->l0_head : e->l0_slab_blk;
	ref->pd_head = tv != NULL ? tv->pd_head : e->pend_del_blk;
	ref->col_delta = tv != NULL ? tv->col_delta : sift_col_delta_anchor_none();
}

static inline SiftPartitionEntry
sift_par_part_entry(const SiftParPartRef *ref)
{
	SiftPartitionEntry e = {
		.part_id = ref->part_id,
		.l0_slab_blk = ref->l0_slab_blk,
		.pend_del_blk = ref->pend_del_blk,
		.flags = ref->entry_flags,
		.manifest_gen = ref->manifest_gen,
		.manifest_blk = ref->manifest_blk,
	};

	memcpy(e.key_lo, ref->key_lo, SIFT_BOUND_BYTES);
	return e;
}

static inline SiftPartTailView
sift_par_part_tail_view(const SiftParPartRef *ref)
{
	return (SiftPartTailView) {
		.tail_blk = (ref->entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 ? ref->pend_del_blk : InvalidBlockNumber,
		.l0_head = ref->l0_head,
		.pd_head = ref->pd_head,
		.col_delta = ref->col_delta,
		.tail_backed = (ref->entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0,
		.has_col_delta = (ref->entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0,
	};
}

#endif
