/*
 * core/extlock.h - the one way sift holds the relation extension lock.
 *
 * PostgreSQL forbids every other heavyweight lock while the extension lock is held (an assertion in LockAcquireExtended since 19; a lock-order violation in any build). Whatever runs under
 * it may report: the error context of the index, the damage record and the catalog of sift look names and access methods up, and a lookup reads a catalog under a lock whenever the
 * cache misses (a build with CATCACHE_FORCE_RELEASE, as the assert lane has, misses every time). So the lock is taken here after the lines of the error contexts are resolved and kept
 * in their scopes (core/errctx.h) and the catalog of sift is read; the section below reads no cache that a report could miss, and takes no heavyweight lock.
 * sift_extension_lock is for the one section that must exclude the members of a parallel build too (the append of a value store: the extension lock is the only heavyweight lock
 * that lock group members do not share, src/backend/storage/lmgr/README "group locking"); every other write extends through sift_extend_zeroed_to and holds the lock for that extension only.
 * A test gate waits for an advisory lock, which is a heavyweight lock: it never waits under this one (sift_test_wait fails there), a gate of the directory updates waits when the lock is released.
 * scripts/check/extlock.sh fails a file that takes the lock or extends a relation under it any other way.
 * Lock order: the content lock of a buffer of the relation (Block 0 above all) is taken before the extension lock, never while it is held, as PostgreSQL extends a relation under the
 * buffers a split holds: sift_blk_new extends under Block 0, so the extension lock waits on nothing that Block 0 waits on.
 */
#ifndef SIFT_EXTLOCK_H
#define SIFT_EXTLOCK_H

#include "storage/bufmgr.h"
#include "storage/smgr.h"
#include "core/page.h"
#include "utils/rel.h"

#ifdef SIFT_TESTING
/* Testing knob (sift.test_disk_blocks, 0 = off): the blocks a relation file may grow to before an extension fails as a full disk does */
extern PGDLLIMPORT int sift_test_disk_blocks;
extern void sift_test_check_disk_full(BlockNumber nblocks);
#else
#define sift_test_check_disk_full(nblocks) ((void) 0)
#endif

/* The lines of the error contexts and the catalog of sift resolved for sift_extension_lock ahead of it: a caller that locks Block 0 first resolves them before Block 0 */
extern void sift_extension_prepare(Relation rel);
extern void sift_extension_lock(Relation rel);
extern void sift_extension_unlock(Relation rel);
/* The end of sift_extension_prepare or sift_extension_lock on every path, an error before the lock was granted included */
extern void sift_extension_release(Relation rel);

/* Whether this backend holds the lock taken by sift_extension_lock now (an error or a rolled back subtransaction released it without a call to the unlock) */
extern bool sift_extension_held(void);

/* The blocks of the main fork, of a fake relcache entry too (RelationGetNumberOfBlocks asserts the relkind, which a fake entry has not) */
static inline BlockNumber
sift_main_nblocks(Relation rel)
{
	return smgrnblocks(RelationGetSmgr(rel), MAIN_FORKNUM);
}

/* The blocks of the relation up to nblocks zeroed, the last one returned locked: ExtendBufferedRelTo, which takes the lock itself */
extern Buffer sift_extend_zeroed_to(Relation rel, BlockNumber nblocks);
/* The same through a buffer access strategy (a bulk write ring keeps the extension of a big build out of the shared buffers) */
extern Buffer sift_extend_zeroed_to_bas(Relation rel, BlockNumber nblocks, BufferAccessStrategy bas);
/* Extend [eof, nblocks) through shared buffers when the caller already holds sift_extension_lock(rel); returns the new EOF */
extern BlockNumber sift_extend_zeroed_locked_to(Relation rel, BlockNumber eof, BlockNumber nblocks);

#endif							/* SIFT_EXTLOCK_H */
