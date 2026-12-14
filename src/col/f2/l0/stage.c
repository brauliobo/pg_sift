/*
 * col/l0_stage.c - primitive 1: the transaction's partition-routed columnar stage (col/l0_stage.h).
 */
#include "core/host.h"

#include "access/relation.h"
#include "access/xact.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/lmgr.h"
#include "storage/predicate.h"
#include "utils/hsearch.h"
#include "utils/relfilenumbermap.h"
#include "utils/snapmgr.h"

#include "col/f2/compact/compact.h"
#include "col/f2/batch.h"
#include "col/f2/del/delete.h"
#include "col/f2/store/store.h"
#include "col/f2/uniq/shm.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/f2.h"
#include "col/f2/l0/href.h"
#include "col/f2/l0/stage_int.h"
#include "col/f2/part/vis.h"
#include "core/dispatch.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"

/* A range of addresses this short is looked for by each address in the table, a longer one by a walk of the rows */
#define SIFT_STG_POINT_PROBES	16

/* A transaction with more stages than this finds them by file in a hash table */
#define SIFT_STG_HTAB_MIN		16

typedef struct StageSlot
{
	RelFileLocator locator;
	SiftTxnStage *st;
} StageSlot;

static List *stages = NIL;
static HTAB *stage_htab = NULL;
static uint64 stages_mem = 0;	/* the rows and the host bytes of every stage */
static SiftSpoolPool update_pool;
static bool callbacks_registered = false;
static uint64 stage_epoch = 0;

void
sift_stage_define_gucs(void)
{
	DefineCustomIntVariable("sift.dead_rewrite_pct",
							"The share of dead rows (percent) at which a part is rewritten without them.",
							NULL, &sift_dead_rewrite_pct, 10, 1, 100, PGC_SUSET, 0, NULL, NULL, NULL);
}

int
sift_stage_addr_cmp(const void *a, const void *b)
{
	uint64		x = *(const uint64 *) a,
				y = *(const uint64 *) b;

	return x < y ? -1 : x > y;
}

static SiftTxnStage *stage_of(Relation rel);

/* ---- the deletes in memory: found by address, and written as they pass half of work_mem ---- */

static uint32
del_flush_cap(void)
{
	const Size bytes = 2 * sizeof(SiftStageDel);

	return Min(Max(((uint64) work_mem * 1024) / bytes, 4096), MaxAllocSize / bytes);
}

/* The rows of the stage go to the partitions, and the keys of a UNIQUE index that the registry held for them with them: they are in the manifest now, and a stage that flushes at each full buffer must not fill the registry */
static bool
is_dropped(SiftRowBuf *rb, int r, void *arg)
{
	return bms_is_member(r, (const Bitmapset *) arg);
}

/* The rows drop_row marked go from their buffers in one pass, before anything reads a buffer as a whole */
static void
stage_compact(SiftTxnStage *st)
{
	if (st->ndropped == 0)
		return;
	for (int i = 0; i < st->nparts; i++)
	{
		SiftStagePart *p = &st->parts[i];

		if (p->ndropped == 0)
			continue;
		(void) sift_rowbuf_drop_if(p->rb, is_dropped, p->dropped);
		bms_free(p->dropped);
		p->dropped = NULL;
		p->ndropped = 0;
		sift_stage_part_changed(st, p);
	}
	st->ndropped = 0;
	sift_stage_tid_invalidate(st);
}

static void
host_mem_set(SiftTxnStage *st, uint64 bytes)
{
	stages_mem += bytes - st->host_mem;
	st->host_mem = bytes;
}

/* The rows reach the readers of the index here, not at their insert: a serializable reader that locked the index since then did not see them */
static void
flush_stage_rows(Relation rel, SiftTxnStage *st, bool at_end)
{
	if (st->total_rows > 0)
		CheckForSerializableConflictIn(rel, NULL, InvalidBlockNumber);
	stage_compact(st);
	sift_stage_flush_rows(rel, st, at_end);
	host_mem_set(st, 0);
	sift_uniq_shm_release(&rel->rd_locator);
}

/* The rows first, then the deletes of what is staged: each delete keeps the xid of the (sub)transaction that made it, so that a rollback to its savepoint hides it by the status of that xid */
static void
flush_rows_and_deletes(Relation rel, SiftTxnStage *st, bool at_end, bool drain)
{
	int			npages;
	BlockNumber *pages = sift_stage_del_pages(st, &npages);

	if (drain)
		sift_stage_drain_updates(rel, st);
	flush_stage_rows(rel, st, at_end);
	sift_stage_flush_deletes(rel, st, at_end);
	sift_stage_conflict_in(rel, pages, npages);
}

static void
flush_deletes_chunk(SiftTxnStage *st)
{
	Relation	rel = relation_open(st->relid, RowExclusiveLock);

	flush_rows_and_deletes(rel, st, false, false);
	relation_close(rel, NoLock);
}

static void
free_stage(SiftTxnStage *st)
{
	sift_stage_drain_updates(NULL, st);
	if (st->host_stage != NULL)
		st->host_event(NULL, st, SIFT_STAGE_FREE, 0, 0);
	host_mem_set(st, 0);
	sift_cdi_cache_free(st);
	sift_stage_reset_parts(st);
	st->ndels = 0;
	st->dels_disordered = false;
}

static void
drop_stage(SiftTxnStage *st)
{
	free_stage(st);
	stages = list_delete_ptr(stages, st);
	if (stage_htab != NULL)
		hash_search(stage_htab, &st->locator, HASH_REMOVE, NULL);
	MemoryContextDelete(st->cx);
	stage_epoch++;
}

uint64
sift_stage_epoch(void)
{
	return stage_epoch;
}

/* The rows of a stage are the rows of a file: a relation that has another file now (TRUNCATE) has none of them, and one a swap of storage gave the file to (pg_repack) has them all */
static SiftTxnStage *
stage_find(const RelFileLocator *locator)
{
	StageSlot  *slot;

	if (stage_htab != NULL)
		return (slot = hash_search(stage_htab, locator, HASH_FIND, NULL)) != NULL ? slot->st : NULL;
	foreach_ptr(SiftTxnStage, st, stages)
		if (RelFileLocatorEquals(st->locator, *locator))
			return st;
	return NULL;
}

static SiftTxnStage *
stage_of(Relation rel)
{
	SiftTxnStage *st = stage_find(&rel->rd_locator);

	if (st != NULL)
		st->relid = RelationGetRelid(rel);
	return st;
}

static Relation
rel_with_file(Oid relid, const RelFileLocator *locator)
{
	Relation	rel = try_relation_open(relid, RowExclusiveLock);

	if (rel == NULL || RelFileLocatorEquals(*locator, rel->rd_locator))
		return rel;
	relation_close(rel, RowExclusiveLock);
	return NULL;
}

/* The relation that holds the file of the stage, locked: the one that staged last, else the one the catalog gives the file to now; NULL when none holds it (a TRUNCATE or a drop) */
static Relation
stage_rel_open(SiftTxnStage *st)
{
	Relation	rel = rel_with_file(st->relid, &st->locator);

	if (rel != NULL)
		return rel;
	st->relid = RelidByRelfilenumber(st->locator.spcOid, st->locator.relNumber);
	return rel_with_file(st->relid, &st->locator);
}

void
sift_stage_discard(Relation rel)
{
	SiftTxnStage *st = stage_find(&rel->rd_locator);

	if (st != NULL)
		drop_stage(st);
}

/* The stage joins the hash table, which is made with every stage when the transaction has more than SIFT_STG_HTAB_MIN */
static void
stage_index(SiftTxnStage *st)
{
	HASHCTL		ctl = {.keysize = sizeof(RelFileLocator),.entrysize = sizeof(StageSlot),.hcxt = TopTransactionContext};

	if (stage_htab == NULL && list_length(stages) > SIFT_STG_HTAB_MIN)
	{
		stage_htab = hash_create("sift stages", 4 * SIFT_STG_HTAB_MIN, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		foreach_ptr(SiftTxnStage, each, stages)
			((StageSlot *) hash_search(stage_htab, &each->locator, HASH_ENTER, NULL))->st = each;
	}
	else if (stage_htab != NULL)
		((StageSlot *) hash_search(stage_htab, &st->locator, HASH_ENTER, NULL))->st = st;
}

/* The stage holds rows, deletes or records of its host to write */
static bool
stage_holds(const SiftTxnStage *st)
{
	return st->updates != NULL || st->ndels > 0 || st->host_pending > 0 || st->total_rows > 0;
}

static void
stage_xact(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE)
	{
		ListCell   *lc;

		PushActiveSnapshot(GetTransactionSnapshot());
		foreach(lc, stages)
		{
			SiftTxnStage *st = lfirst(lc);
			Relation	rel = stage_holds(st) ? stage_rel_open(st) : NULL;

			if (rel != NULL && !sift_quarantine_skips(rel, SIFT_SKIP_WRITE))
				flush_rows_and_deletes(rel, st, true, true);
			else
				sift_stage_drain_updates(NULL, st);
			if (rel != NULL)
				relation_close(rel, NoLock);
		}
		PopActiveSnapshot();
	}
	else if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT)
	{
		if (event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_ABORT)
		{
			foreach_ptr(SiftTxnStage, st, stages)
			{
				for (int i = 0; i < st->nparts; i++)
					if (sift_rowbuf_has_wide(st->parts[i].rb, InvalidSubTransactionId))
					{
						sift_fsm_note_orphans(&st->locator);
						break;
					}
			}
		}
		stages = NIL;
		stage_htab = NULL;
		stages_mem = 0;
		update_pool = (SiftSpoolPool) {0};
		stage_epoch++;
	}
}

#ifdef SIFT_TESTING
uint64		sift_stage_sub_scans = 0;
#endif

/* The rows and the deletes of the subtransaction that ended go (an abort) or are its parent's (a commit) */
static void
end_sub(SiftTxnStage *st, bool commit, SubTransactionId mySubid, SubTransactionId parentSubid)
{
	const SubTransactionId parent = commit ? parentSubid : InvalidSubTransactionId;

#ifdef SIFT_TESTING
	sift_stage_sub_scans++;
#endif
	stage_compact(st);
	for (int i = 0; i < st->nparts; i++)
	{
		SiftStagePart *p = &st->parts[i];

		if (!commit && sift_rowbuf_has_wide(p->rb, mySubid))
			sift_fsm_note_orphans(&st->locator);
		if (sift_rowbuf_drop_sub(p->rb, mySubid, parent, !p->sub_disordered) > 0)
		{
			sift_stage_part_changed(st, p);
			sift_stage_tid_invalidate(st);
		}
	}
	sift_stage_updates_end_sub(st, mySubid, parent);
	sift_stage_del_end_sub(st, mySubid, parent);
	st->sub_max = parentSubid;
}

/* A subtransaction that ends after the last row or delete of a stage was staged has none of them (a PL/pgSQL block with an EXCEPTION clause that stages nothing reads none) */
static void
stage_subxact(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg)
{
	if (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB)
		return;
	foreach_ptr(SiftTxnStage, st, stages)
	{
		if (st->sub_max >= mySubid)
			end_sub(st, event == SUBXACT_EVENT_COMMIT_SUB, mySubid, parentSubid);
		sift_cdi_cache_staged_changed(st);
		if (event == SUBXACT_EVENT_ABORT_SUB)
			sift_cdi_cache_sub_aborted(st);
		if (st->host_stage != NULL)
			st->host_event(NULL, st, event == SUBXACT_EVENT_COMMIT_SUB ? SIFT_STAGE_SUB_COMMIT : SIFT_STAGE_SUB_ABORT, mySubid, parentSubid);
	}
}

static bool
same_bytes(const void *a, const void *b, size_t n)
{
	if (n == 0 || a == b)
		return true;
	return a != NULL && b != NULL && memcmp(a, b, n) == 0;
}

void
sift_part_spec_stamp(SiftPartSpec *spec)
{
	static uint64 last_gen = 0;

	spec->gen = ++last_gen;
}

static bool
same_spec(const SiftPartSpec *a, const SiftPartSpec *b)
{
	return a->ncols == b->ncols && a->nsort == b->nsort && a->ncol_ids == b->ncol_ids &&
		a->defaults_len == b->defaults_len && a->defaults_stamp == b->defaults_stamp &&
		a->time_col == b->time_col && memcmp(a->time_cols, b->time_cols, sizeof(a->time_cols)) == 0 &&
		same_bytes(a->kinds, b->kinds, (size_t) a->ncols * sizeof(SiftCellKind)) &&
		same_bytes(a->sort_cols, b->sort_cols, (size_t) a->nsort * sizeof(uint16)) &&
		same_bytes(a->sort_flags, b->sort_flags, (size_t) a->nsort) &&
		same_bytes(a->hints, b->hints, (size_t) a->ncols) &&
		same_bytes(a->scales, b->scales, (size_t) a->ncols) &&
		same_bytes(a->key_leaf, b->key_leaf, (size_t) a->ncols * sizeof(bool)) &&
		same_bytes(a->map_key, b->map_key, (size_t) a->ncols * sizeof(bool)) &&
		same_bytes(a->parent, b->parent, (size_t) a->ncols * sizeof(int16)) &&
		same_bytes(a->col_ids, b->col_ids, (size_t) a->ncol_ids * sizeof(SiftPartColIdentity)) &&
		same_bytes(a->defaults, b->defaults, (size_t) a->defaults_len);
}

/* A schema or key_order change after the stage was made flushes staged rows under the old spec and recreates the stage cleanly */
SiftTxnStage *
sift_stage_get(Relation rel, const SiftPartSpec *spec)
{
	MemoryContext old,
				cx;
	SiftTxnStage *st = stage_of(rel);

	if (st != NULL && spec->gen != 0 && st->spec.gen == spec->gen)
		return st;
	if (st != NULL && same_spec(&st->spec, spec))
	{
		st->spec.gen = spec->gen;
		return st;
	}
	if (st != NULL)
	{
		flush_rows_and_deletes(rel, st, false, true);
		drop_stage(st);
	}
	sift_xact_touch();
	if (!callbacks_registered)
	{
		sift_xact_callback(stage_xact, NULL);
		sift_subxact_callback(stage_subxact, NULL);
		callbacks_registered = true;
	}
	cx = sift_mem_allocset_create(TopTransactionContext, "sift stage");
	old = MemoryContextSwitchTo(cx);
	st = palloc0(sizeof(SiftTxnStage));
	st->cx = cx;
	st->relid = RelationGetRelid(rel);
	st->locator = rel->rd_locator;
	st->row_source = sift_stage_row_source(rel);
	st->spec = sift_part_spec_clone_options(spec, cx);
	st->spec.kinds = spec->ncols > 0 ? memcpy(palloc(spec->ncols * sizeof(SiftCellKind)), spec->kinds, spec->ncols * sizeof(SiftCellKind)) : NULL;
	st->spec.sort_cols = spec->nsort > 0 ? memcpy(palloc(spec->nsort * sizeof(uint16)), spec->sort_cols, spec->nsort * sizeof(uint16)) : palloc0(sizeof(uint16));
	st->spec.hints = spec->hints ? memcpy(palloc(spec->ncols), spec->hints, spec->ncols) : NULL;
	st->spec.scales = spec->scales ? memcpy(palloc(spec->ncols), spec->scales, spec->ncols) : NULL;
	st->spec.key_leaf = spec->key_leaf ? memcpy(palloc(spec->ncols), spec->key_leaf, spec->ncols) : NULL;
	st->spec.parent = spec->parent ? memcpy(palloc(spec->ncols * sizeof(int16)), spec->parent, spec->ncols * sizeof(int16)) : NULL;
	sift_route_stats.stages++;
	st->tid_min = UINT64_MAX;
	MemoryContextSwitchTo(TopTransactionContext);
	stages = lappend(stages, st);
	stage_index(st);
	stage_epoch++;
	MemoryContextSwitchTo(old);
	return st;
}

void
sift_stage_part_changed(SiftTxnStage *st, SiftStagePart *p)
{
	uint32		live = (uint32) p->rb->n - p->ndropped;

	st->mem_bytes += p->rb->mem_bytes - p->mem_seen;
	stages_mem += p->rb->mem_bytes - p->mem_seen;
	st->total_rows += (uint64) live - p->rows_seen;
	p->mem_seen = p->rb->mem_bytes;
	p->rows_seen = live;
}

void
sift_stage_reset_parts(SiftTxnStage *st)
{
	for (int i = 0; i < st->nparts; i++)
	{
		sift_rowbuf_free(st->parts[i].rb);
		bms_free(st->parts[i].dropped);
	}
	sift_mem_release_os(st->mem_bytes);
	stages_mem -= st->mem_bytes;
	st->nparts = 0;
	st->mem_bytes = 0;
	st->total_rows = 0;
	st->ndropped = 0;
	st->tid_min = UINT64_MAX;
	st->tid_max = 0;
	if (st->part_htab != NULL)
		memset(st->part_htab, 0, (st->part_htab_mask + 1) * sizeof(uint32));
	sift_stage_tid_invalidate(st);
}

/* ---- the rows in memory by address ---- */

static uint32
tid_home(const SiftTxnStage *st, uint64 tid)
{
	return (uint32) (sift_fmix64(tid) & st->tid_htab_mask);
}

/* An empty table for live rows, at most half full: the slots are all ones, which is an empty slot */
static void
tid_htab_alloc(SiftTxnStage *st, uint32 live)
{
	uint32		cap = pg_nextpower2_32(Max(2 * live, 64));

	if (st->tid_htab != NULL)
		pfree(st->tid_htab);
	st->tid_htab = MemoryContextAlloc(st->cx, cap * sizeof(SiftStageTidSlot));
	memset(st->tid_htab, 0xFF, cap * sizeof(SiftStageTidSlot));
	st->tid_htab_mask = cap - 1;
	st->tid_htab_used = 0;
	st->tid_htab_live = 0;
}

static void
tid_htab_put(SiftTxnStage *st, uint64 tid, uint32 part_idx, uint32 row_idx)
{
	uint32		h = tid_home(st, tid);

	while (st->tid_htab[h].part_idx < SIFT_STG_TID_TOMB)
		h = (h + 1) & st->tid_htab_mask;
	st->tid_htab_used += st->tid_htab[h].part_idx == SIFT_STG_TID_EMPTY;
	st->tid_htab[h] = (SiftStageTidSlot) {.tid = tid,.part_idx = part_idx,.row_idx = row_idx};
	st->tid_htab_live++;
}

static void
tid_htab_build(SiftTxnStage *st)
{
	tid_htab_alloc(st, (uint32) st->total_rows);
	for (int i = 0; i < st->nparts; i++)
		for (int r = 0; r < st->parts[i].rb->n; r++)
			if (!bms_is_member(r, st->parts[i].dropped))
				tid_htab_put(st, st->parts[i].rb->tid[r], i, r);
	st->tid_htab_valid = true;
}

static void
tid_htab_ensure(SiftTxnStage *st)
{
	if (!st->tid_htab_valid)
		tid_htab_build(st);
}

void
sift_stage_tid_invalidate(SiftTxnStage *st)
{
	st->tid_htab_valid = false;
}

static void
tid_htab_add(SiftTxnStage *st, uint64 tid, uint32 part_idx, uint32 row_idx)
{
	if ((uint64) (st->tid_htab_used + 1) * 10 > (uint64) (st->tid_htab_mask + 1) * 6)
		tid_htab_build(st);
	else
		tid_htab_put(st, tid, part_idx, row_idx);
}

/* The slot of the row of the buffer at the place (the table is valid, the row is staged) */
static SiftStageTidSlot *
tid_htab_find(SiftTxnStage *st, uint64 tid, uint32 part_idx, uint32 row_idx)
{
	for (uint32 h = tid_home(st, tid);; h = (h + 1) & st->tid_htab_mask)
	{
		SiftStageTidSlot *s = &st->tid_htab[h];

		if (s->part_idx == SIFT_STG_TID_EMPTY)
			return NULL;
		if (s->tid == tid && s->part_idx == part_idx && s->row_idx == row_idx)
			return s;
	}
}

static bool
tid_htab_has(const SiftTxnStage *st, uint64 tid)
{
	for (uint32 h = tid_home(st, tid); st->tid_htab[h].part_idx != SIFT_STG_TID_EMPTY; h = (h + 1) & st->tid_htab_mask)
		if (st->tid_htab[h].tid == tid && st->tid_htab[h].part_idx < SIFT_STG_TID_TOMB)
			return true;
	return false;
}

void
sift_stage_row_added(SiftTxnStage *st, SiftStagePart *p, uint64 tid)
{
	int			row = p->rb->n - 1;

	p->sub_disordered |= row > 0 && p->rb->subxid[row] < p->rb->subxid[row - 1];
	sift_stage_part_changed(st, p);
	st->tid_min = Min(st->tid_min, tid);
	st->tid_max = Max(st->tid_max, tid);
	p->tid_min = Min(p->tid_min, tid);
	p->tid_max = Max(p->tid_max, tid);
	if (st->tid_htab_valid)
		tid_htab_add(st, tid, (uint32) (p - st->parts), (uint32) (p->rb->n - 1));
}

uint64
sift_stage_bulk_budget(void)
{
	return Max((uint64) work_mem * 1024, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4));
}

/*
 * The stage of the transaction, keep aside, that holds the most memory and anything to write is written; one of a file its relation no longer has, or of a relation the quarantine keeps from writes, goes,
 * as it would at the commit
 */
static void
flush_largest(const SiftTxnStage *keep)
{
	SiftTxnStage *big = NULL;
	Relation	rel;

	foreach_ptr(SiftTxnStage, st, stages)
		if (st != keep && stage_holds(st) && (big == NULL || st->mem_bytes + st->host_mem > big->mem_bytes + big->host_mem))
			big = st;
	if (big == NULL)
		return;
	rel = stage_rel_open(big);
	if (rel != NULL && !sift_quarantine_skips(rel, SIFT_SKIP_WRITE))
		flush_stage_rows(rel, big, false);
	else
		drop_stage(big);
	if (rel != NULL)
		relation_close(rel, NoLock);
}

/* The stages of the transaction (partitions of a table, their indexes) hold twice the budget of a bulk insert at most: the largest are written down to half, while a write frees memory */
static void
bound_stages(const SiftTxnStage *keep)
{
	uint64		budget = 2 * sift_stage_bulk_budget();

	if (stages_mem < budget)
		return;
	for (uint64 before = UINT64_MAX; stages_mem > budget / 2 && stages_mem < before;)
	{
		before = stages_mem;
		flush_largest(keep);
	}
}

void
sift_stage_host_staged(SiftTxnStage *st, uint64 bytes)
{
	host_mem_set(st, bytes);
	bound_stages(st);
}

void
sift_stage_host_dropped(SiftTxnStage *st, uint64 bytes)
{
	host_mem_set(st, bytes);
}

/* A transaction of an index over a heap whose rows alone fill work_mem loads rows, it does not trickle them in: its stage writes them as parts, as the stage of a bulk insert does */
static void
bulk_when_loading(Relation rel, SiftTxnStage *st)
{
	if (st->bulk_rows == 0 && st->mem_bytes >= (uint64) work_mem * 1024 && sift_f2_store_open(rel)->host->host_kind == SIFT_F2_HOST_INDEX)
		sift_stage_set_bulk(st, sift_batch_flush_rows(sift_stage_bulk_budget(), st->mem_bytes / st->total_rows), sift_stage_bulk_budget());
}

static void
stage_row(Relation rel, SiftTxnStage *st, SiftStagePart *p, const uint8 *key, uint64 tid, uint32 xmin, uint32 cmin, SubTransactionId sub, const SiftCell *cells, const SiftCell *const *elem, const SiftL0Bounds *row_bounds)
{
	MemoryContext old = MemoryContextSwitchTo(p->rb->cx);

	if (st->row_source == SIFT_STAGE_HEAP_REFS && p->rb->ncols == 0)
		p->l0_bounds = sift_l0_bounds_widen(p->rb->n > 0, &p->l0_bounds, row_bounds);
	else
	{
		SiftL0Bounds rb = sift_l0_bounds_from_cells(&st->spec, key, cells);

		p->l0_bounds = sift_l0_bounds_widen(p->rb->n > 0, &p->l0_bounds, &rb);
	}
	sift_rowbuf_add(p->rb, tid, xmin, cmin, sub, key, cells, elem);
	MemoryContextSwitchTo(old);
	st->sub_max = Max(st->sub_max, sub);
	sift_stage_row_added(st, p, tid);
	bulk_when_loading(rel, st);
	if (st->bulk_rows > 0)
	{
		stage_compact(st);
		sift_stage_bulk_check(rel, st, p);
	}
	else if (sift_stage_mem(st) >= (uint64) work_mem * 1024)
		flush_stage_rows(rel, st, false);
	bound_stages(NULL);
}

void
sift_stage_add(Relation rel, SiftTxnStage *st, const uint8 *key, uint64 tid, SiftStageBy by, const SiftCell *cells, const SiftCell *const *elem)
{
	SiftStagePart *p;

	if (by.provisional && st->row_source == SIFT_STAGE_HEAP_REFS)
	{
		update_pool.budget = (Size) work_mem * 1024 / 4;
		sift_stage_queue_update(st, &update_pool, tid, by);
		return;
	}
	p = sift_stage_part_get(rel, st, key);

	stage_row(rel, st, p, key, tid, by.xid, by.cid, by.sub, cells, elem, by.row_bounds);
}

void
sift_stage_add_batch(Relation rel, SiftTxnStage *st, int n, const uint8 (*keys)[SIFT_BOUND_BYTES], const uint64 *tids, SiftStageBy by, const SiftCell *cells,
						const SiftCell *const *elem)
{
	for (int i = 0; i < n; i++)
	{
		SiftStagePart *p = sift_stage_part_get(rel, st, keys[i]);

		stage_row(rel, st, p, keys[i], tids[i], by.xid, by.cid, by.sub, cells + (size_t) i * st->spec.ncols,
			  elem != NULL ? elem + (size_t) i * st->spec.ncols : NULL, NULL);
	}
}

void
sift_stage_set_bulk(SiftTxnStage *st, uint32 flush_rows, uint64 budget_bytes)
{
	st->bulk_rows = flush_rows;
	st->bulk_budget = budget_bytes;
}

static void
add_delete(SiftTxnStage *st, const uint8 *key, uint64 tid, uint64 succ_tid, SiftStageBy by, bool is_update)
{
	MemoryContext old = MemoryContextSwitchTo(st->cx);

	if (st->ndels == st->capdels)
	{
		st->capdels = Max(64, st->capdels * 2);
		st->dels = st->dels ? repalloc(st->dels, st->capdels * sizeof(SiftStageDel)) : palloc(st->capdels * sizeof(SiftStageDel));
	}
	MemoryContextSwitchTo(old);
	st->dels_disordered |= st->ndels > 0 && by.sub < st->dels[st->ndels - 1].subxid;
	st->dels[st->ndels] = (SiftStageDel) {.tid = tid,.succ_tid = succ_tid,.xmax = by.xid,.cmax = by.cid,.subxid = by.sub,.is_update = is_update};
	st->sub_max = Max(st->sub_max, st->dels[st->ndels].subxid);
	memcpy(st->dels[st->ndels++].key, key, SIFT_BOUND_BYTES);
	if (st->del_htab == NULL || (uint32) st->ndels * 4 > st->del_htab_cap * 3)
		sift_stage_del_index_reset(st);
	else
		sift_stage_del_index_add(st, st->ndels - 1);
	if ((uint32) st->ndels >= del_flush_cap())
		flush_deletes_chunk(st);
}

void
sift_stage_delete(SiftTxnStage *st, const uint8 *key, uint64 tid, SiftStageBy by)
{
	add_delete(st, key, tid, 0, by, false);
}

void
sift_stage_delete_update(SiftTxnStage *st, const uint8 *key, uint64 old_tid, uint64 new_tid, SiftStageBy by)
{
	add_delete(st, key, old_tid, new_tid, by, true);
}

void
sift_stage_delete_spec_abort(SiftTxnStage *st, const uint8 *key, uint64 tid)
{
	add_delete(st, key, tid, 0, sift_stage_by(FrozenTransactionId, InvalidCommandId), false);
}

/* The row at the place goes (the table is valid): the table follows the rows the buffer moves; a buffer that keeps its order marks the row, and loses it at stage_compact */
static void
stage_part_drop_row(SiftTxnStage *st, uint32 part_idx, uint32 row_idx)
{
	SiftStagePart *p = &st->parts[part_idx];
	SiftRowBuf *rb = p->rb;
	uint32		last = rb->n - 1;
	uint64		moved = rb->tid[last];

	Assert(!sift_rowbuf_drops_move_last(rb) || p->ndropped == 0 || !bms_is_member((int) last, p->dropped));
	tid_htab_find(st, rb->tid[row_idx], part_idx, row_idx)->part_idx = SIFT_STG_TID_TOMB;
	st->tid_htab_live--;
	if (!sift_rowbuf_drops_move_last(rb) || (!p->sub_disordered && rb->subxid[row_idx] != rb->subxid[last]))
		sift_stage_part_mark_dropped(st, p, row_idx);
	else
	{
		sift_rowbuf_drop_at(rb, row_idx);
		if (row_idx != last)
			tid_htab_find(st, moved, part_idx, last)->row_idx = row_idx;
	}
	if (sift_rowbuf_drops_move_last(rb))
		sift_stage_part_trim_tail(st, p);
	sift_stage_part_changed(st, p);
}

/* The first buffer that holds a row at the address and the last row of it there, or false */
static bool
tid_last_row(const SiftTxnStage *st, uint64 tid, uint32 *part_idx, uint32 *row_idx)
{
	bool		found = false;

	for (uint32 h = tid_home(st, tid); st->tid_htab[h].part_idx != SIFT_STG_TID_EMPTY; h = (h + 1) & st->tid_htab_mask)
	{
		const SiftStageTidSlot *s = &st->tid_htab[h];

		if (s->tid != tid || s->part_idx >= SIFT_STG_TID_TOMB)
			continue;
		if (!found || s->part_idx < *part_idx || (s->part_idx == *part_idx && s->row_idx > *row_idx))
		{
			*part_idx = s->part_idx;
			*row_idx = s->row_idx;
			found = true;
		}
	}
	return found;
}

bool
sift_stage_cancel_tid(SiftTxnStage *st, uint64 tid)
{
	uint32		part_idx,
				row_idx;
	uint32		first;

	if (st->total_rows == 0 || tid < st->tid_min || tid > st->tid_max)
		return false;
	tid_htab_ensure(st);
	if (!tid_last_row(st, tid, &first, &row_idx))
		return false;
	do
		stage_part_drop_row(st, first, row_idx);
	while (tid_last_row(st, tid, &part_idx, &row_idx) && part_idx == first);
	return true;
}

bool
sift_stage_cancel_insert(SiftTxnStage *st, uint64 tid)
{
	return sift_stage_cancel_tid(st, tid);
}

bool
sift_stage_find_insert(Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin)
{
	SiftTxnStage *st = stage_of(rel);
	uint32		part_idx,
				row_idx;

	if (st == NULL || st->total_rows == 0 || tid < st->tid_min || tid > st->tid_max)
		return false;
	tid_htab_ensure(st);
	if (!tid_last_row(st, tid, &part_idx, &row_idx))
		return false;
	*xmin = st->parts[part_idx].rb->xmin[row_idx];
	*cmin = st->parts[part_idx].rb->cmin[row_idx];
	return true;
}

static bool
part_holds_in(const SiftStagePart *p, uint64 lo, uint64 hi)
{
	if (p->rb->n == 0 || hi < p->tid_min || lo > p->tid_max)
		return false;
	for (int r = 0; r < p->rb->n; r++)
		if (p->rb->tid[r] >= lo && p->rb->tid[r] <= hi && !bms_is_member(r, p->dropped))
			return true;
	return false;
}

bool
sift_stage_holds_in(Relation rel, uint64 lo, uint64 hi)
{
	SiftTxnStage *st = stage_of(rel);

	if (st == NULL)
		return false;
	if (st->updates != NULL)
		return true;
	if (st->host_pending > 0 && (st->host_holds_in == NULL || st->host_holds_in(st->host_stage, lo, hi)))
		return true;
	if (st->total_rows == 0 || lo > hi || hi < st->tid_min || lo > st->tid_max)
		return false;
	if (hi - lo > SIFT_STG_POINT_PROBES)
	{
		for (int i = 0; i < st->nparts; i++)
			if (part_holds_in(&st->parts[i], lo, hi))
				return true;
		return false;
	}
	tid_htab_ensure(st);
	for (uint64 tid = lo;; tid++)
	{
		if (tid_htab_has(st, tid))
			return true;
		if (tid == hi)
			return false;
	}
}

void
sift_stage_rows_among(Relation rel, const uint64 *tids, int n, bool *held)
{
	SiftTxnStage *st = stage_of(rel);

	if (st == NULL || n == 0 || st->total_rows == 0)
		return;
	for (int i = 0; i < n; i++)
		if ((tids[i] & PG_UINT16_MAX) == PG_UINT16_MAX)
		{
			uint64		lo = tids[i] & ~UINT64CONST(0xFFFF);

			if (st->tid_min <= tids[i] && st->tid_max >= lo)
				for (int j = 0; j < st->nparts; j++)
					if (part_holds_in(&st->parts[j], lo, tids[i]))
					{
						held[i] = true;
						break;
					}
		}
		else
		{
			tid_htab_ensure(st);
			if (tid_htab_has(st, tids[i]))
				held[i] = true;
		}
}

const SiftTxnStage *
sift_stage_peek(Relation rel)
{
	return stage_of(rel);
}

void
sift_stage_flush_host_pending(Relation rel)
{
	const SiftTxnStage *st = stage_of(rel);

	if (st != NULL && st->host_pending > 0)
		sift_stage_flush(rel);
}

void
sift_stage_stream_dead(Relation rel, Snapshot snap, void (*emit) (void *, uint64 *, int), void *arg)
{
	sift_stage_del_stream(stage_of(rel), snap, emit, arg);
}

uint64 *
sift_stage_dead(Relation rel, Snapshot snap, int *n)
{
	const SiftTxnStage *st = stage_of(rel);
	uint64	   *dead = NULL;

	*n = 0;
	if (st == NULL || st->ndels == 0)
		return NULL;
	dead = palloc(st->ndels * sizeof(uint64));
	for (int i = 0; i < st->ndels; i++)
		if (sift_vis_deleted(st->dels[i].xmax, st->dels[i].cmax, snap))
			dead[(*n)++] = st->dels[i].tid;
	qsort(dead, *n, sizeof(uint64), sift_stage_addr_cmp);
	return dead;
}

void
sift_stage_flush(Relation rel)
{
	SiftTxnStage *st = stage_of(rel);

	if (st != NULL)
	{
		sift_stage_drain_updates(rel, st);
		flush_stage_rows(rel, st, false);
	}
}

void
sift_stage_flush_with_deletes(Relation rel)
{
	SiftTxnStage *st = stage_of(rel);

	if (st != NULL)
		flush_rows_and_deletes(rel, st, false, true);
}

void
sift_stage_flush_all(void)
{
	foreach_ptr(SiftTxnStage, st, stages)
	{
		Relation	rel = stage_rel_open(st);

		if (rel == NULL)
			continue;
		flush_rows_and_deletes(rel, st, false, true);
		relation_close(rel, NoLock);
	}
}

uint64
sift_stage_rows(Relation rel)
{
	const SiftTxnStage *st = stage_of(rel);

	return st != NULL ? st->total_rows : 0;
}

bool
sift_stage_has_pending(Relation rel)
{
	const SiftTxnStage *st = stage_of(rel);

	return st != NULL && stage_holds(st);
}
