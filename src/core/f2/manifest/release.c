/*
 * core/f2/manifest/release.c - who may still read the blocks a commit of the manifest releases.
 */
#include "core/host.h"

#include "access/xact.h"
#include "storage/proc.h"

#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/int.h"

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

/* If another release took the prepared space, grow the queues without dropping Block 0. */
Buffer
sift_mf_lock_release_room(Relation rel, int n, int nstruct)
{
	Buffer		buf0;

	if (n > 0)
		sift_fsm_prepare_release(rel, n);
	buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	if ((n == 0 || sift_fsm_release_room(rel, n)) && (nstruct == 0 || sift_fsm_struct_release_room(rel, nstruct)))
		return buf0;
	UnlockReleaseBuffer(buf0);
	return sift_fsm_reserve_release(rel, n, nstruct);
}
