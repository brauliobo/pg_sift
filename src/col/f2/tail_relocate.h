/*
 * col/f2/tail_relocate.h - the primitives of a relocation pass, which sift_f2_wire::tail_pass::relocate runs for col/f2/tail.c (flip3_f2_storage/tail_relocate_ffi.rs).
 */
#ifndef SIFT_F2_TAIL_RELOCATE_H
#define SIFT_F2_TAIL_RELOCATE_H

#include "col/f2/tail_int.h"
#include "core/maint/sched.h"

typedef enum SiftRelocateOp
{
	SIFT_RELOCATE_STEP_ACTIVE,
	SIFT_RELOCATE_STEP_SPENT,
	SIFT_RELOCATE_CHECK_INTERRUPTS,
	SIFT_RELOCATE_PACE,
	SIFT_RELOCATE_STANDBY_BLOCKS_TAIL,
	SIFT_RELOCATE_STANDBY_STREAMS,
	SIFT_RELOCATE_XID_UNASSIGNABLE,
	SIFT_RELOCATE_PACED_KEEPS_DEAD,
	SIFT_RELOCATE_HIGH_WATER,
	SIFT_RELOCATE_GEN_FLOOR,
	SIFT_RELOCATE_NBLOCKS,
	SIFT_RELOCATE_REUSABLE,
	SIFT_RELOCATE_SLAB_START,
	SIFT_RELOCATE_META_USED,
	SIFT_RELOCATE_TAIL_SHRINK,
	SIFT_RELOCATE_RECLAIM,
	SIFT_RELOCATE_REHOME,
	SIFT_RELOCATE_OPEN_PASS,
	SIFT_RELOCATE_RESET_PASS,
	SIFT_RELOCATE_CLOSE_PASS,
	SIFT_RELOCATE_OPEN_RUN,
	SIFT_RELOCATE_CLOSE_RUN,
	SIFT_RELOCATE_COLLECT,
	SIFT_RELOCATE_RESET_MOVE,
	SIFT_RELOCATE_MOVE_PIECES,
	SIFT_RELOCATE_MOVE_BELOW,
	SIFT_RELOCATE_REFRESH_SCOPES
} SiftRelocateOp;

typedef struct SiftF2rsTailPolicy
{
	bool		skip_scope, keep_dead;
	uint64		skip_gen_from;
} SiftF2rsTailPolicy;

typedef struct SiftF2rsTailView
{
	uint8	   *key;			/* in: the window's first key; out: the next one's */
	const SiftTailSpan *span;
	const SiftTailPart *part;
	const TailItem *item;
	int			n;
	uint32		high_water;
	bool		slab_pins, complete;
} SiftF2rsTailView;

typedef struct SiftF2rsRehomed
{
	bool		done, lock_skipped;
} SiftF2rsRehomed;

typedef struct SiftF2rsPieces
{
	SiftTailPick whole;
	bool		has_whole;
	int			result;			/* PiecesMove */
} SiftF2rsPieces;

typedef struct SiftF2rsBelow
{
	SiftTailPick pick;
	bool		moved, rewritten;
} SiftF2rsBelow;

extern SiftStatus sift_f2rs_tail_relocate(SiftOpHost host, SiftF2rsTailPolicy policy, SiftTailCursor *cursor, bool *lock_skipped, bool *more,
										  SiftErrBuf *err);

#endif							/* SIFT_F2_TAIL_RELOCATE_H */
