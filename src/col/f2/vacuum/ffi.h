#ifndef SIFT_COL_F2_VACUUM_FFI_H
#define SIFT_COL_F2_VACUUM_FFI_H
#include "postgres.h"
#include "storage/block.h"
#include "access/genam.h"
#include "access/transam.h"
#include "col/f2/compact/compact.h"
#include "core/maint/sched.h"
#include "core/f2/meta.h"
typedef struct SiftVmDirtySet
{
	BlockNumber nheap_blocks;
	uint64	   *blocks;
	uint64	   *nonempty;
	bool		all_dirty;
} SiftVmDirtySet;
extern void sift_vm_dirty_free(SiftVmDirtySet *ds);
/* Whether any block of [lo, hi] may hold a dead item: false is the proof that none does */
extern bool sift_vm_dirty_overlaps(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi);
#ifndef SIFT_S49_STANDALONE
#include "access/visibilitymapdefs.h"
#include "storage/bufpage.h"
#include "utils/rel.h"
#define SIFT_VM_MAPSIZE (BLCKSZ - MAXALIGN(SizeOfPageHeaderData))
extern void sift_vm_dirty_build(SiftVmDirtySet *ds, Relation heap);
#ifdef SIFT_TESTING
extern uint64 sift_vm_page_reads;
#endif
#endif
struct SiftPartitionEntry;
extern bool sift_f2_fold_due(Relation rel, SiftColDeltaAnchor anchor, uint64 bytes);
typedef enum SiftF2VacuumMode
{
	SIFT_F2_VACUUM_CLEANUP,
	SIFT_F2_VACUUM_MAINTAIN,
	SIFT_F2_VACUUM_FULL,
	SIFT_F2_VACUUM_MERGE_ALL
} SiftF2VacuumMode;
extern IndexBulkDeleteResult *sift_f2_vacuum_run(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, SiftF2VacuumMode mode);
extern IndexBulkDeleteResult *sift_f2_vacuum_run_step(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, SiftF2VacuumMode mode, SiftMaintStep *step_out);
extern SiftMaintStep sift_f2_maint_step(Relation rel, const SiftMaintClaim *claim);
extern bool sift_f2_maint_request(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo);
extern void sift_f2_maint_request_settle(Relation rel, uint64 part_id, const uint8 *key_lo);
extern SiftCompactPolicy sift_f2_compact_policy(Relation rel);
extern void sift_f2_queue_refresh(Relation index, Oid base, SiftRefreshPolicy policy);
extern void sift_f2_queue_refresh_wake(Relation index, Oid base, SiftRefreshPolicy policy);
extern bool sift_f2_maint_wake(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo);
extern void sift_f2_maint_note_parts(Relation rel, const struct SiftPartitionEntry *entries, int n, bool after_fold);
extern void sift_f2_maint_note_flushes(Relation rel, const struct SiftPartitionEntry *entries, int n);
extern bool sift_f2_l0_crowded(Relation rel);
extern bool sift_f2_request_tail_if_due(Relation rel);
extern void sift_f2_rescan_rel(Relation rel);
/* Serializes cross-partition commits (lineage/split page locks) across participants of a parallel maintenance lock group. */
extern bool sift_maint_par_commit_lock(void);
extern void sift_maint_par_commit_unlock(uint32 holdoff);
/*
 * Core holds a heap ShareUpdateExclusiveLock from before the build snapshot to
 * the end of validation. Only VACUUM and COPY FREEZE into a new relfilenode set
 * this flag, so the map can only lose it in that window: a page certified at
 * validation was certified before the build snapshot, and its live tuples are
 * visible to it. PostgreSQL 19 also sets all-visible during pruning on access,
 * never all-frozen.
 */
#if PG_VERSION_NUM >= 190000
#define SIFT_VALIDATION_VM_FLAG VISIBILITYMAP_ALL_FROZEN
#else
#define SIFT_VALIDATION_VM_FLAG VISIBILITYMAP_ALL_VISIBLE
#endif
extern BlockNumber sift_vm_dirty_capture(SiftVmDirtySet *ds, Relation heap, uint8 vm_flag, BlockNumber limit);
#endif	/* SIFT_COL_F2_VACUUM_FFI_H */
