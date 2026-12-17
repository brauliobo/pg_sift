/*
 * core/dispatch.h - the one entry of the library at each hook point a plain statement passes, and its one callback of the ends of transactions (core/dispatch.c).
 */
#ifndef SIFT_CORE_DISPATCH_H
#define SIFT_CORE_DISPATCH_H

#include "access/xact.h"
#include "storage/relfilelocator.h"
#include "utils/inval.h"

#ifdef SIFT_TESTING
typedef struct SiftPlanWork
{
	uint64		joins;
	uint64		specs;
	uint64		legs;
	uint64		btrees;
	uint64		lateral_copies;
	uint64		plan_passes;
} SiftPlanWork;

extern SiftPlanWork *sift_plan_work;
#define SIFT_PLAN_COUNT(field) do { if (sift_plan_work) sift_plan_work->field++; } while (0)
#else
#define SIFT_PLAN_COUNT(field) ((void) 0)
#endif

/* _PG_init: begin before the first hook of a subsystem is installed, end after the last one that serves a statement of a relation of the library */
extern void sift_dispatch_begin(void);
extern void sift_dispatch_end(void);
extern void sift_dispatch_invalidate(void);
extern void sift_xact_touch(void);
extern void sift_xact_touch_callback(int listener);
extern void sift_xact_track_file(const RelFileLocator *loc);

/* Multiplexed syscache callback registration: one PostgreSQL callback slot per cacheid across the whole library. */
extern void sift_syscache_register(int cacheid, SyscacheCallbackFunction fn, Datum arg);

/* A callback of the ends of the transactions (subtransactions) of a backend: called as RegisterXactCallback would call it, but not in a database without the library */
extern int sift_xact_callback(XactCallback fn, void *arg);
/* Keep an installed callback active across the internal commits of the current statement. */
extern void sift_xact_keep_for_statement(XactCallback fn);
extern void sift_subxact_callback(SubXactCallback fn, void *arg);

/* The transaction ended: committed, aborted or prepared, the part of a parallel worker included */
static inline bool
sift_xact_is_end(XactEvent event)
{
	return event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT || event == XACT_EVENT_PREPARE ||
		event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT;
}

/* The transaction is about to commit or prepare, and may still write */
static inline bool
sift_xact_is_pre_end(XactEvent event)
{
	return event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE;
}

#endif							/* SIFT_CORE_DISPATCH_H */
