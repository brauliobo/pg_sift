/*
 * col/f2/compact/env.h - the PostgreSQL state of one compaction. What is done with it, and when, is decided by sift-f2-compact (sink.rs, write_outputs.rs), which calls the primitives
 * of walk.c (the granules of the inputs) and compact.c (the outputs and the commit).
 */
#ifndef SIFT_COMPACT_ENV_H
#define SIFT_COMPACT_ENV_H

#include "col/f2/compact/adopt.h"
#include "col/f2/compact/compact.h"
#include "col/f2/compact/corr_row.h"
#include "col/f2/compact/merge.h"
#include "col/f2/lookup/build.h"
#include "col/f2/part/idx.h"
#include "col/f2/scope/lineage.h"
#include "core/memtrack.h"

/* The arguments and results of one primitive */
typedef struct SiftCompactOp
{
	uint64		u0, u1;
	int32		i0, i1;
	bool		b0, b1;
	void	   *p0, *p1;
} SiftCompactOp;

typedef struct SiftCompactJob
{
	Relation	rel;
	uint64		part_id;
	SiftCompactIn *in;
	int			ngens;
	const SiftPartSpec *spec;
	const SiftCompactCut *cut;
	bool		bounds_hold, keep_level, keep_dead, slice;
	SiftCompactAction action;
	SiftXidHorizonCache *hc;
	void	   *fold;
	uint64		slack;
	SiftDerivedListBuildView *derived;
	SiftCompactResult *res;
	SiftExtent **rel_ext;
	int		   *nrel;
	SiftMemTracker *mem;
	SiftPartDesc **out;
	int		   *nout;
	SiftLineageFoldBuf *fold_buf;
	SiftTransformDraft *draft;

	const SiftPartDesc **at;
	const SiftColRemap **remap;
	SiftPart  **opened;
	SiftDictMerge *dm;
	SiftPartSpec mspec;
	const SiftPartDicts *adopt;
	MemoryContext cx, granule_cx, outer_cx, adopt_cx;
	SiftCompactMerge *merge;
	SiftCorrRowBuf corr_buf;
	SiftEpochSink es;
	SiftGranuleSource *sources;
	uint32	   *src_ngranules;
	int			nsources, cap, dominant;
	uint64		total_rows, input_bytes;
	uint16		out_level;
	bool		split, folding, did_fold, mapped, any_unsettled, any_dead, all_l2, defer_preagg, granules_preserved;
	SiftPartDesc pending;
	SiftGranuleView view;
	SiftRowVer *vers;
} SiftCompactJob;

extern SiftStatus sift_compact_walk_op(void *job, int op, SiftCompactOp *m, SiftErrBuf *err);
extern void sift_compact_rows_stat(const SiftRowBuf *rb, int *n, size_t *mem_bytes);

#endif							/* SIFT_COMPACT_ENV_H */
