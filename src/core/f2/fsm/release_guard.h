/*
 * core/f2/fsm/release_guard.h - release-guard validation, quiet release helpers, and unified SiftUncommittedGuard for write-then-commit paths (core/f2/fsm/release_guard.c).
 */
#ifndef SIFT_CORE_F2_FSM_RELEASE_GUARD_H
#define SIFT_CORE_F2_FSM_RELEASE_GUARD_H

#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/manifest.h"

#define SIFT_UNCOMMITTED_EXT_INLINE		8
#define SIFT_UNCOMMITTED_PART_INLINE	4

typedef struct SiftUncommittedPart
{
	SiftPartDesc desc;
	uint32		part_id;
} SiftUncommittedPart;

/*
 * Tracks uncommitted extents and parts written before a manifest commit, releasing them quietly if the path aborts before disarming (e.g. commit failure, race, or cancel).
 */
typedef struct SiftUncommittedGuard
{
	Relation	rel;
	MemoryContext cx;
	SiftExtent *ext;
	int			next;
	int			cap_ext;
	SiftExtent	ext_inline[SIFT_UNCOMMITTED_EXT_INLINE];
	SiftUncommittedPart *parts;
	int			nparts;
	int			cap_parts;
	SiftUncommittedPart part_inline[SIFT_UNCOMMITTED_PART_INLINE];
	bool		armed;
	bool		may_orphan;
} SiftUncommittedGuard;

extern void sift_uncommitted_guard_init(SiftUncommittedGuard *g, Relation rel);
extern BlockNumber sift_uncommitted_guard_alloc_meta(SiftUncommittedGuard *g, Relation rel);
extern void sift_uncommitted_guard_track_extents(SiftUncommittedGuard *g, const SiftExtent *ext, int n);
extern void sift_uncommitted_guard_track_blocks(SiftUncommittedGuard *g, const BlockNumber *blks, int n);
extern void sift_uncommitted_guard_track_part(SiftUncommittedGuard *g, const SiftPartDesc *d, uint32 part_id);
extern void sift_uncommitted_guard_transfer(SiftUncommittedGuard *dst, SiftUncommittedGuard *src);
extern void sift_uncommitted_guard_disarm(SiftUncommittedGuard *g);
extern void sift_uncommitted_guard_abort_quiet(SiftUncommittedGuard *g);
extern void sift_uncommitted_guard_rethrow(SiftUncommittedGuard *g, bool committed);
extern void sift_uncommitted_guard_finish(SiftUncommittedGuard *g, bool committed);
extern void sift_fsm_release_part_quiet(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id);

#endif							/* SIFT_CORE_F2_FSM_RELEASE_GUARD_H */
