/*
 * core/maint/int.h - shared between the maintenance files (maint.c, maint_cut.c, maint_vacuum.c, space.c and the steps of a kind, bm25/step.c).
 */
#ifndef SIFT_MAINT_INT_H
#define SIFT_MAINT_INT_H

#include "datatype/timestamp.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/store/relocate.h"

typedef struct SiftExtent SiftExtent;
typedef struct SiftMetaPageData SiftMetaPageData;
typedef struct SiftWriteTarget SiftWriteTarget;

/* inputs of one merge: its output (runs grow with a stream, core/writer.c) stays well within the extents a header page lists */
#define MERGE_MAX_BYTES		(UINT64CONST(16) << 30)

#ifdef SIFT_TESTING
#define merge_max_bytes()	(sift_test_merge_max_kb > 0 ? (uint64) sift_test_merge_max_kb * 1024 : MERGE_MAX_BYTES)
#else
#define merge_max_bytes()	MERGE_MAX_BYTES
#endif

typedef void (*StepFn) (Relation index, SiftWriteTarget *wt, const void *arg);

extern bool claim(Relation index, uint64 gen, bool wait);
extern void unclaim(Relation index, uint64 gen);
extern SiftStepResult run_step(Relation index, bool propagate, StepFn fn, const void *arg);

extern int64 backoff_ms(const SiftMetaPageData *meta);
extern int64 sift_maint_kind_backoff_ms(const SiftMetaPageData *meta, bool p0_drain);
extern bool sift_maint_f1_has_sealed(Relation index);
extern bool in_backoff(const SiftMetaPageData *meta);
extern void sift_maint_schedule_f1_retry(Relation index, TimestampTz not_before);
extern int promote_locked(const SiftMaintOps *ops, Relation index, bool seal_active, bool propagate);
extern SiftStepResult promote_next(Relation index, bool propagate, uint64 *busy);

extern int	merge_locked(Relation index, bool force);
extern SiftStepResult merge_next(Relation index, bool force, SiftMergeGoal goal, bool propagate, uint64 *busy);
extern void sift_bm25_report_exhaustion(Relation index);

#endif							/* SIFT_MAINT_INT_H */
