#ifndef SIFT_COMPACT_BATCH_H
#define SIFT_COMPACT_BATCH_H

#include "col/f2/compact/compact.h"
#include "col/f2/compact/transform_log.h"
#include "core/f2/manifest/batch.h"
#include "core/spool.h"
#include "col/f2/lookup/build.h"
#include "core/memtrack.h"

typedef struct SiftCompactChunk
{
	SiftPartDesc *out;
	int			nout;
	SiftDerivedListBuildView derived;
} SiftCompactChunk;

typedef struct SiftCompactBatch
{
	Relation	rel;
	const SiftPartitionEntry *entry;
	const SiftPartSpec *spec;
	SiftCompactCut cut;
	FullTransactionId horizon;
	SiftManifestBatch *list;
	SiftSpool  *outputs;
	FullTransactionId stripped;
	volatile bool committed;
	bool		changed;
	bool		plan_rewrites;
	List       *bridge_slots;
	SiftTransformDraft *xforms;
	int			nxforms;
	int			xforms_cap;
	SiftTransformPrepared xform_prep;
	MemoryContext xform_cx;
} SiftCompactBatch;

struct SiftLineageFoldBuf;
extern void sift_compact_batch_record_xform(SiftCompactBatch *b, SiftTransformDraft *draft,
											const char *inputs, Size stride, int nold,
											const SiftPartDesc *outputs, int nnew, bool pure_granule_order,
											uint64 dead_dropped, uint64 aborted_dropped,
											const struct SiftLineageFoldBuf *fold_buf);

extern bool sift_compact_batch_write(SiftCompactBatch *b, SiftSpool *source, int n, SiftMemTracker *mem, SiftCompactChunk *run, SiftCompactResult *res);
extern void sift_compact_batch_begin(SiftCompactBatch *b, uint64 version);
extern uint64 sift_f2_vac_stage_chunk(SiftCompactBatch *batch, SiftSpool *source, int n);
extern uint64 sift_compact_batch_stage(SiftCompactBatch *b, SiftSpool *source, int n);
extern bool sift_compact_batch_publish(SiftCompactBatch *b);
extern void sift_compact_batch_end(SiftCompactBatch *b);

#endif
