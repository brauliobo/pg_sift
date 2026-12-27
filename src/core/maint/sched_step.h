#ifndef SIFT_MAINT_SCHED_STEP_H
#define SIFT_MAINT_SCHED_STEP_H

#include "datatype/timestamp.h"
#include "utils/guc.h"

/* PostgreSQL-side worker, diagnostic and step declarations of the maintenance scheduler (included by core/maint/sched.h). */

typedef struct SiftMaintDiag
{
	SiftMaintMode mode;
	int			configured_max;
	int			effective_max;
	int			other_bgworkers;
	int			legacy_workers;
	bool		async_on;
} SiftMaintDiag;

extern SiftMaintDiag sift_maint_diag(void);
extern int	sift_maint_collect_blockers(Relation rel, Datum *out);

/* The workers of the queue that run or are about to (the workers of core/runtime.h count them against sift.max_maint_workers too) */
extern int sift_maint_active_workers(void);
extern PGDLLEXPORT void sift_maint_sched_worker_main(Datum main_arg);
extern PGDLLEXPORT void sift_maint_sched_launcher_main(Datum main_arg);

extern SiftMaintStep sift_maint_relation_step(Relation rel, const SiftMaintClaim *claim);
extern SiftMaintStep sift_maint_storage_step(Relation rel, const SiftMaintClaim *claim);
extern SiftMaintStep sift_col_f1_track_step(Relation index);
/* The failure of a step of a relation of format major 2, noted on its metapage */
extern void sift_maint_storage_failed(Relation rel, const ErrorData *err);
/* A step that failed: its failure noted on the relation (core/maint/step.c) */
extern void sift_maint_step_failed(const SiftMaintClaim *claim, const ErrorData *err);
/* The tail cursor of a relation of this database, shared by the backends that step its maintenance; a cursor with no key and no cycle frees the slot */
extern SiftTailCursor sift_maint_tail_cursor(Oid rel);
extern void sift_maint_tail_cursor_set(Oid rel, const SiftTailCursor *cursor);
extern void sift_maint_rescan_db(void);
extern int	sift_pacer_wal_rate_kbps(void);
struct SiftRssReleaseReport;
extern bool sift_maint_worker_rss_check(SiftMaintShmem *m, struct SiftRssReleaseReport *report_out);

extern bool sift_maint_step_lock_waiter(void);
extern bool sift_maint_step_spent(uint64 budget);
extern bool sift_maint_step_active(void);
extern uint64 sift_maint_step_bytes(void);
extern bool sift_maint_step_can_write_est(uint64 budget, uint64 bytes, bool indivisible);
/* The indivisible write includes its preparation (such as a slab seal or a generation lease). */
extern bool sift_maint_step_can_write_since(uint64 budget, uint64 bytes, bool indivisible, uint64 started);
extern void sift_maint_record_build(Oid rel);

#endif							/* SIFT_MAINT_SCHED_STEP_H */
