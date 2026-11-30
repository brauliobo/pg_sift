/*
 * col/f2/heap_probe.c - which entries of an index the heap has no live version for (heap_probe.h)
 *
 * The track_changes triggers of an index built concurrently are visible to a writer from the commit of the build's first pass: a writer that was running before it deletes and updates rows the
 * first pass indexed without a word to the index. The validation pass, which every such writer has finished before, asks the heap for them, as it asks it for the rows the first pass missed.
 */
#include "postgres.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/visibilitymap.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/procarray.h"
#include "storage/smgr.h"

#include "col/f2/heap_probe.h"
#include "col/f2/vacuum/vm.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/visibility/visibility.h"

#define PROBE_BATCH_MAX_BYTES (8 * 1024 * 1024)
#define PROBE_VM_MAX_BYTES (8 * 1024 * 1024)

#define probe_sort_key(tid) ((int64) *(tid))
#define probe_sort_zero(tid) 0
SIFT_DEFINE_RADIX_SORT(sort_tids, uint64, probe_sort_key, probe_sort_zero, probe_sort_zero, palloc, pfree, sift_sort_u64)

static uint8
pack_visible(const uint8 *map)
{
	uint16		bits = (map[0] | ((uint16) map[1] << 8)) & 0x5555;

	bits = (bits | (bits >> 1)) & 0x3333;
	bits = (bits | (bits >> 2)) & 0x0f0f;
	return (uint8) (bits | (bits >> 4));
}

/*
 * CIC and RIC hold ShareUpdateExclusiveLock on the heap throughout, so VACUUM cannot remove a pre-trigger dead row and
 * then mark its page all-visible. Writers that can clear a sampled bit already have track_changes.
 */
static void
load_visible(SiftHeapProbe *pr)
{
	Relation	heap = pr->heap;
	SMgrRelation smgr = RelationGetSmgr(heap);
	Size		budget = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2, PROBE_VM_MAX_BYTES);
	BlockNumber nvm;
	Size		bytes;

	if (!smgrexists(smgr, VISIBILITYMAP_FORKNUM))
		return;
	nvm = smgrnblocks(smgr, VISIBILITYMAP_FORKNUM);
	pr->vm_heap_blocks = Min(RelationGetNumberOfBlocks(heap), (uint64) nvm * SIFT_VM_BLOCKS_PER_PAGE);
	pr->cached_blocks = Min(pr->vm_heap_blocks, (uint64) budget * 8);
	bytes = ((Size) pr->cached_blocks + 7) / 8;
	if (bytes == 0)
		return;
	pr->visible = palloc(bytes);
	for (Size pos = 0; pos < bytes;)
	{
		Buffer		buf = ReadBufferExtended(heap, VISIBILITYMAP_FORKNUM, pos / (SIFT_VM_MAPSIZE / 2), RBM_ZERO_ON_ERROR, NULL);
		Size		n = Min(bytes - pos, SIFT_VM_MAPSIZE / 2);
		const uint8 *map = (const uint8 *) PageGetContents(BufferGetPage(buf));

		CHECK_FOR_INTERRUPTS();
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		for (Size i = 0; i < n; i++)
			pr->visible[pos + i] = pack_visible(&map[2 * i]);
		UnlockReleaseBuffer(buf);
		pos += n;
#ifdef SIFT_TESTING
		pr->vm_pages++;
#endif
	}
}

void
sift_heap_probe_begin(SiftHeapProbe *pr, Relation heap)
{
	Size		budget = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 8, PROBE_BATCH_MAX_BYTES);
	Size		counters = (1 << SIFT_RADIX_MAX_DIGIT) * sizeof(uint32);

	*pr = (SiftHeapProbe) {.heap = heap,.oldest = GetOldestNonRemovableTransactionId(heap),.cx = CurrentMemoryContext,
		.max_tids = (budget - counters) / (2 * sizeof(uint64))};
	load_visible(pr);
}

void
sift_heap_probe_end(SiftHeapProbe *pr)
{
	Size		freed = 0;

#ifdef SIFT_TESTING
	if (sift_test_build_gate)
		elog(DEBUG1, "sift validation probe: " UINT64_FORMAT " VM pages, " UINT64_FORMAT " heap pages, " UINT64_FORMAT " batches",
			 pr->vm_pages, pr->heap_pages, pr->batches);
#endif
	if (pr->visible != NULL)
	{
		pfree(pr->visible);
		freed += ((Size) pr->cached_blocks + 7) / 8;
	}
	if (pr->tids != NULL)
	{
		pfree(pr->tids);
		freed += pr->max_tids * sizeof(uint64);
	}
	sift_mem_release_os(freed);
}

/* The line pointer at off, following the root redirect when present. */
static ItemId
chain_item(Page page, OffsetNumber *off)
{
	ItemId		lp;

	for (;;)
	{
		if (*off > PageGetMaxOffsetNumber(page))
			return NULL;
		lp = PageGetItemId(page, *off);
		if (!ItemIdIsRedirected(lp))
			break;
		*off = ItemIdGetRedirect(lp);
	}
	return ItemIdIsNormal(lp) ? lp : NULL;
}

static bool
probe_gone(SiftHeapProbe *pr, Buffer buf, uint64 tid, SiftPendDelRec *rec)
{
	const BlockNumber blk = (BlockNumber) (tid >> 16);
	OffsetNumber off = (OffsetNumber) (tid & 0xFFFF);
	Page		page = BufferGetPage(buf);
	ItemId		lp;
	TransactionId xmax = InvalidTransactionId;
	bool		gone = true;

	while (gone && (lp = chain_item(page, &off)) != NULL)
	{
		HeapTupleHeader tuple = (HeapTupleHeader) PageGetItem(page, lp);
		HeapTupleData ht = {.t_data = tuple,.t_len = ItemIdGetLength(lp),.t_tableOid = RelationGetRelid(pr->heap)};

		if (HeapTupleHeaderXminCommitted(tuple) && (tuple->t_infomask & HEAP_XMAX_INVALID))
		{
			gone = false;
			break;
		}
		ItemPointerSet(&ht.t_self, blk, off);
		switch (HeapTupleSatisfiesVacuum(&ht, pr->oldest, buf))
		{
			case HEAPTUPLE_DEAD:
				xmax = InvalidTransactionId;
				break;
			case HEAPTUPLE_RECENTLY_DEAD:
				xmax = HeapTupleHeaderGetUpdateXid(ht.t_data);
				break;
			default:
				gone = false;
				continue;
		}
		if (!HeapTupleHeaderIsHotUpdated(ht.t_data))
			break;
		off = ItemPointerGetOffsetNumber(&ht.t_data->t_ctid);
	}
	if (gone)
		*rec = (SiftPendDelRec) {.tid = tid,.xmax = xmax,.cmax = 0};
	return gone;
}

static void
probe_block(SiftHeapProbe *pr, BlockNumber blk, const uint64 *tids, int n, SiftHeapProbeDead record, void *arg)
{
	SiftPendDelRec dead[MaxHeapTuplesPerPage];
	int			ndead = 0;
	Buffer		buf = ReadBuffer(pr->heap, blk);

#ifdef SIFT_TESTING
	pr->heap_pages++;
#endif
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	for (int i = 0; i < n; i++)
		if ((i == 0 || tids[i] != tids[i - 1]) && probe_gone(pr, buf, tids[i], &dead[ndead]))
			ndead++;
	UnlockReleaseBuffer(buf);

	for (int i = 0; i < ndead; i++)
		record(arg, dead[i]);
}

void
sift_heap_probe_flush(SiftHeapProbe *pr, SiftHeapProbeDead record, void *arg)
{
	Buffer		vm = InvalidBuffer;

	if (pr->ntids == 0)
		return;
#ifdef SIFT_TESTING
	pr->batches++;
#endif
	sort_tids(pr->tids, pr->ntids);
	for (int i = 0, end; i < pr->ntids; i = end)
	{
		BlockNumber blk = pr->tids[i] >> 16;

		CHECK_FOR_INTERRUPTS();
		for (end = i + 1; end < pr->ntids && (pr->tids[end] >> 16) == blk; end++)
			;
		/* Any VM pages beyond the bitset's budget are consulted in heap block order. */
		if (blk >= pr->cached_blocks && blk < pr->vm_heap_blocks &&
			(visibilitymap_get_status(pr->heap, blk, &vm) & VISIBILITYMAP_ALL_VISIBLE) != 0)
			continue;
		probe_block(pr, blk, pr->tids + i, end - i, record, arg);
	}
	if (BufferIsValid(vm))
		ReleaseBuffer(vm);
	pr->ntids = 0;
}

void
sift_heap_probe_add(SiftHeapProbe *pr, uint64 tid, SiftHeapProbeDead record, void *arg)
{
	BlockNumber blk = tid >> 16;

	if (blk < pr->cached_blocks && (pr->visible[blk / 8] & (1U << (blk % 8))) != 0)
		return;
	if (pr->tids == NULL)
		pr->tids = MemoryContextAlloc(pr->cx, pr->max_tids * sizeof(uint64));
	pr->tids[pr->ntids++] = tid;
	if (pr->ntids == pr->max_tids)
		sift_heap_probe_flush(pr, record, arg);
}
