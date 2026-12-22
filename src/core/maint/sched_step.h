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
extern const char *sift_maint_worker_blocker(const SiftMaintDiag *diag);
extern int	sift_maint_collect_blockers(Relation rel, Datum *out);

/* The workers of the queue that run or are about to (the workers of core/worker.h count them against sift.max_maint_workers too) */
extern int sift_maint_active_workers(void);
extern PGDLLEXPORT void sift_maint_sched_worker_main(Datum main_arg);
extern PGDLLEXPORT void sift_maint_sched_launcher_main(Datum main_arg);
/* Registers the launcher: _PG_init under shared_preload_libraries only */
extern void sift_maint_launcher_register(void);
extern bool sift_maint_launcher_preloaded(void);
/* The one function that runs a step of a kind inside a transaction of the worker, set by the area that owns the steps */
extern void sift_maint_set_stepper(SiftMaintStepFn step);

/* The check/assign hooks of sift.async_maintenance, sift.max_maint_workers and sift.maintenance_naptime */
extern bool sift_maint_check_async(bool *newval, void **extra, GucSource source);
extern void sift_maint_assign_async(bool newval, void *extra);
extern void sift_maint_assign_max_workers(int newval, void *extra);
extern void sift_maint_assign_naptime(int newval, void *extra);

/* The step of every claim the workers of the queue run (core/maint/step.c) */
extern LOCKMODE sift_maint_step_lock(SiftMaintKind kind, uint64 part_id);
extern SiftMaintStep sift_maint_step(const SiftMaintClaim *claim, void *arg);
extern SiftMaintStep sift_maint_relation_step(Relation rel, const SiftMaintClaim *claim);
extern SiftMaintStep sift_maint_storage_step(Relation rel, const SiftMaintClaim *claim);
extern SiftMaintStep sift_col_f1_track_step(Relation index);
/* The failure of a step of a relation of format major 2, noted on its metapage */
extern void sift_maint_storage_failed(Relation rel, const ErrorData *err);
/* A step that failed: its failure noted on the relation (core/maint/step.c) */
extern void sift_maint_step_failed(const SiftMaintClaim *claim, const ErrorData *err);
extern bool sift_maint_classify_error(const ErrorData *err, SiftMaintSkip *skip_out, SiftMaintStep *step_out);
extern bool sift_maint_handle_step_error(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintClaim *claim,
										 int pid, bool was_stepping, const ErrorData *err);
/* Why the step that runs now ends as it does, when the result alone does not say it (a quarantined index, an unsettled deletion): the worker notes it in the slot of the claim */
extern void sift_maint_skip(SiftMaintSkip why);
/* ... and the slot waits for the horizon to pass horizon (a full transaction id): an equivalent request that has not seen it pass brings nothing new */
extern void sift_maint_skip_until(SiftMaintSkip why, uint64 horizon);
extern void sift_maint_set_cursor(const SiftMaintClaim *claim, const SiftMaintCursor *cursor);
/* The tail cursor of a relation of this database, shared by the backends that step its maintenance; a cursor with no key and no cycle frees the slot */
extern SiftTailCursor sift_maint_tail_cursor(Oid rel);
extern void sift_maint_tail_cursor_set(Oid rel, const SiftTailCursor *cursor);
extern bool sift_maint_clean_get(Oid db, Oid spc, Oid relnum, SiftMaintCleanStamp *out);
extern void sift_maint_clean_set(const SiftMaintCleanStamp *stamp);
extern void sift_maint_rescan_db(void);
extern pg_atomic_uint64 *sift_pacer_wal_bucket(SiftMaintShmem *m);
extern pg_atomic_uint64 *sift_pacer_rel_wal_bucket(SiftMaintShmem *m, Oid rel);
extern void sift_pacer_get_worker_state(int *delay, int *rate, Oid *bucket_rel, Oid *qrel);
extern void sift_pacer_set_worker_state(int delay, int rate, Oid bucket_rel, Oid qrel);
extern int	sift_pacer_wal_rate_kbps(void);
extern Size sift_maint_worker_budget_bytes(int nparticipants, int noperators);
struct SiftRssReleaseReport;
extern bool sift_maint_worker_rss_check(SiftMaintShmem *m, struct SiftRssReleaseReport *report_out);

extern void sift_maint_step_watch_rel(Oid relid);
extern bool sift_maint_step_lock_waiter(void);
extern void sift_maint_step_lock_reset(void);
extern bool sift_maint_step_lock_yielded(void);
extern bool sift_maint_step_cap_yield(void);
extern bool sift_maint_step_cap_yielded(void);
/* Did this step take the cold pass of the pacer (or outwait it)? Its cold work then asks no more */
extern bool sift_maint_step_cold_admitted(void);
extern bool sift_maint_step_progressed(void);
extern bool sift_maint_step_spent(uint64 budget);
extern bool sift_maint_step_active(void);
extern uint64 sift_maint_step_bytes(void);
extern bool sift_maint_step_can_write_est(uint64 budget, uint64 bytes, bool indivisible);
/* The indivisible write includes its preparation (such as a slab seal or a generation lease). */
extern bool sift_maint_step_can_write_since(uint64 budget, uint64 bytes, bool indivisible, uint64 started);
extern bool sift_maint_step_can_reserve_since(uint64 budget, uint64 bytes, bool indivisible, uint64 started);
extern uint64 sift_maint_page_write_cost(Relation rel, uint64 pages);
extern void sift_maint_waiting_pace(bool waiting);
extern TimestampTz sift_maint_last_run(Oid rel, SiftMaintKind kind);
extern void sift_maint_record_build(Oid rel);

#endif							/* SIFT_MAINT_SCHED_STEP_H */
