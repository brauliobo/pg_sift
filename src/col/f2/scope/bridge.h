/*
 * col/f2/scope/bridge.h - shared-memory compaction bridge for live scope summaries.
 *
 * While a compaction or tail rewrite retires parts named by the active scope summary and before
 * sift_f2_scope_refresh publishes the replacement summary, the bridge holds retired blocks in
 * quarantine and publishes the retired SiftPartDescs and their replacement part_gens. Live queries resolve retired parts from the bridge and skip their
 * replacements when adding parts absent from the summary.
 */
#ifndef SIFT_F2_SCOPE_BRIDGE_H
#define SIFT_F2_SCOPE_BRIDGE_H

#include "postgres.h"

#include "utils/rel.h"

#include "core/f2/manifest/manifest.h"

#define SIFT_BRIDGE_MAX_OLD		32
#define SIFT_BRIDGE_MAX_HOPS	4
#define SIFT_BRIDGE_MAX_NEW		8

/* Register the retiring descriptors under the partition lock before publishing the manifest. */
extern int	sift_f2s_bridge_begin(Relation rel, uint64 part_id, const char *inputs, Size stride, int nold,
								  const SiftPartDesc *outputs, int nnew);
extern void sift_f2s_bridge_finish(int slot, bool committed);

/* Keep the retired extents until the active summaries no longer name any input of the bridge. */
extern bool sift_f2s_bridge_fence(Relation rel, BlockNumber start, uint32 nblocks, FullTransactionId release);
extern bool sift_f2s_bridge_needed(Relation rel);
extern void sift_f2s_bridge_prune(Relation rel);
extern int	sift_f2s_bridge_build_begin(Relation rel);
extern void sift_f2s_bridge_build_end(int slot, bool defer_to_xact);

/* Active concurrent CREATE INDEX / REINDEX lineage consumer registry. */
struct SiftScopeMeta;
extern bool sift_f2s_lineage_has_consumers(Relation base);

struct SiftPendDelIndex;

typedef struct SiftBridgeUnnamed
{
	SiftPartDesc desc;
	uint64		part_id;
	const struct SiftPendDelIndex *dead;
} SiftBridgeUnnamed;

typedef struct SiftBridgeDeletes
{
	uint64	   *tids;
	uint32		n;
	uint32		cap;
} SiftBridgeDeletes;

struct SiftGenMap;

#endif							/* SIFT_F2_SCOPE_BRIDGE_H */
