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

#define ROOM_SPARE			16		/* directory entries below the limit from which inserters merge */
#define ROOM_SEGMENTS		(SIFT_DIR_POLICY_MAX - ROOM_SPARE)
#define SELF_PROMOTE_SEALED		4	/* sealed segments from which a bulk inserter promotes itself */
#define SELF_PROMOTE_HARD_SEALED 64	/* sealed segments from which any inserter promotes itself */
#define SELF_PROMOTE_BUDGET		1	/* max sealed segments promoted per foreground seal */
#define SELF_PROMOTE_MIN_DOCS	32	/* min docs a statement writes before it self-promotes at SELF_PROMOTE_SEALED */

typedef void (*StepFn) (Relation index, SiftWriteTarget *wt, const void *arg);

/* the claims, steps and backoff of step.c and maint.c that space.c and the worker also use */
extern uint64 maint_written_bytes(void);
extern bool maint_lock_mode(Relation index, bool wait, LOCKMODE mode);
extern void maint_unlock_mode(Relation index, LOCKMODE mode);
extern bool claim(Relation index, uint64 gen, bool wait);
extern void unclaim(Relation index, uint64 gen);
extern SiftStepResult run_step(Relation index, bool propagate, StepFn fn, const void *arg);
/* The relocation of one segment (core/f1/space/move.c), run as a step by the space step (core/f1/space/space.c) */
typedef struct SpaceMove
{
	const SiftSegEntry *entry;
	SiftExtent *release;
	int			nrelease;
	BlockNumber limit;
	uint64		budget;
	uint64		written;
	BlockNumber header;
	SiftRelocatePage relocate_page;
	uint64		recut;			/* testing: the units the move treats as cut again */
} SpaceMove;
extern void sift_space_move(Relation rel, SiftWriteTarget *wt, const void *arg);

typedef struct SpaceShift
{
	const SiftSegEntry *entry;
	SiftExtent *release;
	int			nrelease;
	uint64		budget;
	uint64		written;
} SpaceShift;
extern void sift_space_shift(Relation rel, SiftWriteTarget *wt, const void *arg);
extern int64 backoff_ms(const SiftMetaPageData *meta);
extern int64 sift_maint_kind_backoff_ms(const SiftMetaPageData *meta, bool p0_drain);
extern TimestampTz sift_maint_f1_retry_at(const SiftMetaPageData *meta, bool p0_drain);
extern bool sift_maint_f1_has_sealed(Relation index);
extern bool in_backoff(const SiftMetaPageData *meta);
extern bool sift_maint_in_kind_backoff(const SiftMetaPageData *meta, bool p0_drain);
extern void sift_maint_schedule_f1_retry(Relation index, TimestampTz not_before);
extern SiftMaintStep sift_mops_f1_step(const SiftMaintOps *ops, Relation index);
extern int promote_locked(const SiftMaintOps *ops, Relation index, bool seal_active, bool propagate);
extern uint64 online_shrink(const SiftMaintOps *ops, Relation index, int elevel);
extern void online_fallback(const SiftMaintOps *ops, Relation index, int elevel);
extern void cut_free_end(const SiftMaintOps *ops, Relation index, bool released);
extern SiftStepResult promote_next(Relation index, bool propagate, uint64 *busy);

/* The INFO lines of the cut and the shrink of the free end of a file (space_say.c); a skipped cut returns what kept it, for the metapage */
typedef enum CutSkip
{
	SKIP_STANDBY,
	SKIP_LOCK,
	SKIP_SNAPSHOT,
	SKIP_FALLBACK
} CutSkip;
extern SiftShrinkBlock sift_cut_say_skipped(Relation rel, const char *what, int elevel, CutSkip why, int64 blocks, int waited, int64 more);
extern void sift_cut_say_truncated(Relation rel, const char *what, int elevel, BlockNumber freed, bool online);
extern void sift_cut_say_relocated(Relation rel, int elevel, uint64 bytes);
extern int	merge_locked(Relation index, bool force);
extern SiftStepResult merge_next(Relation index, bool force, SiftMergeGoal goal, bool propagate, uint64 *busy);
extern void sift_bm25_report_exhaustion(Relation index);

#endif							/* SIFT_MAINT_INT_H */
