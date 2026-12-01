/*
 * col/f1/seg/unitbuf.c - the buffer a segment reads a unit record into, kept by the backend between statements (core/cachebudget.h).
 */
#include "col/f1/seg/int.h"
#include "core/cachebudget.h"

/*
 * The buffer of a unit record is the largest of a lookup after the cursors (a unit of 100,000 rows is 400 kB), and a block that size grows the heap and goes back to the kernel
 * with its top when the statement ends (75 page faults for a lookup of 0.35 million instructions): the backend keeps the buffers of the segments it has closed, and the next
 * statement opens its segments with them. Taken by the first unit a segment reads, given back when the segment's context ends. A buffer is in the budget from its
 * allocation, so giving it back makes no room: the give-back runs inside the deletion of a context that may be the one a cache is evicting, and evicts nothing. A buffer larger
 * than a statement of the session may hold (sift_cache_scan_bytes: work_mem, sift.backend_cache_kb) is not kept: the records of wide values would stay in a backend that reads
 * them under a work_mem a fraction of their size, and as the newest entry it would outlast every other one the transaction end evicts to keep the budget.
 */
#define UNIT_KEEP		4

#define UNIT_KEEP_BYTES	((Size) 4 << 20)

static MemoryContext unit_spare_cx;

static struct
{
	uint8	   *buf;
	Size		cap;
} unit_spare[UNIT_KEEP];

static int	nunit_spare;
static uint64 unit_spare_tick;

static uint64
unit_spare_oldest(void)
{
	return nunit_spare > 0 ? unit_spare_tick : UINT64_MAX;
}

static bool
unit_spare_evict_one(void)
{
	if (nunit_spare == 0)
		return false;
	sift_cache_free(unit_spare[--nunit_spare].buf);
	return true;
}

static void
unit_spare_evict_all(void)
{
	while (unit_spare_evict_one())
		;
}

static const SiftCacheKind unit_spare_kind = {"col_unit_spare", unit_spare_oldest, unit_spare_evict_one, unit_spare_evict_all};

static void
unit_give_back(SegPriv *pv)
{
	if (pv->unitbuf == NULL)
		return;
	if (nunit_spare < UNIT_KEEP && pv->unitcap <= Min(UNIT_KEEP_BYTES, sift_cache_scan_bytes()))
	{
		unit_spare[nunit_spare++] = (typeof(unit_spare[0])) {pv->unitbuf, pv->unitcap};
		unit_spare_tick = sift_cache_tick();
	}
	else
		pfree(pv->unitbuf);
	pv->unitbuf = NULL;
	pv->unitcap = 0;
}

static void
unit_release(void *arg)
{
	unit_give_back(arg);
}

void
sift_cseg_unit_release(SiftColSegment *seg)
{
	unit_give_back(PRIV(seg));
}

Size
sift_cseg_unit_bytes(const SiftColSegment *seg)
{
	return PRIV(seg)->unitcap;
}

static void
unit_take_spare(SegPriv *pv, Size need)
{
	int			best = nunit_spare - 1;

	for (int i = 0; i < nunit_spare - 1; i++)
	{
		Size		cap = unit_spare[i].cap;
		Size		pick = unit_spare[best].cap;

		if (pick < need ? cap > pick : cap >= need && cap < pick)
			best = i;
	}
	pv->unitbuf = unit_spare[best].buf;
	pv->unitcap = unit_spare[best].cap;
	unit_spare[best] = unit_spare[--nunit_spare];
}

/* The buffer of a unit record holds len bytes and the SIFT_COL_PAD bytes the kernels read past the packed payload of its last chunk */
void
sift_cseg_unit_room(SiftColSegment *seg, SegPriv *pv, uint32 len)
{
	Size		need = (Size) len + SIFT_COL_PAD;
	Size		grow = 2 * pv->unitcap;

	if (need <= pv->unitcap)
		return;
	if (!pv->unit_kept)
	{
		MemoryContextCallback *cb;

		if (unit_spare_cx == NULL)
		{
			unit_spare_cx = sift_cache_create_context("sift cache unit buffers");
			sift_cache_register(&unit_spare_kind);
		}
		cb = MemoryContextAlloc(seg->mcxt, sizeof(MemoryContextCallback));
		*cb = (MemoryContextCallback) {unit_release, pv, NULL};
		MemoryContextRegisterResetCallback(seg->mcxt, cb);
		pv->unit_kept = true;
	}
	if (pv->unitbuf == NULL && nunit_spare > 0)
		unit_take_spare(pv, need);
	if (need > pv->unitcap)
	{
		Size		cap = Max(need, grow);

		pv->unitbuf = pv->unitbuf ? repalloc_huge(pv->unitbuf, cap) : MemoryContextAlloc(unit_spare_cx, cap);
		pv->unitcap = cap;
	}
}
