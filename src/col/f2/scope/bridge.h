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
extern void sift_f2s_bridge_attach(void);
extern bool sift_f2s_bridge_fence(Relation rel, BlockNumber start, uint32 nblocks, FullTransactionId release);
extern bool sift_f2s_bridge_needed(Relation rel);
extern void sift_f2s_bridge_prune(Relation rel);
extern void sift_f2s_bridge_prune_shm(Relation rel);
extern int	sift_f2s_bridge_build_begin(Relation rel);
extern void sift_f2s_bridge_build_end(int slot, bool defer_to_xact);

/* Active concurrent CREATE INDEX / REINDEX lineage consumer registry. */
struct SiftScopeMeta;
extern int	sift_f2s_lineage_consumer_begin(Relation base, Oid index_oid);
extern void sift_f2s_lineage_consumer_set_version(int slot, uint64 snap_version);
extern void sift_f2s_lineage_consumer_end(int slot);
extern bool sift_f2s_lineage_has_consumers(Relation base);
extern bool sift_f2s_foreach_summary(Relation rel, void (*fn) (const struct SiftScopeMeta *, void *), void *arg);

struct SiftPendDelIndex;

typedef struct SiftBridgeUnnamed
{
	SiftPartDesc desc;
	uint64		part_id;
	const struct SiftPendDelIndex *dead;
} SiftBridgeUnnamed;

/* Look up a retired part_gen for rel; briefly waits if compaction is mid-commit */
extern bool sift_f2s_bridge_lookup(Relation rel, uint64 old_gen, SiftPartDesc *out_desc,
								   uint64 *out_part_id, SiftPartDesc *out_old_parts, uint32 *out_nold,
								   uint64 *out_new_gens, uint64 *out_new_dv_sigs, uint32 *out_nnew);

typedef struct SiftBridgeDeletes
{
	uint64	   *tids;
	uint32		n;
	uint32		cap;
} SiftBridgeDeletes;

struct SiftGenMap;
extern bool sift_f2s_bridge_coverage(Relation rel, const uint64 *retired, uint32 nretired, const struct SiftGenMap *live,
									const struct SiftGenMap *named, struct SiftGenMap *covered, uint64 *unnamed_rows);

extern bool sift_f2s_bridge_deletes(Relation rel, Snapshot snap, const SiftPartDesc *part, uint64 part_id,
								   uint64 expected_sig, SiftBridgeDeletes *dead);

/* Per-query backend-local skip set for replacement part_gens and bridged unnamed inputs (auto-freed on MemoryContext reset/delete) */
extern void sift_f2s_bridge_pin(const void *owner, MemoryContext cx, Relation rel);
extern void sift_f2s_bridge_unpin(const void *owner);
extern void sift_f2s_bridge_mark_replacements(const void *owner, MemoryContext cx, const uint64 *new_gens, uint32 nnew);
extern bool sift_f2s_bridge_is_replacement(const void *owner, uint64 part_gen);
extern void sift_f2s_bridge_mark_unnamed(const void *owner, MemoryContext cx, const SiftPartDesc *desc, uint64 part_id, const struct SiftPendDelIndex *dead);
extern const SiftBridgeUnnamed *sift_f2s_bridge_unnamed(const void *owner, uint32 *n);

#ifdef SIFT_TESTING
extern int64 sift_f2s_meta_probe_steps;
extern int	sift_f2s_bridge_drop_part(Relation rel, uint64 part_id);
#endif

#endif							/* SIFT_F2_SCOPE_BRIDGE_H */
