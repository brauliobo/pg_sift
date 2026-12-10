/*
 * table/f2/vm/clear.c - visibility map clears before DML (sift_tbl_vm_clear, sift_tbl_vm_clear_ranges).
 */
#include "postgres.h"

#include "access/visibilitymap.h"
#include "access/xact.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/resowner.h"

#include "col/f2/meta.h"
#include "core/compat.h"
#include "core/f2/vm_xlog.h"
#include "core/part_lock.h"
#include "core/shm/manifest.h"
#include "table/f2/vm/int.h"

void
sift_vm_words_mark(uint64 *words, uint64 base, uint64 lo, uint64 hi)
{
	uint64		last = base + SIFT_VM_BLOCKS_PER_PAGE - 1;

	if (hi < base || lo > last)
		return;
	lo = Max(lo, base) - base;
	hi = Min(hi, last) - base;
	for (uint64 w = lo / SIFT_VM_BLOCKS_PER_WORD; w < hi / SIFT_VM_BLOCKS_PER_WORD + 1; w++)
	{
		uint64		m = SIFT_VM_EVEN_BITS;

		if (w == lo / SIFT_VM_BLOCKS_PER_WORD)
			m &= ~UINT64CONST(0) << ((lo % SIFT_VM_BLOCKS_PER_WORD) * BITS_PER_HEAPBLOCK);
		if (w == hi / SIFT_VM_BLOCKS_PER_WORD)
			m &= ~UINT64CONST(0) >> ((SIFT_VM_BLOCKS_PER_WORD - 1 - hi % SIFT_VM_BLOCKS_PER_WORD) * BITS_PER_HEAPBLOCK);
		words[w] |= m;
	}
}

static uint64
meta_ro_flags(Relation rel)
{
	SiftShmIndexMeta peek;

	return sift_shm_manifest_peek(&rel->rd_locator, &peek) ? peek.ro_compat_flags : sift_col_meta_read(rel).common.ro_compat_flags;
}

static bool
vm_can_clear(Relation rel)
{
	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP)
		return false;
	if (sift_vm_rmgr_active())
		return true;
	if (meta_ro_flags(rel) & SIFT_ROCOMPAT_TABLE_VM)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift_table \"%s\" has a visibility map that this server cannot log", RelationGetRelationName(rel)),
						errhint("Add pg_sift to shared_preload_libraries to delete or update rows of this table.")));
	return false;
}

/* A writer holds the range until its staged changes have been published or aborted. */
typedef struct VmClearBatch
{
	RelFileLocator locator;
	FullTransactionId xid;
	BlockNumber base;
	uint32		cleared;
} VmClearBatch;

static VmClearBatch clear_batch;

/* The size of the map fork from the file: a backend that read the map before VACUUM created or extended the fork keeps the size it saw until it takes a lock it did not hold, reads no
 * page past it and would leave a bit VACUUM set since standing under its own delete */
static void
vm_forget_size(Relation rel)
{
	RelationGetSmgr(rel)->smgr_cached_nblocks[VISIBILITYMAP_FORKNUM] = InvalidBlockNumber;
}

#define VM_LOCKED_INLINE 8

StaticAssertDecl(SIFT_VM_LOCK_SLOTS <= 32, "vm stripe mask fits in uint32");

typedef struct VmLockedStripes
{
	RelFileLocator locator;
	uint32		stripes;
} VmLockedStripes;

static VmLockedStripes vm_locked_inline[VM_LOCKED_INLINE];
static VmLockedStripes *vm_locked = vm_locked_inline;
static int	vm_locked_n = 0;
static int	vm_locked_cap = VM_LOCKED_INLINE;
static bool vm_release_registered = false;

/*
 * Publish vm_changes after XACT_EVENT_PRE_COMMIT / PRE_PREPARE flushed staged
 * changes to disk, while ShareLock(SIFT_VM_LOCK_BASE + stripe) is still held
 * (RESOURCE_RELEASE_BEFORE_LOCKS runs before RESOURCE_RELEASE_LOCKS). Any VACUUM
 * that sampled vm_changes before the flush cannot then set VM bits over the
 * newly flushed changes once the lock is released.
 */
static void
vm_clear_release(ResourceReleasePhase phase, bool isCommit, bool isTopLevel, void *arg)
{
	if (phase != RESOURCE_RELEASE_BEFORE_LOCKS || (!isTopLevel && isCommit))
		return;
	for (int i = 0; i < vm_locked_n; i++)
	{
		uint32		mask = vm_locked[i].stripes;

		for (uint32 s = 0; mask != 0; s++, mask >>= 1)
			if (mask & UINT32_C(1))
				(void) sift_shm_tid_vm_changes(&vm_locked[i].locator, s, true);
	}
	clear_batch.cleared = 0;
	if (isTopLevel)
	{
		vm_locked = vm_locked_inline;
		vm_locked_n = 0;
		vm_locked_cap = VM_LOCKED_INLINE;
	}
}

static bool
vm_record_locked(const RelFileLocator *locator, uint32 stripe)
{
	const uint32 bit = UINT32_C(1) << stripe;

	if (!vm_release_registered)
	{
		RegisterResourceReleaseCallback(vm_clear_release, NULL);
		vm_release_registered = true;
	}
	for (int i = 0; i < vm_locked_n; i++)
		if (RelFileLocatorEquals(vm_locked[i].locator, *locator))
		{
			if (vm_locked[i].stripes & bit)
				return false;
			vm_locked[i].stripes |= bit;
			return true;
		}
	if (vm_locked_n == vm_locked_cap)
	{
		int			new_cap = vm_locked_cap * 2;

		if (vm_locked == vm_locked_inline)
		{
			/* check-memory: allow bounded by relations modified in one transaction */
			VmLockedStripes *p = MemoryContextAlloc(TopTransactionContext, (Size) new_cap * sizeof(*p));

			memcpy(p, vm_locked_inline, (Size) vm_locked_n * sizeof(*p));
			vm_locked = p;
		}
		else
			/* check-memory: allow bounded by relations modified in one transaction */
			vm_locked = repalloc(vm_locked, (Size) new_cap * sizeof(*vm_locked));
		vm_locked_cap = new_cap;
	}
	vm_locked[vm_locked_n++] = (VmLockedStripes) {.locator = *locator,.stripes = bit};
	return true;
}

static void
vm_lock_writer(Relation rel, uint32 stripe)
{
	LOCKTAG		tag;

	SET_LOCKTAG_PAGE(tag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId, SIFT_VM_LOCK_BASE + stripe);
	if (!LockHeldByMe(&tag, ShareLock, false))
	{
		LockPage(rel, SIFT_VM_LOCK_BASE + stripe, ShareLock);
		(void) sift_shm_tid_vm_changes(&rel->rd_locator, stripe, true);
		(void) vm_record_locked(&rel->rd_locator, stripe);
		clear_batch.cleared = 0;
	}
	else if (vm_record_locked(&rel->rd_locator, stripe))
		(void) sift_shm_tid_vm_changes(&rel->rd_locator, stripe, true);
}

void
sift_tbl_vm_clear(Relation rel, BlockNumber vblock)
{
	Buffer		vmbuf = InvalidBuffer;
	FullTransactionId xid;
	const BlockNumber base = vblock - vblock % SIFT_VM_BLOCKS_PER_WORD;
	const uint32 bit = UINT32_C(1) << (vblock - base);

	if (!vm_can_clear(rel))
		return;
	xid = GetTopFullTransactionId();
	vm_lock_writer(rel, sift_vm_stripe(vblock));
	if (!FullTransactionIdEquals(clear_batch.xid, xid) || !RelFileLocatorEquals(clear_batch.locator, rel->rd_locator) || clear_batch.base != base)
		clear_batch = (VmClearBatch) {.locator = rel->rd_locator,.xid = xid,.base = base};
	if (clear_batch.cleared & bit)
		return;
	vm_forget_size(rel);
	if (visibilitymap_get_status(rel, vblock, &vmbuf) != 0)
		(void) sift_vm_apply_clear(rel, vmbuf, vblock);
	if (BufferIsValid(vmbuf))
		ReleaseBuffer(vmbuf);
	clear_batch.cleared |= bit;
}

static int
vm_range_cmp(const void *a, const void *b)
{
	const SiftVmClearRange *x = a,
			   *y = b;

	return (x->lo > y->lo) - (x->lo < y->lo);
}

void
sift_tbl_vm_clear_ranges(Relation rel, SiftVmClearRange *ranges, int n)
{
	Buffer		vmbuf = InvalidBuffer;
	uint64		next = 0;
	int			first = 0,
				merged = 1;

	if (n == 0 || !vm_can_clear(rel))
		return;
	qsort(ranges, n, sizeof(*ranges), vm_range_cmp);
	for (int i = 1; i < n; i++)
		if (ranges[i].lo <= (uint64) ranges[merged - 1].hi + 1)
			ranges[merged - 1].hi = Max(ranges[merged - 1].hi, ranges[i].hi);
		else
			ranges[merged++] = ranges[i];
	n = merged;
	for (int i = 0; i < n; i++)
	{
		uint64		from = ranges[i].lo / SIFT_VM_BLOCKS_PER_WORD;
		uint32		count = Min(ranges[i].hi / SIFT_VM_BLOCKS_PER_WORD - from + 1, SIFT_VM_LOCK_SLOTS);

		for (uint32 w = 0; w < count; w++)
			vm_lock_writer(rel, (from + w) % SIFT_VM_LOCK_SLOTS);
	}
	vm_forget_size(rel);
	while (first < n)
	{
		uint64		words[SIFT_VM_WORDS_PER_PAGE] = {0};
		uint64		base = (uint64) SIFT_VM_PAGE_OF(Max(next, ranges[first].lo)) * SIFT_VM_BLOCKS_PER_PAGE;

		CHECK_FOR_INTERRUPTS();
		(void) visibilitymap_get_status(rel, (BlockNumber) base, &vmbuf);
		if (!BufferIsValid(vmbuf))
			break;
		next = base + SIFT_VM_BLOCKS_PER_PAGE;
		for (int i = first; i < n && ranges[i].lo < next; i++)
			sift_vm_words_mark(words, base, ranges[i].lo, ranges[i].hi);
		sift_vm_apply_clear_words(rel, vmbuf, words);
		while (first < n && ranges[first].hi < next)
			first++;
	}
	if (BufferIsValid(vmbuf))
		ReleaseBuffer(vmbuf);
}
