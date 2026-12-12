#include "postgres.h"
#include "core/bounds.h"

#include "port/pg_bitutils.h"

#include "col/f2/l0/stage_int.h"
#include "col/f2/part/vis.h"

#define DEL_HTAB_MIN	64

static uint32
del_slot(const SiftTxnStage *st, uint64 tid)
{
	return (uint32) ((tid * UINT64CONST(0x9E3779B97F4A7C15)) >> 32) & (st->del_htab_cap - 1);
}

void
sift_stage_del_index_add(SiftTxnStage *st, int i)
{
	uint32		p = del_slot(st, st->dels[i].tid);

	while (st->del_htab[p] != 0)
		p = (p + 1) & (st->del_htab_cap - 1);
	st->del_htab[p] = i + 1;
}

static void
index_deletes(SiftTxnStage *st)
{
	sift_phase_visit(sift_resource_id(col_stage_delete, index_deletes_visits, count));
	memset(st->del_htab, 0, st->del_htab_cap * sizeof(uint32));
	for (int i = 0; i < st->ndels; i++)
		sift_stage_del_index_add(st, i);
}

/* The table again for the deletes of dels: after a subtransaction dropped some, a flush emptied them, or the table is over three quarters full */
void
sift_stage_del_index_reset(SiftTxnStage *st)
{
	sift_phase_visit(sift_resource_id(col_stage_delete, stage_del_index_reset_visits, count));
	uint32		cap = pg_nextpower2_32(Max((uint32) st->ndels * 2, DEL_HTAB_MIN));
	MemoryContext old = MemoryContextSwitchTo(st->cx);

	if (st->del_htab != NULL && st->del_htab_cap != cap)
	{
		pfree(st->del_htab);
		st->del_htab = NULL;
	}
	if (st->del_htab == NULL)
		st->del_htab = palloc(cap * sizeof(uint32));
	MemoryContextSwitchTo(old);
	st->del_htab_cap = cap;
	index_deletes(st);
}

/* The row of dels that deletes tid, -1 for none */
static int
del_row(const SiftTxnStage *st, uint64 tid)
{
	if (st == NULL || st->ndels == 0)
		return -1;
	for (uint32 p = del_slot(st, tid); st->del_htab[p] != 0; p = (p + 1) & (st->del_htab_cap - 1))
		if (st->dels[st->del_htab[p] - 1].tid == tid)
			return (int) st->del_htab[p] - 1;
	return -1;
}

bool
sift_stage_find_delete(Relation rel, uint64 tid, TransactionId *xmax, CommandId *cmax, bool *has_succ, uint64 *succ)
{
	const SiftTxnStage *st = sift_stage_peek(rel);
	int			i = del_row(st, tid);

	if (i < 0)
		return false;
	*xmax = st->dels[i].xmax;
	*cmax = st->dels[i].cmax;
	*has_succ = st->dels[i].is_update;
	*succ = st->dels[i].succ_tid;
	return true;
}

SubTransactionId
sift_stage_delete_sub(const SiftTxnStage *st, uint64 tid)
{
	int			i = del_row(st, tid);

	return i < 0 ? InvalidSubTransactionId : st->dels[i].subxid;
}

static void
del_index_remove(SiftTxnStage *st, int row)
{
	uint32		mask = st->del_htab_cap - 1;
	uint32		at = del_slot(st, st->dels[row].tid);

	while (st->del_htab[at] != row + 1)
	{
		SIFT_INVARIANT(st->del_htab[at] != 0, "sift: the index of the staged deletes does not name delete %d", row);
		at = (at + 1) & mask;
	}
	for (uint32 next = (at + 1) & mask; st->del_htab[next] != 0; next = (next + 1) & mask)
	{
		uint32		home = del_slot(st, st->dels[st->del_htab[next] - 1].tid);

		if (((next - home) & mask) >= ((next - at) & mask))
		{
			st->del_htab[at] = st->del_htab[next];
			at = next;
		}
	}
	st->del_htab[at] = 0;
}

/* The deletes of a subtransaction that ended: its parent's (a commit) or gone (an abort). In the order they were staged, those of the subtransaction are the last ones */
void
sift_stage_del_end_sub(SiftTxnStage *st, SubTransactionId sub, SubTransactionId parent)
{
	int			kept = 0;

	if (!st->dels_disordered)
	{
		for (int i = st->ndels - 1; i >= 0 && st->dels[i].subxid == sub; i--)
			if (parent != InvalidSubTransactionId)
				st->dels[i].subxid = parent;
			else
			{
				del_index_remove(st, i);
				st->ndels--;
			}
		return;
	}
	for (int i = 0; i < st->ndels; i++)
		if (st->dels[i].subxid != sub || parent != InvalidSubTransactionId)
		{
			st->dels[kept] = st->dels[i];
			if (st->dels[kept].subxid == sub)
				st->dels[kept].subxid = parent;
			kept++;
		}
	if (kept < st->ndels)
	{
		st->ndels = kept;
		sift_stage_del_index_reset(st);
	}
}

static int
delete_order(const void *a, const void *b)
{
	const SiftStageDel *x = a, *y = b;

	return sift_stage_addr_cmp(&x->tid, &y->tid);
}

void
sift_stage_del_stream(SiftTxnStage *st, Snapshot snap, void (*emit) (void *, uint64 *, int), void *arg)
{
	sift_phase_visit(sift_resource_id(col_stage_delete, stage_del_stream_visits, count));
	uint64 ids[128];
	int n = 0;

	if (st == NULL || st->ndels == 0)
		return;
	qsort(st->dels, st->ndels, sizeof(SiftStageDel), delete_order);
	st->dels_disordered = true;
	index_deletes(st);
	for (int i = 0; i < st->ndels; i++)
	{
		const SiftStageDel *d = &st->dels[i];

		if (!sift_vis_deleted(d->xmax, d->cmax, snap))
			continue;
		if (n == lengthof(ids))
		{
			emit(arg, ids, n);
			n = 0;
		}
		ids[n++] = d->tid;
	}
	if (n)
		emit(arg, ids, n);
}
