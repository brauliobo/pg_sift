/*
 * core/f2/manifest/release.c - who may still read the blocks a commit of the manifest releases.
 */
#include "core/host.h"

#include "access/xact.h"
#include "storage/proc.h"

#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/int.h"
#include "core/waits.h"

/*
 * Whether the blocks a commit releases wait for the xid of its own transaction. A VACUUM's xid is not in the snapshots of other backends (PROC_IN_VACUUM), and a worker of a parallel
 * query or a maintenance pass has none worth taking (the xid is burned for it): those wait for the next xid as of the moment block 0 is locked, which every snapshot that read the
 * old manifest precedes. An index or table no one else can read has no reader of its own releases: one the transaction created, or an index the build of a concurrent CREATE INDEX has not made ready.
 */
bool
sift_manifest_unshared(Relation rel)
{
	return rel->rd_createSubid != InvalidSubTransactionId || (rel->rd_index != NULL && !rel->rd_index->indisready);
}

bool
sift_manifest_waits_own_xid(Relation rel, int nrel)
{
	return nrel > 0 && !sift_manifest_unshared(rel) && (MyProc->statusFlags & PROC_IN_VACUUM) == 0 && !IsInParallelMode() &&
		FullTransactionIdIsValid(GetTopFullTransactionIdIfAny());
}

void
sift_mf_free_created(Relation rel, BlkVec *created)
{
	sift_fsm_release_unpublished_blocks(rel, created->v, &created->n);
}

void
sift_mf_free_created_quiet(Relation rel, BlkVec *created)
{
	sift_fsm_release_unpublished_blocks_quiet(rel, created->v, &created->n);
}

/*
 * Block 0 locked with room in the queue of released extents for the n the commit releases in its record: what makes the room (a new tail page, a grown slab, an extension of the relation,
 * a reclaim that reads the horizon) is done under no lock of the commit, and done again in the rare case another release took the room before block 0 was taken
 */
Buffer
sift_mf_lock_release_room(Relation rel, int n, int nstruct)
{
	for (int tries = 0;; tries++)
	{
		Buffer		buf0;

		CHECK_FOR_INTERRUPTS();
		if (n > 0)
			sift_fsm_prepare_release(rel, n);
		if (nstruct > 0 && tries > 0)
			(void) sift_fsm_prepare_struct_release(rel, nstruct);
		buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
		if ((n == 0 || sift_fsm_release_room(rel, n)) && (nstruct == 0 || sift_fsm_struct_release_room(rel, nstruct)))
			return buf0;
		UnlockReleaseBuffer(buf0);
		if (tries + 1 >= SIFT_MF_RETRY_MAX)
			ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE),
							errmsg("sift index \"%s\": could not reserve release queue room after %d attempts",
								   RelationGetRelationName(rel), tries + 1),
							errhint("Concurrent manifest commits contended for the release queue; retry the statement.")));
		if (tries >= 8)
			sift_wait(SIFT_WAIT_NAP, Min(tries - 7, 10));
	}
}
