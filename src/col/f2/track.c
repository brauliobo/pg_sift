/*
 * col/f2/track.c - track_changes of an index of format major 2: the one AFTER UPDATE OR DELETE row trigger of its table (sift.col_track_old_rows, made by col/track_hear.c) hands
 * each version a statement ended to sift_f2_track_trigger at the address its index entry has. The delete is staged with the rows of the transaction (col/l0_stage.h) and written for
 * its partition at the commit (col/delete.h): pending deletes below SIFT_BULK_DEL_MIN rows, deletion vectors above. A version a statement ended without ending its entry (an UPDATE a
 * HOT chain took in, a row that is not in a partial index) is not staged.
 *
 * What a command needs of the index (its lock, its stage, where its key columns are in the heap tuple) is made once for the command, not for each row; the key of a row is read from the
 * key_order columns of the old tuple alone, unless the index has a predicate or an expression for a key.
 */
#include "postgres.h"

#include "access/heapam.h"
#include "access/table.h"
#include "access/transam.h"
#include "access/htup_details.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "commands/trigger.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"
#include "storage/sinval.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/timestamp.h"

#include "col/f2/meta.h"
#include "col/f2/f2.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/journal.h"
#include "col/f2/scope/int.h"
#include "col/track_hear.h"
#include "col/f2/l0/stage.h"
#include "col/f2/vacuum/run.h"
#include "core/maint/options.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/catmemo.h"
#include "core/errctx.h"
#include "core/dispatch.h"
#include "core/memtrack.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"
#include "core/sift.h"
#include "core/visibility/visibility.h"
#include "core/wal_conflict.h"

/* An index a version ended is staged for, with what its key is read by: the index the trigger is of, or the copy a REINDEX CONCURRENTLY builds of it, whose options it resolved again */
typedef struct TrackTarget
{
	Oid			index;
	SiftTxnStage *stage;
	SiftCell   *cells;			/* the key leaves of the current row */
	bool		direct;			/* the key is in the key_order columns of the heap tuple: no predicate, no expression */
	bool		plain;			/* every column of the index is a column of the heap tuple, and there is no predicate: what an update is compared by */
	AttrNumber	index_att[SIFT_KEY_ORDER_MAX];	/* of each key column the attribute of the index, and of the table */
	AttrNumber	heap_att[SIFT_KEY_ORDER_MAX];
	IndexInfo  *info;			/* what the old tuples are read with when the key is not direct */
	EState	   *estate;
	TupleTableSlot *slot;
	ExprState  *pred;
	AttrNumber	journal_att;	/* the column of the table that is the key of the journal of the index: every version a statement ends is told to it (InvalidAttrNumber: no journal) */
} TrackTarget;

typedef struct TrackCtx
{
	CommandId	cid;
	uint64		generation;
	uint64		epoch;			/* sift_stage_epoch() when the stage was taken */
	MemoryContext cx;
	bool		busy;
	bool		live;
	TrackTarget own;
	TrackTarget *copies;		/* the copies a REINDEX CONCURRENTLY builds of the index, ready and not valid yet (one left by a REINDEX that failed too): they hear every version the index hears */
	int			ncopies;
	MemoryContext diff_cx;		/* what the diff of one update copies of its tuples: reset after each */
	Oid			root_rel;		/* the roots of the chains of the page of the last version ended */
	RelFileNumber root_number;
	BlockNumber root_blk;
	CommandId	root_cid;
	bool		roots_read;
	OffsetNumber roots[MaxHeapTuplesPerPage];
} TrackCtx;

static void
target_release(TrackTarget *t)
{
	if (t->slot != NULL)
		ExecDropSingleTupleTableSlot(t->slot);
	if (t->estate != NULL)
		FreeExecutorState(t->estate);
}

static void
ctx_release(void *state)
{
	TrackCtx   *ctx = state;

	target_release(&ctx->own);
	for (int i = 0; i < ctx->ncopies; i++)
		target_release(&ctx->copies[i]);
}

static void
read_through(TrackTarget *t, MemoryContext cx, Relation index, Relation heap)
{
	MemoryContext old = MemoryContextSwitchTo(cx);

	t->info = BuildIndexInfo(index);
	t->estate = CreateExecutorState();
	t->slot = MakeSingleTupleTableSlot(CreateTupleDescCopy(RelationGetDescr(heap)), &TTSOpsHeapTuple);
	t->pred = t->info->ii_Predicate != NIL ? ExecPrepareQual(t->info->ii_Predicate, t->estate) : NULL;
	MemoryContextSwitchTo(old);
}

/* The target of an index, by its own options: the copy of a REINDEX CONCURRENTLY may have more columns and another key than the index it copies */
static void
ctx_key_columns(TrackTarget *t, MemoryContext cx, Relation index, Relation heap)
{
	const SiftF2Rel *f = sift_f2_rel(index);
	const SiftColRel *r;

	t->index = RelationGetRelid(index);
	t->stage = sift_stage_get(index, &f->spec);
	t->cells = MemoryContextAllocZero(cx, f->ncols * sizeof(SiftCell));
	t->direct = RelationGetIndexPredicate(index) == NIL;
	t->journal_att = InvalidAttrNumber;
	if (sift_f2_journal_on(index))
		(void) sift_f2_journal_key(heap, index, &t->journal_att);
	r = sift_col_rel(index);
	for (int k = 0; k < f->nkey; k++)
	{
		t->index_att[k] = r->schema->cols[f->key_cols[k]].attno;
		t->heap_att[k] = index->rd_index->indkey.values[t->index_att[k] - 1];
		t->direct &= t->heap_att[k] != InvalidAttrNumber;
	}
	t->plain = t->direct && RelationGetIndexExpressions(index) == NIL;
	if (!t->plain)
		read_through(t, cx, index, heap);
}

/*
 * The copies of the index that a REINDEX CONCURRENTLY has made ready (they take the rows the writers insert) and not swapped in yet, and that are in service: one out of service is not
 * read for its format, and its writes are skipped. Only a copy of the index is locked for the transaction, and only it is looked at for service: those of other indexes are not its writes.
 */
static void
ctx_copies(TrackCtx *ctx, Relation heap, Oid index, Oid trigger)
{
	List	   *list = RelationGetIndexList(heap);

	ctx->copies = MemoryContextAllocZero(ctx->cx, list_length(list) * sizeof(TrackTarget));
	foreach_oid(cand, list)
	{
		Relation	c = cand != index && !get_index_isvalid(cand) && get_rel_relam(cand) == sift_catalog()->col_am &&
			sift_col_track_index_live(cand) ? try_relation_open(cand, RowExclusiveLock) : NULL;
		bool		copy;

		if (c == NULL)
			continue;
		copy = c->rd_index->indislive && c->rd_index->indisready && !c->rd_index->indisvalid &&
			sift_col_meta_copies_trigger(c, trigger);
		if (copy && !sift_quarantine_skips(c, SIFT_SKIP_WRITE))
			ctx_key_columns(&ctx->copies[ctx->ncopies++], ctx->cx, c, heap);
		relation_close(c, copy ? NoLock : RowExclusiveLock);
	}
	list_free(list);
}

static TrackCtx *
ctx_new(MemoryContext cx)
{
	TrackCtx   *ctx = MemoryContextAllocZero(cx, sizeof(*ctx));

	ctx->cx = cx;
	return ctx;
}

static void
ctx_make(TrackCtx *ctx, const SiftColTrackEntry *entry, TriggerData *td)
{
	Relation	index;
	uint64		generation = entry->generation;

	if (!OidIsValid(entry->index))
		sift_col_track_orphan_fired();
	ctx->live = OidIsValid(entry->index) && sift_col_track_index_live(entry->index);
	if (ctx->live)
	{
		index = index_open(entry->index, RowExclusiveLock);
		if (index->rd_index->indisready && !sift_quarantine_skips(index, SIFT_SKIP_WRITE) && sift_col_ops(index)->tracks_addresses)
			ctx_key_columns(&ctx->own, ctx->cx, index, td->tg_relation);
		ctx_copies(ctx, td->tg_relation, entry->index, td->tg_trigger->tgoid);
		ctx->live = OidIsValid(ctx->own.index) || ctx->ncopies > 0;
		if (ctx->live)
			ctx->diff_cx = sift_mem_allocset_create(ctx->cx, "sift_col track diff");
		index_close(index, NoLock);
	}
	ctx->cid = GetCurrentCommandId(false);
	ctx->epoch = sift_stage_epoch();
	ctx->generation = generation;
}

static TrackCtx *
ctx_get(SiftColTrackEntry *entry)
{
	TrackCtx   *ctx = entry->state;

	if (ctx != NULL && ctx->busy)
		return ctx_new(AllocSetContextCreate(CurrentMemoryContext, "sift_col track recursive", ALLOCSET_SMALL_SIZES));
	if (ctx == NULL || ctx->generation != entry->generation || ctx->cid != GetCurrentCommandId(false) || ctx->epoch != sift_stage_epoch())
	{
		if (ctx != NULL)
		{
			ctx_release(ctx);
			entry->state = NULL;
			entry->release = NULL;
			MemoryContextReset(entry->cx);
		}
		ctx = entry->state = ctx_new(entry->cx);
		entry->release = ctx_release;
	}
	return ctx;
}

static OffsetNumber
chain_root(TrackCtx *ctx, Relation heap, ItemPointer tid)
{
	BlockNumber blk = ItemPointerGetBlockNumber(tid);
	CommandId	cid = GetCurrentCommandId(false);
	OffsetNumber root;

	if (!ctx->roots_read || ctx->root_rel != RelationGetRelid(heap) || ctx->root_number != heap->rd_locator.relNumber || ctx->root_blk != blk || ctx->root_cid != cid)
	{
		Buffer		buf = ReadBuffer(heap, blk);

		LockBuffer(buf, BUFFER_LOCK_SHARE);
		heap_get_root_tuples(BufferGetPage(buf), ctx->roots);
		UnlockReleaseBuffer(buf);
		ctx->root_rel = RelationGetRelid(heap);
		ctx->root_number = heap->rd_locator.relNumber;
		ctx->root_blk = blk;
		ctx->root_cid = cid;
		ctx->roots_read = true;
	}
	root = ctx->roots[ItemPointerGetOffsetNumber(tid) - 1];
	return OffsetNumberIsValid(root) ? root : ItemPointerGetOffsetNumber(tid);
}

/* The key of the old tuple from its key_order columns alone: nothing else of it is read, a document or a text is not detoasted */
static void
direct_key(TrackTarget *t, Relation index, Relation heap, HeapTuple old, const ItemPointerData *tid, uint8 *key)
{
	const SiftF2Rel *f = sift_f2_rel(index);
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];

	for (int k = 0; k < f->nkey; k++)
		values[t->index_att[k] - 1] = heap_getattr(old, t->heap_att[k], RelationGetDescr(heap), &isnull[t->index_att[k] - 1]);
	sift_f2_key_of(sift_col_rel(index), f, t->cells, tid, values, isnull, key);
}

/* A partial index holds the rows of its predicate only, and an expression is the index's to compute: the old tuple is read as the index reads a row */
static bool
read_key(TrackTarget *t, Relation index, HeapTuple old, const ItemPointerData *tid, uint8 *key)
{
	const SiftF2Rel *f = sift_f2_rel(index);
	ExprContext *econtext = GetPerTupleExprContext(t->estate);
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];
	bool		held;

	econtext->ecxt_scantuple = ExecStoreHeapTuple(old, t->slot, false);
	held = t->pred == NULL || ExecQual(t->pred, econtext);
	if (held)
	{
		FormIndexDatum(t->info, t->slot, t->estate, values, isnull);
		sift_f2_key_of(sift_col_rel(index), f, t->cells, tid, values, isnull, key);
	}
	ExecClearTuple(t->slot);
	ResetExprContext(econtext);
	return held;
}

/* ---- the addresses aminsert said unchanged ---- */

typedef struct UnchangedKey
{
	RelFileLocator index;		/* the files, not the oid: TRUNCATE and REINDEX give the index new ones, and the addresses of the table start over */
	ItemPointerData tid;
} UnchangedKey;

/* What aminsert said, and when: the trigger of the same command reads it; a note of an older command or of a subtransaction that rolled back is not about the row the address holds now */
typedef struct UnchangedNote
{
	UnchangedKey key;
	SubTransactionId subid;
	CommandId	cid;
} UnchangedNote;

/* The key is hashed as bytes: its padding is zero */
static void
unchanged_key(UnchangedKey *key, Relation index, const ItemPointerData *tid)
{
	memset(key, 0, sizeof(*key));
	key->index = index->rd_locator;
	key->tid = *tid;
}

#define UNCHANGED_NOTES_PER_KB	4	/* a note of the table costs 64 bytes: no more than a quarter of work_mem */

static HTAB *unchanged = NULL;
static bool unchanged_ended_registered = false;

/* The table lives in the transaction's memory: the pointer is forgotten with it (PREPARE too) */
static void
unchanged_ended(XactEvent event pg_attribute_unused(), void *arg pg_attribute_unused())
{
	unchanged = NULL;
}

/* A subtransaction that rolls back takes its notes and those of the subtransactions it began, which have the later ids, with it */
static void
unchanged_sub_ended(SubXactEvent event, SubTransactionId sub, SubTransactionId parent pg_attribute_unused(), void *arg pg_attribute_unused())
{
	HASH_SEQ_STATUS seq;
	UnchangedNote *n;

	if (event != SUBXACT_EVENT_ABORT_SUB || unchanged == NULL)
		return;
	hash_seq_init(&seq, unchanged);
	while ((n = hash_seq_search(&seq)) != NULL)
		if (n->subid >= sub)
			(void) hash_search(unchanged, &n->key, HASH_REMOVE, NULL);
}

void
sift_f2_track_note_unchanged(Relation index, ItemPointer new_tid)
{
	UnchangedKey key;
	UnchangedNote *n;

	if (!sift_col_track_on(index))
		return;
	sift_xact_touch();
	unchanged_key(&key, index, new_tid);
	if (unchanged == NULL)
	{
		HASHCTL		hc = {.keysize = sizeof(UnchangedKey),.entrysize = sizeof(UnchangedNote),.hcxt = TopTransactionContext};

		if (!unchanged_ended_registered)
		{
			sift_xact_callback(unchanged_ended, NULL);
			sift_subxact_callback(unchanged_sub_ended, NULL);
			unchanged_ended_registered = true;
		}
		unchanged = hash_create("sift_col indexUnchanged notes", 64, &hc, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	if (hash_get_num_entries(unchanged) >= (long) work_mem * UNCHANGED_NOTES_PER_KB)
		return;
	n = hash_search(unchanged, &key, HASH_ENTER, NULL);
	n->subid = GetCurrentSubTransactionId();
	n->cid = GetCurrentCommandId(false);
}

static bool
unchanged_take(Relation index, const ItemPointerData *new_tid)
{
	UnchangedKey key;
	UnchangedNote note;
	UnchangedNote *n;

	if (unchanged == NULL)
		return false;
	unchanged_key(&key, index, new_tid);
	n = hash_search(unchanged, &key, HASH_FIND, NULL);
	if (n == NULL)
		return false;
	note = *n;
	(void) hash_search(unchanged, &key, HASH_REMOVE, NULL);
	return note.cid == GetCurrentCommandId(false);
}

/* An UPDATE whose index entry stays and only changes its address and a few leaves is a record of the column delta chain (col/f2/col_delta/idx.h), not a tombstone and a new entry */
static bool
staged_as_delta(TrackTarget *t, MemoryContext diff_cx, Relation index, TriggerData *td, const ItemPointerData *tid)
{
	SiftF2DiffEnv env = {.heap = td->tg_relation,.index = index,.f = sift_f2_rel(index),.direct = t->plain,.info = t->info,.estate = t->estate,.slot = t->slot,.pred = t->pred,
		.cx = diff_cx};
	bool		staged = sift_cdi_stage_update(&env, t->stage, td->tg_trigtuple, td->tg_newtuple, sift_f2_tid(tid), unchanged_take(index, &td->tg_newtuple->t_self));

	if (t->slot != NULL)
		ExecClearTuple(t->slot);
	MemoryContextReset(diff_cx);
	return staged;
}

#ifdef SIFT_TESTING
/* A statement that runs with the trigger muted ends versions the index is not told of: the word of the build that every delete reaches it is withdrawn */
static void
mute_channel(SiftColTrackEntry *entry)
{
	Relation	index;

	if (entry->muted || !OidIsValid(entry->index))
		return;
	index = index_open(entry->index, RowExclusiveLock);
	if (sift_col_meta_read(index).state_flags & SIFT_META_FLAG_DELETES_HEARD)
		sift_col_meta_set_heard(index, false, 0, InvalidTransactionId);
	index_close(index, NoLock);
	entry->muted = true;
}
#endif

static void
stage_tombstone(TrackTarget *t, MemoryContext diff_cx, Relation index, TriggerData *td, const ItemPointerData *tid)
{
	uint8		key[SIFT_BOUND_BYTES];

	if (TRIGGER_FIRED_BY_UPDATE(td->tg_event) && staged_as_delta(t, diff_cx, index, td, tid))
		return;
	if (t->direct)
		direct_key(t, index, td->tg_relation, td->tg_trigtuple, tid, key);
	else if (!read_key(t, index, td->tg_trigtuple, tid, key))
		return;
	sift_cdi_flush_remapped_delete(index, t->stage, sift_f2_tid(tid));
	sift_stage_delete(t->stage, key, sift_f2_tid(tid), sift_stage_by(GetCurrentTransactionId(), HeapTupleHeaderGetCmax(td->tg_trigtuple->t_data)));
}

/* ctx_make took RowExclusiveLock on the target for the transaction (a context made in an aborted subtransaction is made again): a row takes no lock of its own */
static void
stage_for(TrackTarget *t, MemoryContext diff_cx, TriggerData *td, const ItemPointerData *tid)
{
	Relation	index = index_open(t->index, NoLock);
	SiftErrCtx	ctx;

	sift_errctx_push(&ctx, t->index);
	stage_tombstone(t, diff_cx, index, td, tid);
	sift_errctx_pop(&ctx);
	index_close(index, NoLock);
}

static void
journal_ended(const TrackTarget *t, Relation heap, HeapTuple old)
{
	if (t->journal_att != InvalidAttrNumber)
		sift_f2_journal_ended(t->index, t->journal_att, heap, old);
}

static void
track_row(TrackCtx *ctx, TriggerData *td)
{
	HeapTuple	old = td->tg_trigtuple;
	ItemPointerData tid;

	if (OidIsValid(ctx->own.index))
		journal_ended(&ctx->own, td->tg_relation, old);
	for (int i = 0; i < ctx->ncopies; i++)
		journal_ended(&ctx->copies[i], td->tg_relation, old);
	if (TRIGGER_FIRED_BY_UPDATE(td->tg_event) && HeapTupleHeaderIsHeapOnly(td->tg_newtuple->t_data))
		return;
	tid = old->t_self;
	if (HeapTupleHeaderIsHeapOnly(old->t_data)
#ifdef SIFT_TESTING
		&& !sift_test_no_chain_root
#endif
		)
		ItemPointerSetOffsetNumber(&tid, chain_root(ctx, td->tg_relation, &tid));
	if (OidIsValid(ctx->own.index))
		stage_for(&ctx->own, ctx->diff_cx, td, &tid);
	for (int i = 0; i < ctx->ncopies; i++)
		stage_for(&ctx->copies[i], ctx->diff_cx, td, &tid);
}

Datum
sift_f2_track_trigger(PG_FUNCTION_ARGS)
{
	TriggerData *td = (TriggerData *) fcinfo->context;
	SiftColTrackEntry *entry;
	TrackCtx   *ctx;
	MemoryContext old = CurrentMemoryContext;

	if (!TRIGGER_FIRED_FOR_ROW(td->tg_event))
		return PointerGetDatum(NULL);
	entry = sift_col_track_entry(td->tg_trigger->tgoid);
#ifdef SIFT_TESTING
	if (sift_test_no_track)
	{
		mute_channel(entry);
		return PointerGetDatum(NULL);
	}
#endif
	ctx = ctx_get(entry);
	ctx->busy = true;
	PG_TRY();
	{
		if (ctx->generation == 0)
			ctx_make(ctx, entry, td);
		if (ctx->live)
			track_row(ctx, td);
	}
	PG_FINALLY();
	{
		ctx->busy = false;
		if (ctx != entry->state)
		{
			MemoryContextSwitchTo(old);
			ctx_release(ctx);
			MemoryContextDelete(ctx->cx);
		}
	}
	PG_END_TRY();
	return PointerGetDatum(NULL);
}

void
sift_f2_track_install(Relation heap, Relation index, bool concurrent)
{
	HearPlan	plan;
	bool		may;

#ifdef SIFT_TESTING
	sift_test_hold(sift_test_col_track_gate);
#endif
	sift_col_track_check(heap, index);
	if (concurrent)
	{
		Oid			origin = sift_col_swap_origin(heap, index, true);

		if (OidIsValid(origin))
		{
			Relation	old = index_open(sift_rel_must_exist(origin), AccessShareLock);
			bool		reuse = sift_col_ops(old)->tracks_addresses;

			if (reuse && OidIsValid(sift_col_ric_origin(index)))
			{
				List	   *triggers = sift_col_hear_find(old, true);

				sift_col_meta_set_copy_trigger(index, ((HearTrig *) linitial(triggers))->oid);
				list_free_deep(triggers);
			}
			index_close(old, AccessShareLock);
			if (reuse)
				return;
		}
	}
	plan = sift_col_hear_plan(heap, index, sift_col_hear_find(index, true));
	if (!plan.bad && sift_col_hear_plan_empty(&plan))
		return;
	may = sift_col_hear_may_make(heap, index, concurrent);
#ifdef SIFT_TESTING
	sift_test_hold(sift_test_col_track_decided_gate);
#endif
	if (!may)
	{
		ereport(NOTICE, (errmsg("sift_col index \"%s\": its track_changes triggers were not made, so deletes are checked in the heap", sift_col_final_name(index)),
						 errdetail("Another statement holds the table, or a table above it, and a REINDEX does not wait for it."),
						 errhint("ALTER INDEX %s SET (track_changes = 'off'), then SET (track_changes = %s)", sift_col_index_ref(index), quote_literal_cstr(sift_col_options_row_key(index)))));
		return;
	}
	if (plan.bad)
	{
		sift_col_hear_drop_all(index);
		sift_col_hear_create(heap, index);
	}
	else if (!sift_col_hear_apply(heap, index, &plan))
		ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE), errmsg("could not lock a table to make the track_changes triggers of index \"%s\"", RelationGetRelationName(index)),
						errhint("Run the statement again.")));
	CommandCounterIncrement();
}

/* A REINDEX copy hears the origin's trigger through the dependency recorded in its own metapage. */
bool
sift_f2_track_swap_witness(Relation heap, Relation index, uint32 witness[2])
{
	Oid			origin = sift_col_swap_origin(heap, index, false);
	Relation	orig = OidIsValid(origin) ? try_relation_open(origin, AccessShareLock) : NULL;
	List	   *trigs;
	Hear		h[2];
	bool		ok;

	if (orig == NULL)
		return false;
	trigs = sift_col_hear_find(orig, true);
	relation_close(orig, AccessShareLock);
	sift_col_hear_read(RelationGetRelid(heap), index, trigs, h);
	ok = h[0].ok && h[1].ok && (!OidIsValid(sift_col_ric_origin(index)) ||
								sift_col_meta_copies_trigger(index, ((HearTrig *) linitial(trigs))->oid));
	list_free_deep(trigs);
	witness[0] = h[0].witness;
	witness[1] = h[1].witness;
	return ok;
}

/* The trigger is the one the option made, on the table alone and enabled for every role: the identity it has now */
static bool
trigger_whole(Relation heap, Relation index, SiftTrackWitness *witness)
{
	Hear		h[2];

	sift_col_hear_read(RelationGetRelid(heap), index, sift_col_hear_find(index, true), h);
	*witness = (SiftTrackWitness) {h[0].witness, (h[0].frozen && h[1].frozen) ? FrozenTransactionId : h[0].witness};
	return h[0].ok && h[1].ok && h[0].witness == h[1].witness;
}

bool
sift_f2_track_trigger_witness(Relation heap, Relation index, SiftTrackWitness *witness)
{
	return sift_col_track_on(index) && sift_col_track_deaf(heap) == NULL && trigger_whole(heap, index, witness);
}

/*
 * What the build vouches for: it held the writers out (CREATE INDEX and REINDEX hold the table in a mode that conflicts with theirs, so a concurrent build never gets here), read every row the heap
 * keeps for a snapshot and wrote those it knows ended as pending deletes, and left the trigger in place. Every version a statement ends from now on is told to the index by that trigger, and
 * this transaction's xid and the trigger's identity are what a read checks it against (sift_f2_deletes_heard); the trigger dropped, disabled, enabled for the origin only or made again is another
 * catalog row, which ends the word for good.
 */
void
sift_f2_track_seal(Relation heap, Relation index)
{
	SiftTrackWitness witness;

	if (trigger_whole(heap, index, &witness) && sift_col_track_deaf(heap) == NULL)
		sift_col_meta_set_heard(index, true, witness.id, GetTopTransactionId());
}

/* True when another backend holds ShareUpdateExclusiveLock (or stronger) on relid (e.g. CIC Phase 3/4). */
static bool
cic_lock_held(Oid relid)
{
	LOCKTAG		tag;
	int			holders = 0;
	VirtualTransactionId *vxids;

	if (!OidIsValid(relid))
		return false;
	SET_LOCKTAG_RELATION(tag, MyDatabaseId, relid);
	vxids = GetLockConflicts(&tag, ShareUpdateExclusiveLock, &holders);
	if (vxids != NULL)
		pfree(vxids);
	return holders > 0;
}

/*
 * Advances and seals DELETES_HEARD online once the trigger is whole, older writers and snapshots from before the trigger have cleared, and any pre-trigger dead rows have been probed against
 * the heap. Caller already holds ShareUpdateExclusiveLock on heap and index (never AccessExclusiveLock).
 */
SiftMaintStep
sift_f2_track_seal_step(Relation index, bool allow_rearm, bool allow_probe, TimestampTz enqueued_at)
{
	Relation	heap;
	SiftColMetaPageData m;
	SiftTrackWitness witness;
	TransactionId oldest_active;

	if (index->rd_rel->relkind != RELKIND_INDEX || !sift_col_track_on(index) || !index->rd_index->indisready)
		return SIFT_MSTEP_DONE;
	if (sift_xid_unassignable())
		return SIFT_MSTEP_BUSY;
	/* CIC validation commits before Phase 4 marks the index valid; keep waiting while CIC holds ShareUpdateExclusiveLock or within the brief grace window. */
	if (!index->rd_index->indisvalid)
	{
		if (cic_lock_held(RelationGetRelid(index)) || cic_lock_held(index->rd_index->indrelid))
			return SIFT_MSTEP_BUSY;
		return enqueued_at != 0 && GetCurrentTimestamp() - enqueued_at < INT64CONST(60) * USECS_PER_SEC ? SIFT_MSTEP_BUSY : SIFT_MSTEP_DONE;
	}
	heap = try_table_open(index->rd_index->indrelid, NoLock);
	if (heap == NULL)
		return SIFT_MSTEP_GONE;
	if (sift_col_track_deaf(heap) != NULL)
	{
		table_close(heap, NoLock);
		return SIFT_MSTEP_DONE;
	}
	if (!trigger_whole(heap, index, &witness))
	{
		HearPlan	plan;

		if (!allow_rearm)
		{
			table_close(heap, NoLock);
			return SIFT_MSTEP_DONE;
		}
		plan = sift_col_hear_plan(heap, index, sift_col_hear_find(index, true));
		if (plan.bad || sift_col_hear_plan_empty(&plan) ||
			!ConditionalLockRelationOid(RelationGetRelid(heap), ShareRowExclusiveLock))
		{
			bool		busy = !plan.bad && !sift_col_hear_plan_empty(&plan);

			table_close(heap, NoLock);
			return busy ? SIFT_MSTEP_BUSY : SIFT_MSTEP_DONE;
		}
		if (!sift_col_hear_apply(heap, index, &plan))
		{
			table_close(heap, NoLock);
			return SIFT_MSTEP_BUSY;
		}
		CommandCounterIncrement();
		if (sift_f2_journal_on(index) && trigger_whole(heap, index, &witness))
			sift_f2_journal_enable(heap, index);
		if (sift_col_meta_read(index).state_flags & (SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED))
			sift_col_meta_set_heard(index, false, 0, InvalidTransactionId);
		table_close(heap, NoLock);
		return SIFT_MSTEP_MORE;
	}
	m = sift_col_meta_read(index);
	if ((m.state_flags & SIFT_META_FLAG_DELETES_HEARD) && m.track_witness == witness.id)
	{
		if (TransactionIdIsNormal(m.track_xid))
		{
			TransactionId oldest = GetOldestNonRemovableTransactionId(heap);
			FullTransactionId next = ReadNextFullTransactionId();
			FullTransactionId horizon = FullTransactionIdFromAllowableAt(next, oldest);
			/* The seal XID was assigned before next, even if it is more than half an epoch old. */
			uint32 epoch = EpochFromFullTransactionId(next) - (m.track_xid >= XidFromFullTransactionId(next));
			FullTransactionId seal = FullTransactionIdFromEpochAndXid(epoch, m.track_xid);

			if (FullTransactionIdPrecedes(seal, horizon))
			{
				(void) sift_wal_snapshot_conflict(index, InvalidBlockNumber, seal);
				sift_col_meta_set_heard(index, true, witness.id, FrozenTransactionId);
			}
		}
		table_close(heap, NoLock);
		return SIFT_MSTEP_DONE;
	}
	oldest_active = GetOldestNonRemovableTransactionId(heap);
	if (TransactionIdIsNormal(witness.xmin) && !TransactionIdPrecedes(witness.xmin, oldest_active))
	{
		table_close(heap, NoLock);
		return SIFT_MSTEP_BUSY;
	}
	if (!(m.state_flags & SIFT_META_FLAG_TRACK_PROBED) || !TransactionIdIsNormal(m.track_xid) || witness.id == 0 || m.track_witness != witness.id)
	{
		if (!allow_probe)
		{
			(void) sift_f2_maint_request(index, SIFT_MK_TRACK_PROBE, 0, NULL);
			table_close(heap, NoLock);
			return SIFT_MSTEP_DONE;
		}
		sift_f2_track_probe_heap(index, heap);
		m.track_xid = InvalidTransactionId;
	}
	sift_col_meta_set_heard(index, true, witness.id, TransactionIdIsValid(m.track_xid) ? m.track_xid : GetTopTransactionId());
	CacheInvalidateRelcache(heap);
	table_close(heap, NoLock);
	return SIFT_MSTEP_DONE;
}

/*
 * What the catalogs say of the trigger of an index (the table can be heard, and the identity of the trigger when it is the one the option made): 70,000 instructions of scans of pg_depend,
 * pg_trigger and pg_subscription_rel, and the answer changes with DDL alone, which reaches a backend as a shared invalidation message and counts in SharedInvalidMessageCounter when the backend
 * accepts it. The answer is kept for the counter it was read at, after the backend accepted what is queued (the lock of a table it holds from an earlier statement takes none), and not at all
 * in a transaction that has an xid: its own DDL is not counted before it commits.
 */
#define TRIGGER_MEMO_N 4
static struct TriggerMemo
{
	Oid			heap;
	Oid			index;
	uint64		gen;
	bool		whole;
	SiftTrackWitness witness;
} trigger_memo[TRIGGER_MEMO_N];
static SiftCatMemo trigger_memo_ring;

static bool
trigger_state(Relation heap, Relation index, SiftTrackWitness *witness)
{
	const SiftCatMemoSnap snap = sift_catmemo_begin(&trigger_memo_ring);
	struct TriggerMemo m = {RelationGetRelid(heap), RelationGetRelid(index), snap.gen};

	for (int i = 0; snap.keep && i < TRIGGER_MEMO_N; i++)
		if (trigger_memo[i].heap == m.heap && trigger_memo[i].index == m.index && trigger_memo[i].gen == m.gen)
		{
			*witness = trigger_memo[i].witness;
			return trigger_memo[i].whole;
		}
	m.whole = sift_col_track_on(index) && sift_col_track_deaf(heap) == NULL && trigger_whole(heap, index, &m.witness);
	if (sift_catmemo_valid(&trigger_memo_ring, snap))
		trigger_memo[SIFT_CATMEMO_SLOT(trigger_memo_ring, TRIGGER_MEMO_N)] = m;
	*witness = m.witness;
	return m.whole;
}

static void
track_seal_ask(Relation index, Relation heap)
{
	static Oid	asked = InvalidOid;
	static TimestampTz asked_at = 0;
	TimestampTz now;

	if (!sift_async_maintenance || !IsUnderPostmaster || IsParallelWorker() || RecoveryInProgress() ||
		index->rd_rel->relpersistence == RELPERSISTENCE_TEMP || !index->rd_index->indisvalid ||
		!sift_maint_options(index)->enabled || !sift_col_track_on(index) || !sift_maint_here_available() || sift_col_track_deaf(heap) != NULL)
		return;
	now = GetCurrentTimestamp();
	if (asked == RelationGetRelid(index) && now - asked_at < (int64) sift_maintenance_naptime * 1000)
		return;
	asked = RelationGetRelid(index);
	asked_at = now;
	(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId,.rel = RelationGetRelid(index),
									 .kind = SIFT_MK_TRACK_SEAL,.tier = SIFT_MAINT_TIER_DEFAULT});
}

/*
 * The build that vouched for the deletes committed before the snapshot: VACUUM froze its transaction once no snapshot could still see it running, it precedes the snapshot's xmin, or the
 * snapshot does not see it running and it committed. The xmin of a snapshot is that of the oldest transaction of the cluster, so a transaction of another database holds it back long after
 * the build ended; the commit log of a transaction from that xmin on is never truncated.
 */
static bool
track_xid_ended_before(TransactionId track_xid, Snapshot snap)
{
	return track_xid == FrozenTransactionId || (TransactionIdIsNormal(track_xid) && (TransactionIdPrecedes(track_xid, snap->xmin) ||
		(!XidInMVCCSnapshot(track_xid, snap) && TransactionIdDidCommit(track_xid))));
}

/*
 * A read of a snapshot may leave the heap out when the index was told of every delete: the build vouched for it and ended before the snapshot, the trigger is still the one it left, no statement
 * of this transaction has ended versions of the table that the trigger has not heard (AfterTriggerPendingOnRel), and the snapshot is an MVCC one that no predicate lock follows.
 */
static SiftScopeReadiness
track_readiness_ver(Relation index, Relation heap, Snapshot snap, uint64 *manifest_ver, bool *have_ver)
{
	SiftColMetaPageData m;
	SiftTrackWitness witness;
	bool		inline_seal = sift_maint_workers_disabled();

	if (IsolationIsSerializable())
		return SIFT_SCOPE_SERIALIZABLE;
	if (snap == NULL || snap->snapshot_type != SNAPSHOT_MVCC)
		return SIFT_SCOPE_SNAPSHOT;
	if (inline_seal ? !sift_col_meta_read_now(index, &m) : (m = sift_col_meta_read(index), false))
		return SIFT_SCOPE_TRACKING_UNSEALED;
	if (manifest_ver != NULL)
		*manifest_ver = m.manifest_version, *have_ver = true;
	if (!index->rd_index->indisvalid || !trigger_state(heap, index, &witness) || witness.id != m.track_witness)
		return (track_seal_ask(index, heap), SIFT_SCOPE_TRACKING_UNSEALED);
	if (!(m.state_flags & SIFT_META_FLAG_DELETES_HEARD))
	{
		if (inline_seal && (m.state_flags & SIFT_META_FLAG_TRACK_PROBED) && TransactionIdIsNormal(m.track_xid) &&
			!XactReadOnly && !RecoveryInProgress() && !IsParallelWorker() && !IsInParallelMode() &&
			track_xid_ended_before(m.track_xid, snap) && !AfterTriggerPendingOnRel(RelationGetRelid(heap)) &&
			!sift_quarantine_skips_meta(index, SIFT_SKIP_WRITE, m.state_flags) &&
			(witness.xmin == FrozenTransactionId || GlobalVisCheckRemovableXid(heap, witness.xmin)))
			return sift_col_meta_try_heard(index, witness.id, m.track_xid) ? SIFT_SCOPE_READY : SIFT_SCOPE_TRACKING_UNSEALED;
		return (track_seal_ask(index, heap), SIFT_SCOPE_TRACKING_UNSEALED);
	}
	if (sift_quarantine_skips_meta(index, SIFT_SKIP_WRITE, m.state_flags))
		return SIFT_SCOPE_STALE;
	if (!track_xid_ended_before(m.track_xid, snap))
		return SIFT_SCOPE_SNAPSHOT;
	return AfterTriggerPendingOnRel(RelationGetRelid(heap)) ? SIFT_SCOPE_STAGED : SIFT_SCOPE_READY;
}

SiftScopeReadiness sift_f2_track_readiness(Relation index, Relation heap, Snapshot snap) { return track_readiness_ver(index, heap, snap, NULL, NULL); }
bool sift_f2_deletes_heard_ver(Relation index, Relation heap, Snapshot snap, uint64 *manifest_ver, bool *have_ver) { return track_readiness_ver(index, heap, snap, manifest_ver, have_ver) == SIFT_SCOPE_READY; }

bool
sift_f2_deletes_heard(Relation index, Relation heap, Snapshot snap)
{
	return sift_f2_track_readiness(index, heap, snap) == SIFT_SCOPE_READY;
}

/* sift.col_tracking: whether the trigger is the one the option made, and whether the word of the build that every delete reaches the index still holds for it */
void
sift_f2_track_state(Relation index, bool *triggers, bool *heard)
{
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	SiftColMetaPageData m = sift_col_meta_read(index);
	SiftTrackWitness witness;

	*triggers = trigger_state(heap, index, &witness);
	*heard = index->rd_index->indisvalid && *triggers && (m.state_flags & SIFT_META_FLAG_DELETES_HEARD) && witness.id == m.track_witness;
	table_close(heap, AccessShareLock);
}

/*
 * The triggers of an index follow its option after ALTER INDEX: the row triggers that stage the deletes of a table, made when they are missing and dropped when the option is off. They give
 * the index no word that every delete reaches it (sift_f2_track_seal is the build's): the deletes made before them are the heap's to tell, which a read of the index checks for every row.
 */
void
sift_f2_track_reconcile(Relation index)
{
	Relation	heap;
	SiftTrackWitness witness;
	SiftColMetaPageData m;
	bool		initialized = RelationGetNumberOfBlocks(index) != 0;

	if (!sift_col_track_on(index))
	{
		if (initialized && (sift_col_meta_read(index).state_flags & (SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED)))
			sift_col_meta_set_heard(index, false, 0, InvalidTransactionId);
		if (sift_col_hear_find(index, false) == NIL)
			return;
		heap = sift_col_open_heap_briefly(index, AccessExclusiveLock, "change its track_changes triggers");
		sift_col_hear_remove(index);
		table_close(heap, NoLock);
		return;
	}
	if (!initialized)
		return;
	heap = sift_col_open_heap_briefly(index, ShareRowExclusiveLock, "change its track_changes triggers");
	sift_f2_track_install(heap, index, false);
	m = sift_col_meta_read(index);
	if (!((m.state_flags & SIFT_META_FLAG_DELETES_HEARD) && trigger_whole(heap, index, &witness) &&
		  witness.id == m.track_witness && sift_col_track_deaf(heap) == NULL))
	{
		if (m.state_flags & (SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED))
			sift_col_meta_set_heard(index, false, 0, InvalidTransactionId);
		(void) sift_f2_maint_request(index, SIFT_MK_TRACK_SEAL, 0, NULL);
	}
	table_close(heap, NoLock);
}

#ifdef SIFT_TESTING
#include "funcapi.h"
#include "utils/builtins.h"

static const char *
track_seal_step_name(SiftMaintStep step)
{
	return step == SIFT_MSTEP_BUSY ? "busy" :
		step == SIFT_MSTEP_DONE ? "done" :
		step == SIFT_MSTEP_MORE ? "more" :
		step == SIFT_MSTEP_GONE ? "gone" : "other";
}

PG_FUNCTION_INFO_V1(sift_test_f2_track_seal_step);
PG_FUNCTION_INFO_V1(sift_test_f2_track_seal_step_at);

Datum
sift_test_f2_track_seal_step(PG_FUNCTION_ARGS)
{
	Oid			idxoid = PG_GETARG_OID(0);
	int64		age_sec = PG_GETARG_INT64(1);
	Relation	index = index_open(sift_rel_must_exist(idxoid), AccessShareLock);
	TimestampTz enqueued_at = age_sec >= 0 ? GetCurrentTimestamp() - age_sec * USECS_PER_SEC : 0;
	SiftMaintStep step = sift_f2_track_seal_step(index, false, true, enqueued_at);

	index_close(index, AccessShareLock);
	PG_RETURN_TEXT_P(cstring_to_text(track_seal_step_name(step)));
}

/* Thin SQL wrapper for sift_f2_track_seal_step(regclass, bool, timestamptz). */
Datum
sift_test_f2_track_seal_step_at(PG_FUNCTION_ARGS)
{
	Oid			idxoid;
	Oid			heapid;
	Relation	heap = NULL;
	Relation	index;
	SiftMaintStep step;

	if (PG_ARGISNULL(0) || PG_ARGISNULL(1))
		PG_RETURN_NULL();
	idxoid = sift_rel_must_exist(PG_GETARG_OID(0));
	heapid = IndexGetRelation(idxoid, true);
	if (OidIsValid(heapid))
		heap = try_table_open(heapid, AccessShareLock);
	index = index_open(idxoid, AccessShareLock);
	step = sift_f2_track_seal_step(index, PG_GETARG_BOOL(1), true, PG_ARGISNULL(2) ? 0 : PG_GETARG_TIMESTAMPTZ(2));
	index_close(index, AccessShareLock);
	if (heap != NULL)
		table_close(heap, AccessShareLock);
	PG_RETURN_TEXT_P(cstring_to_text(track_seal_step_name(step)));
}

PG_FUNCTION_INFO_V1(sift_test_f2_track_xid);

/* (index): the transaction the metapage says vouched for the deletes, and whether a read of the active snapshot may leave the heap out by it (sift_f2_deletes_heard) */
Datum
sift_test_f2_track_xid(PG_FUNCTION_ARGS)
{
	Relation	index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	TupleDesc	desc;
	Datum		values[2];
	bool		nulls[2] = {false, false};

	if (get_call_result_type(fcinfo, NULL, &desc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "sift._test_f2_track_xid: the result is not a record");	/* check-errors: allow */
	values[0] = TransactionIdGetDatum(sift_col_meta_read(index).track_xid);
	values[1] = BoolGetDatum(sift_f2_deletes_heard(index, heap, GetActiveSnapshot()));
	table_close(heap, AccessShareLock);
	index_close(index, AccessShareLock);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(desc), values, nulls)));
}
#endif
