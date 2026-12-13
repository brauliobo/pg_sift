/*
 * col/f2/proj/overlay.h - what a projection part answers for a base part that has changed since the link was made: the pure rules of f2_proj.h's sift_proj_serve_part and the exact sets of rows an
 * overlay takes away. Nothing here reads a page or knows a host: the host hands in the facts of the part, the dead rows of its deletion vector, the pending deletes of its partition and the heap
 * blocks that are not all-visible, and gets back what to read and which rows of a granule to take away, each once.
 */
#ifndef SIFT_F2_PROJ_OVERLAY_H
#define SIFT_F2_PROJ_OVERLAY_H

#include "core/host.h"

#include "col/f2/del/delvec.h"
#include "col/f2/part/idx.h"
#include "col/f2/proj/proj.h"
#include "col/f2/del/pend.h"
#include "col/f2/vacuum/vm.h"

/* What the host knows of a part's visibility before it asks the rules: the inserters, the deletion vector, and for a sift_col the heap blocks of the part that are not all-visible */
typedef struct SiftProjVisIn
{
	bool		inserts_settled;	/* every inserter committed and older than the snapshot (sift_vis_part_inserts_settled) */
	bool		has_dv;
	bool		dv_settled;			/* every deleter of the vector committed and older than the snapshot */
	bool		heap_host;			/* a sift_col: the heap decides the rows the part cannot */
	bool		sort_kind;
	bool		has_envelope;		/* the part has an address range (tid_max != 0) */
	bool		dirty_vm;		/* heap_host and AGG: the address range includes a heap block that is not all-visible */
} SiftProjVisIn;

extern SiftProjHostVis sift_proj_vis_class(const SiftProjVisIn *in);

/* A pending delete of the partition may name a row of the part: its address range meets the part's (no page of either is read) */
extern bool sift_proj_part_meets_pend(const SiftPartDesc *base, const SiftPendDelIndex *px);

/* The dead rows of a part are few enough for an overlay to meet */
static inline bool
sift_proj_sort_sparse(const SiftPartDesc *b, uint32 baseline)
{
	const uint64 added = b->ndead - baseline;

	return b->ndead >= baseline && added <= SIFT_PROJ_SORT_DV_OVERLAY_MAX &&
		added * SIFT_PROJ_OVERLAY_DEAD_DENOM <= b->nrows;
}

/* SORT: the address is out of the answer (dead in the vector, or pending), tested on a hash and no page */
static inline bool
sift_proj_sort_row_dead(const SiftPendDelIndex *dv_dead, const SiftPendDelIndex *pend, uint64 tid)
{
	return (dv_dead != NULL && sift_pdel_idx_has(dv_dead, tid)) || (pend != NULL && sift_pdel_idx_has(pend, tid));
}

#endif							/* SIFT_F2_PROJ_OVERLAY_H */
