/*
 * host_pg/primitives.c - Canonical format-independent PostgreSQL host primitives.
 *
 * Shared memory-context, BufFile, and single-block read-copy helpers wrapped in
 * SIFT_HOST_TRY / SIFT_HOST_CATCH so Rust FFI bridges and PG host modules reuse
 * one implementation without duplicating PG_TRY trampolines.
 */
#include "postgres/ffi.h"
#include "core/sift.h"
#include "utils/rel.h"

#include "access/multixact.h"
#include "access/transam.h"
#include "storage/bufmgr.h"
#include "storage/buffile.h"
#include "storage/bufpage.h"
#include "storage/lwlock.h"
#include "utils/memutils.h"
#include "access/parallel.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "nodes/pg_list.h"
#include "storage/bufmgr.h"

SiftStatus sift_host_pg_mcxt_reset(MemoryContext cx, SiftErrBuf *err) {
	SiftStatus	st;

	if (cx == NULL)
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextReset(cx);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_host_pg_mcxt_delete(MemoryContext cx, SiftErrBuf *err) {
	SiftStatus	st;

	if (cx == NULL)
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextDelete(cx);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_host_pg_mcxt_create_small(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err) {
	SiftStatus	st;

	*out = NULL;
	SIFT_HOST_TRY(err, st)
	{
		*out = AllocSetContextCreateInternal(parent ? parent : CurrentMemoryContext, name, ALLOCSET_SMALL_SIZES);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_pg_buffile_write(BufFile *f, const void *data, Size len, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(BufFileWrite(f, data, len));
}

SiftStatus
sift_host_pg_buffile_read(BufFile *f, void *dst, Size len, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(BufFileReadExact(f, dst, len));
}

SiftStatus
sift_host_pg_blk_read_copy(Relation rel, BlockNumber blk, BufferAccessStrategy bas,
						   void *dst, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Buffer		buf;

		if (!BlockNumberIsValid(blk))
			SIFT_CORRUPT(rel, "A link names the invalid block number %u.", blk);
		buf = ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_NORMAL, bas);

		LockBuffer(buf, BUFFER_LOCK_SHARE);
		memcpy(dst, BufferGetPage(buf), BLCKSZ);
		UnlockReleaseBuffer(buf);
	); }

bool sift_pg_xid_precedes(TransactionId a, TransactionId b) { return TransactionIdPrecedes(a, b); }
bool sift_pg_xid_follows(TransactionId a, TransactionId b) { return TransactionIdFollows(a, b); }
bool sift_pg_xid_precedes_or_equals(TransactionId a, TransactionId b) { return TransactionIdPrecedesOrEquals(a, b); }
bool sift_pg_mxid_precedes(MultiXactId a, MultiXactId b) { return MultiXactIdPrecedes(a, b); }
void sift_pg_lock_buffer(Buffer buffer, int mode) {
	if (mode == SIFT_BUF_LOCK_NONE)
		LockBuffer(buffer, BUFFER_LOCK_UNLOCK);
	else if (mode == SIFT_BUF_LOCK_SHARE)
		LockBuffer(buffer, BUFFER_LOCK_SHARE);
	else
		LockBuffer(buffer, BUFFER_LOCK_EXCLUSIVE);
}
int sift_pg_tranche_new(const char *name) { return sift_tranche_new(name); }
void sift_pg_tranche_register(int tranche, const char *name) { sift_tranche_register(tranche, name); }

/* Canonical generic PG leaf primitives shared across all Rust crates */
SiftStatus sift_pg_check_interrupts(SiftErrBuf *err) { SIFT_LEAF_TRY(CHECK_FOR_INTERRUPTS()); }
MemoryContext sift_pg_mcxt_current(void) { return CurrentMemoryContext; }
MemoryContext sift_pg_mcxt_switch(MemoryContext cx) { return MemoryContextSwitchTo(cx); }
MemoryContext sift_pg_mcxt_chunk_ctx(void *p) { return GetMemoryChunkContext(p); }
void sift_pg_mcxt_reset_if(MemoryContext cx) { if (cx != NULL) MemoryContextReset(cx); }
void sift_pg_mcxt_delete_if(MemoryContext cx) { if (cx != NULL) MemoryContextDelete(cx); }
void sift_pg_pfree_if(void *p) { if (p != NULL) pfree(p); }
bool sift_pg_is_parallel_worker(void) { return IsParallelWorker(); }
uint64 sift_pg_is_parallel_worker_u64(void) { return (uint64) IsParallelWorker(); }
uint64 sift_pg_list_length(const List *l) { return (uint64) list_length(l); }
SiftStatus sift_pg_rel_nblocks(Relation rel, BlockNumber *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = RelationGetNumberOfBlocks(rel)); }
SiftStatus sift_pg_lappend(List *l, void *d, List **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = lappend(l, d)); }
SiftStatus sift_pg_lappend_oid(List *l, Oid v, List **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = lappend_oid(l, v)); }
SiftStatus sift_pg_exec_drop_slot(TupleTableSlot *s, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecDropSingleTupleTableSlot(s)); }
SiftStatus sift_pg_exec_clear_tuple(TupleTableSlot *s, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecClearTuple(s)); }
