#ifndef SIFT_CORE_MAINT_FFI_H
#define SIFT_CORE_MAINT_FFI_H

#include "postgres.h"
#include "access/genam.h"
#include "utils/snapmgr.h"
#include "access/reloptions.h"
#include "utils/rel.h"
#include "core/sift.h"
#include "datatype/timestamp.h"
#include "core/range.h"
#include "core/store/relocate.h"
#include "core/maint/sched.h"
#include "core/hash.h"

/* The limit in bytes whoever asks, UINT64_MAX for 0: the size of a step that holds a lock (the rounds of the space step, the partitions of a rewrite), which an explicit limit bounds in any process */
extern uint64 sift_vacuum_rewrite_cap(void);

/* The bytes of rewriting a VACUUM pass may start: only an autovacuum worker that is not freezing is held to the limit; VACUUM FREEZE, anti-wraparound and a VACUUM someone runs are never cut short */
extern uint64 sift_vacuum_rewrite_budget(bool aggressive);

/* Says (DEBUG1; INFO for VACUUM VERBOSE) that the limit stopped a pass with work left, so that the work that waits for the next pass leaves a trace */
extern void sift_vacuum_say_deferred(int message_level, uint64 written);

/*
 * A step of the cleanup of a sift index that needs a transaction id (the space step, which locks the index exclusively; the re-baseline of a Format 1 tombstone log): when VACUUM calls the
 * cleanup in parallel mode, where none can be assigned, the step is owed (true) to the pre-commit of the transaction of its table (core/maint/vacuum_owed.c), which then updates the size in the
 * index's pg_class row; the rest of the cleanup runs where VACUUM calls it
 */
typedef void (*SiftVacuumSpace) (Relation index, const void *arg, int message_level);
extern bool sift_vacuum_owes(IndexVacuumInfo *info, SiftVacuumSpace space, const void *arg);

/*
 * The snapshot a maintenance read may use. Outside a parallel operation, latest is GetLatestSnapshot and otherwise the active or transaction snapshot.
 * In parallel mode only the active snapshot is legal; NULL when there is none (sift_vacuum_defer runs the read at pre-commit).
 */
extern Snapshot sift_vacuum_maint_snap(bool latest);

/* Queue space for that pre-commit when the leader has no snapshot (true). A parallel worker does not queue. */
extern bool sift_vacuum_defer(IndexVacuumInfo *info, SiftVacuumSpace space, const void *arg);

#define SIFT_MAINT_RELOPTS \
	{"maintenance_enabled", RELOPT_TYPE_BOOL, offsetof(SiftMaintOptions, enabled)}, \
	{"maintenance_cost_delay", RELOPT_TYPE_INT, offsetof(SiftMaintOptions, delay)}, \
	{"maintenance_wal_rate", RELOPT_TYPE_INT, offsetof(SiftMaintOptions, wal_rate)}

static inline const SiftMaintOptions *
sift_maint_options(Relation rel)
{
	static const SiftMaintOptions defaults = {.enabled = true, .delay = -1, .wal_rate = -1};

	return rel->rd_rel->relkind == RELKIND_INDEX && rel->rd_options != NULL ?
		(const SiftMaintOptions *) rel->rd_options : &defaults;
}

extern void sift_maint_register_options(relopt_kind kind);
extern bool sift_maint_worker_options(Relation rel);
extern int sift_maintenance_work_mem;
extern int sift_derived_refresh_delay;
extern int sift_derived_refresh_threshold;
extern double sift_derived_refresh_scale_factor;

typedef struct SiftDirectoryData SiftDirectoryData;
typedef struct SiftExtent SiftExtent;
typedef struct SiftMetaPageData SiftMetaPageData;
typedef struct SiftSegEntry SiftSegEntry;
typedef struct SiftWriteTarget SiftWriteTarget;

/*
 * SiftDirMutator that replaces segments in the directory: the generations old[0..nold) are dropped (their totals leave the metapage) and neu, if any,
 * takes the place of the first of them (its totals enter it), followed by more[0..nmore) (a merge that cut its output into partitions)
 */
typedef struct SiftMaintSwitch
{
	int			part_first;		/* the replacements neu[part_first, part_first + part_n) are partitions of the key (sift_dir_part_replace) */
	int			part_n;
	const uint8 (*part_lo)[SIFT_BOUND_BYTES];	/* the lower bound of each of them (NULL: unknown) */
	const uint64 *old;			/* generations replaced */
	int			nold;
	const SiftSegEntry *neu;	/* the replacement or NULL */
	const SiftSegEntry *more;	/* the replacements after neu */
	int			nmore;
	uint32		inserted;		/* the records of the write buffer the switch promotes (sift_col): added to the metapage's count of the rows that came in */
} SiftMaintSwitch;

extern void sift_maint_switch_segments(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg);

/* What a merge of in[0..n) replaces: their generations, their extents (to release) and their bytes */
typedef struct SiftMaintInputs
{
	uint64	   *gens;
	SiftExtent *release;
	int			nrelease;
	uint64		bytes;
} SiftMaintInputs;

extern SiftMaintInputs sift_maint_inputs(Relation index, const SiftSegEntry *in, int n);

/*
 * The directory switch that ends a promotion or a merge, in one place: old[0..nold) is replaced by neu (NULL: by nothing),
 * release[0..nrelease) is released, and the step is logged (what, docs; the bytes are those of neu); the blocks the step took through wt (NULL: none) pass to the directory in that switch
 */
extern void sift_maint_replace(Relation index, SiftWriteTarget *wt, const uint64 *old, int nold, const SiftSegEntry *neu, SiftExtent *release,
							   int nrelease, const char *what, TimestampTz start, int64 docs);

extern void sift_maint_replace_partitions(Relation index, const uint64 *old, int nold, const SiftSegEntry *neu, int nneu, SiftExtent *release, int nrelease,
										 const char *what, TimestampTz start, int64 docs, int part_first, int part_n,
										 const uint8 (*part_lo)[SIFT_BOUND_BYTES]);

/* The promotion of a sealed write buffer of a sift_col index, which held `records` records (sift_cwbuf_summary): the one switch that replaces it also counts them as rows that came in */
extern void sift_maint_promote_n(Relation index, uint64 sealed, uint32 records, const SiftSegEntry *neu, int nneu, SiftExtent *release, int nrelease,
								 const char *what, TimestampTz start, int64 docs);

extern BlockNumber sift_maint_space_budget(Relation rel, SiftRelocatePage relocate_page, int elevel, uint64 budget);
extern void sift_maint_space_rounds(Relation rel, SiftRelocatePage relocate_page, int elevel, uint64 budget);

/* Reserved fast-pool slots when >= 2 total maintenance workers are configured. */

static inline int
sift_maint_worker_by_pid(const SiftMaintShmem *m, int pid)
{
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state == 2 && m->worker[w].pid == pid)
			return w;
	return -1;
}

/*
 * Derived refresh work classes:
 *   - Heavy rebuild: multi-quantum continuation (quanta > 0), active scope rebuild phase,
 *     multi-part rebuild (total > 1), or a step that has already written >= SIFT_MAINT_DERIVED_INCR_BYTES.
 *   - Fast incremental: bounded single-quantum delta refresh (quanta == 0 and not in heavy rebuild).
 */
static inline bool
sift_maint_slot_is_derived_rebuild(const SiftMaintShmem *m, const SiftMaintSlot *s)
{
	if (s->kind != SIFT_MK_DERIVED_REFRESH)
		return false;
	if (s->quanta > 0)
		return true;
	if (s->state != SIFT_SLOT_CLAIMED)
		return false;
	{
		const SiftMaintLive *lv = &m->live[s->active_pos % SIFT_MAINT_MAX_WORKERS];

		return s->phase == SIFT_PHASE_SCOPE_REFRESH || s->total > 1 || lv->total > 1 ||
			s->bytes_written + lv->bytes_written >= SIFT_MAINT_DERIVED_INCR_BYTES;
	}
}

extern void sift_maint_rescan_database(SiftMaintShmem *m, Oid db);
extern PGDLLEXPORT void sift_maint_startup_rescan_main(Datum main_arg);

#define SIFT_MAINT_DEFER_DBS_MAX 64

extern void sift_maint_idx_init(SiftMaintShmem *m);

#endif
