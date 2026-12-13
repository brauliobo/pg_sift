/*
 * col/f2/l0/stage_part.c - the buffers of the stage of a transaction by partition (col/f2/l0/stage.c): one for each partition its rows were routed to, found by the id of the partition.
 */
#include "core/host.h"

#include "catalog/pg_am_d.h"
#include "port/pg_bitutils.h"
#include "utils/lsyscache.h"
#include "utils/resowner.h"
#include "storage/buffile.h"

#include "col/f2/l0/stage_int.h"
#include "core/hash.h"
#include "core/bounds.h"
#include "core/memtrack.h"

SiftStageRowSource
sift_stage_row_source(Relation rel)
{
	if (rel->rd_rel->relkind != RELKIND_INDEX || get_rel_relam(rel->rd_index->indrelid) != HEAP_TABLE_AM_OID)
		return SIFT_STAGE_VALUES;
	/* Concurrent index validation can offer an existing heap tuple. */
	if (!rel->rd_index->indisvalid)
		return SIFT_STAGE_HEAP_VALUES;
	return SIFT_STAGE_HEAP_REFS;
}

static SiftRowBuf *
new_rowbuf(const SiftTxnStage *st)
{
	return sift_rowbuf_new(st->row_source == SIFT_STAGE_HEAP_REFS ? &(SiftPartSpec) {0} : &st->spec);
}

static uint32
part_home(const SiftTxnStage *st, uint64 part_id)
{
	return (uint32) (sift_fmix64(part_id) & st->part_htab_mask);
}

static void
part_htab_rebuild(SiftTxnStage *st)
{
	MemoryContext old = MemoryContextSwitchTo(st->cx);

	if (st->part_htab != NULL)
		pfree(st->part_htab);
	st->part_htab_mask = pg_nextpower2_32(Max(4 * (uint32) st->nparts, 16)) - 1;
	st->part_htab = palloc0((st->part_htab_mask + 1) * sizeof(uint32));
	MemoryContextSwitchTo(old);
	for (int i = 0; i < st->nparts; i++)
	{
		uint32		h = part_home(st, st->parts[i].part_id);

		while (st->part_htab[h] != 0)
			h = (h + 1) & st->part_htab_mask;
		st->part_htab[h] = i + 1;
	}
}

static SiftStagePart *
sift_stage_part_find(const SiftTxnStage *st, const SiftPartitionEntry *e)
{
	if (st->part_htab != NULL)
		for (uint32 h = part_home(st, e->part_id); st->part_htab[h] != 0; h = (h + 1) & st->part_htab_mask)
		{
			SiftStagePart *p = &st->parts[st->part_htab[h] - 1];

			if (p->part_id == e->part_id && memcmp(p->key_lo, e->key_lo, SIFT_BOUND_BYTES) == 0 &&
				memcmp(p->key_hi, e->key_hi, SIFT_BOUND_BYTES) == 0)
				return p;
		}
	return NULL;
}

SiftStagePart *
sift_stage_part_get(Relation rel, SiftTxnStage *st, const uint8 *key)
{
	MemoryContext old;
	const SiftPartitionEntry *e = sift_manifest_route(rel, &st->routing, key);
	SiftStagePart *p = sift_stage_part_find(st, e);

	if (p != NULL)
		return p;
	old = MemoryContextSwitchTo(st->cx);
	if (st->nparts == st->cap_parts)
	{
		st->cap_parts = st->cap_parts > 0 ? st->cap_parts * 2 : 8;
		st->parts = st->parts ? repalloc(st->parts, st->cap_parts * sizeof(SiftStagePart)) : palloc(st->cap_parts * sizeof(SiftStagePart));
	}
	p = &st->parts[st->nparts];
	*p = (SiftStagePart) {.part_id = e->part_id,.rb = new_rowbuf(st),.tid_min = UINT64_MAX};
	memcpy(p->key_lo, e->key_lo, SIFT_BOUND_BYTES);
	memcpy(p->key_hi, e->key_hi, SIFT_BOUND_BYTES);
	MemoryContextSwitchTo(old);
	st->nparts++;
	if (st->part_htab == NULL || (uint32) st->nparts * 2 > st->part_htab_mask + 1)
		part_htab_rebuild(st);
	else
	{
		uint32		h = part_home(st, e->part_id);

		while (st->part_htab[h] != 0)
			h = (h + 1) & st->part_htab_mask;
		st->part_htab[h] = st->nparts;
	}
	sift_stage_part_changed(st, p);
	return p;
}

void
sift_stage_part_trim_tail(SiftTxnStage *st, SiftStagePart *p)
{
	while (p->rb->n > 0 && p->ndropped > 0 && bms_is_member(p->rb->n - 1, p->dropped))
	{
		p->dropped = bms_del_member(p->dropped, p->rb->n - 1);
		p->ndropped--;
		st->ndropped--;
		sift_rowbuf_drop_at(p->rb, p->rb->n - 1);
	}
}

void
sift_stage_part_mark_dropped(SiftTxnStage *st, SiftStagePart *p, uint32 row_idx)
{
	MemoryContext old = MemoryContextSwitchTo(st->cx);

	p->dropped = bms_add_member(p->dropped, (int) row_idx);
	MemoryContextSwitchTo(old);
	p->ndropped++;
	st->ndropped++;
}

void
sift_stage_renew_part(SiftTxnStage *st, SiftStagePart *p)
{
	MemoryContext old;
	Size		freed = p->rb->mem_bytes;

	sift_rowbuf_free(p->rb);
	sift_mem_release_os(freed);
	old = MemoryContextSwitchTo(st->cx);
	p->rb = new_rowbuf(st);
	MemoryContextSwitchTo(old);
	p->tid_min = UINT64_MAX;
	p->tid_max = 0;
	st->ndropped -= p->ndropped;
	bms_free(p->dropped);
	p->dropped = NULL;
	p->ndropped = 0;
	p->sub_disordered = false;
	sift_stage_part_changed(st, p);
	sift_stage_tid_invalidate(st);
}

static bool
prefix_row(SiftRowBuf *rb, int r, void *arg)
{
	return r < *(const int *) arg;
}

void
sift_stage_forget_prefix(SiftTxnStage *st, SiftStagePart *p, int n)
{
	if (n == 0)
		return;
	(void) sift_rowbuf_drop_if(p->rb, prefix_row, &n);
	sift_stage_part_changed(st, p);
	sift_stage_tid_invalidate(st);
}

/*
 * A row the transaction staged and deleted again (an INSERT its own DELETE or UPDATE ended) is in no snapshot a later statement can have: at the commit, when no subtransaction can roll back
 * either of the two, both are dropped, and nothing of the row is ever written. The rows and the deletes are matched by the address of the version.
 */
typedef struct Cancel
{
	uint64	   *dead;			/* the addresses of the staged deletes, ascending */
	int			ndead;
	bool	   *hit;
} Cancel;

static bool
cancels(SiftRowBuf *rb, int r, void *arg)
{
	Cancel	   *c = arg;
	const uint64 *at = bsearch(&rb->tid[r], c->dead, c->ndead, sizeof(uint64), sift_stage_addr_cmp);

	if (at == NULL)
		return false;
	c->hit[at - c->dead] = true;
	return true;
}

void
sift_stage_cancel_staged(SiftTxnStage *st)
{
	Cancel		c = {.ndead = st->ndels};
	int			kept = 0;
	int			cancelled = 0;

	if (st->ndels == 0)
		return;
	c.dead = palloc(st->ndels * sizeof(uint64));
	for (int i = 0; i < st->ndels; i++)
		c.dead[i] = st->dels[i].tid;
	qsort(c.dead, st->ndels, sizeof(uint64), sift_stage_addr_cmp);
	c.hit = palloc0(st->ndels * sizeof(bool));
	for (int i = 0; i < st->nparts; i++)
	{
		cancelled += sift_rowbuf_drop_if(st->parts[i].rb, cancels, &c);
		sift_stage_part_changed(st, &st->parts[i]);
	}
	if (cancelled == 0)
	{
		pfree(c.dead);
		pfree(c.hit);
		return;
	}
	sift_stage_tid_invalidate(st);
	for (int i = 0; i < st->ndels; i++)
	{
		const uint64 *at = bsearch(&st->dels[i].tid, c.dead, c.ndead, sizeof(uint64), sift_stage_addr_cmp);
		const uint64 *succ = st->dels[i].is_update ? bsearch(&st->dels[i].succ_tid, c.dead, c.ndead, sizeof(uint64), sift_stage_addr_cmp) : NULL;

		if (c.hit[at - c.dead])
			continue;
		st->dels[i].is_update = st->dels[i].is_update && (succ == NULL || !c.hit[succ - c.dead]);
		st->dels[kept++] = st->dels[i];
	}
	st->ndels = kept;
	pfree(c.dead);
	pfree(c.hit);
}

/* AFTER ROW events consume the heap references in insertion order. A nested command has its own queue. */
typedef struct SiftUpdateQueue
{
	struct SiftUpdateQueue *next;
	SiftStageBy by;
	BufFile    *file;
	uint64		n;
	uint64		pos;
	SiftUpdateRef rows[32];
} SiftUpdateQueue;

void
sift_stage_queue_update(SiftTxnStage *st, const uint8 *key, uint64 tid, SiftStageBy by)
{
	MemoryContext old = MemoryContextSwitchTo(st->cx);
	SiftUpdateQueue *q = st->updates;
	SiftUpdateRef ref = {.tid = tid};

	sift_phase_visit(sift_resource_id(col_stage_update, queue_update_visits, count));
	memcpy(ref.key, key, sizeof(ref.key));
	if (!q || q->by.cid != by.cid || q->by.sub != by.sub || q->pos != 0)
	{
		q = palloc0(sizeof(*q));
		q->next = st->updates;
		st->updates = q;
		q->by = by;
		q->by.provisional = false;
		st->sub_max = Max(st->sub_max, by.sub);
	}
	if (q->n < lengthof(q->rows))
		q->rows[q->n] = ref;
	else
	{
		if (!q->file)
		{
			ResourceOwner saved = CurrentResourceOwner;

			CurrentResourceOwner = TopTransactionResourceOwner;
			q->file = BufFileCreateTemp(false);
			CurrentResourceOwner = saved;
		}
		BufFileWrite(q->file, &ref, sizeof(ref));
	}
	q->n++;
	MemoryContextSwitchTo(old);
}

static void
drop_updates(SiftUpdateQueue **head)
{
	SiftUpdateQueue *q = *head;

	*head = q->next;
	if (q->file)
		BufFileClose(q->file);
	pfree(q);
}

static bool
take_update(SiftUpdateQueue **head, uint64 tid, SiftUpdateRef *ref, SiftStageBy *by)
{
	SiftUpdateQueue *q = *head;

	sift_phase_visit(sift_resource_id(col_stage_update, take_update_visits, count));
	if (!q)
		return false;
	*ref = q->rows[q->pos % lengthof(q->rows)];
	if (tid && ref->tid != tid)
		return false;
	*by = q->by;
	if (++q->pos == q->n)
		drop_updates(head);
	else if (q->pos % lengthof(q->rows) == 0)
	{
		if (q->pos == lengthof(q->rows) && BufFileSeek(q->file, 0, 0, SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind staged updates: %m")));
		BufFileReadExact(q->file, q->rows, Min(q->n - q->pos, lengthof(q->rows)) * sizeof(*ref));
	}
	return true;
}

bool
sift_stage_take_update(SiftTxnStage *st, uint64 tid, SiftUpdateRef *ref, SiftStageBy *by)
{
	return take_update(&st->updates, tid, ref, by);
}

void
sift_stage_drain_updates(Relation rel, SiftTxnStage *st)
{
	SiftUpdateRef ref;
	SiftStageBy by;
	SiftUpdateQueue *queue = st->updates;

	sift_phase_visit(sift_resource_id(col_stage_update, drain_updates_visits, count));
	st->updates = NULL;
	while (take_update(&queue, 0, &ref, &by))
		sift_stage_add(rel, st, ref.key, ref.tid, by, NULL, NULL);
}

void
sift_stage_updates_end_sub(SiftTxnStage *st, SubTransactionId sub, SubTransactionId parent)
{
	sift_phase_visit(sift_resource_id(col_stage_update, updates_end_sub_visits, count));
	while (st->updates && st->updates->by.sub == sub && parent == InvalidSubTransactionId)
		drop_updates(&st->updates);
	for (SiftUpdateQueue *q = st->updates; q && q->by.sub == sub; q = q->next)
		q->by.sub = parent;
}
