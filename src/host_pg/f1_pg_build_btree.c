/*
 * src/host_pg/f1_pg_build_btree.c - PostgreSQL btree-ordered build hooks for Format 1.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include <float.h>
#include "access/nbtree.h"
#include "access/parallel.h"
#include "access/relscan.h"
#include "catalog/indexing.h"
#include "catalog/pg_am.h"
#include "common/pg_prng.h"
#include "executor/instrument.h"
#include "pgstat.h"
#include "storage/condition_variable.h"
#include "storage/read_stream.h"
#include "utils/datum.h"
#include "utils/guc.h"
#include "col/f1/build/int.h"
#include "col/f1/conn/conn.h"
#include "col/f1/spool.h"
#include "col/f1/wbuf.h"
#include "col/f1/xstamp.h"
#include "core/build_progress.h"
#include "core/parbuild.h"
#include "core/waits.h"
typedef struct PickSimResultC {
	uint64 entries, blocks;
	double random_reads, reads, seq_blocks, btree_us;
} PickSimResultC;
extern void sift_rs_pick_sim_finish(void *sim, uint32 bt_blocks, double degree, const BtCosts *cost, PickSimResultC *out);
void sift_col_build_define_gucs(void) {
#ifdef SIFT_TESTING
	static const struct config_enum_entry opts[] = {{"auto", SIFT_BUILD_SOURCE_AUTO, false}, {"heap", SIFT_BUILD_SOURCE_HEAP, false}, {NULL, 0, false}};
	DefineCustomEnumVariable("sift.col_build_source",
							 "Where CREATE INDEX and REINDEX of a sift_col index take their rows from: auto or heap.",
							 "auto prices the paths and says its choice in a NOTICE; heap always scans the heap.",
							 &sift_col_build_source, SIFT_BUILD_SOURCE_AUTO, opts, PGC_USERSET, 0, NULL, NULL, NULL);
#endif
}
typedef struct ProbeFeed {
	const BlockNumber *blk;
	int n, next;
} ProbeFeed;
static BlockNumber r3_probe_next(ReadStream *s, void *data, void *pb) {
	ProbeFeed *f = data;
	(void) s;
	(void) pb;
	return f->next < f->n ? f->blk[f->next++] : InvalidBlockNumber;
}
static double r3_probe_read_us(Relation rel, const BlockNumber *blk, int n) {
	ProbeFeed feed = {blk, n, 0};
	BufferAccessStrategy strat = GetAccessStrategy(BAS_BULKREAD);
	ReadStream *st = read_stream_begin_relation(READ_STREAM_MAINTENANCE, strat, rel, MAIN_FORKNUM, r3_probe_next, &feed, 0);
	int64 bef = pgBufferUsage.shared_blks_read;
	instr_time t0, t1;
	Buffer buf;
	INSTR_TIME_SET_CURRENT(t0);
	while (BufferIsValid(buf = read_stream_next_buffer(st, NULL)))
		ReleaseBuffer(buf);
	INSTR_TIME_SET_CURRENT(t1);
	read_stream_end(st);
	FreeAccessStrategy(strat);
	INSTR_TIME_SUBTRACT(t1, t0);
	int reads = (int) (pgBufferUsage.shared_blks_read - bef);
	return reads > 0 ? INSTR_TIME_GET_MICROSEC(t1) / (double) reads : 0;
}
static double r3_seq_probe_us(Relation rel) {
	BlockNumber nb = RelationGetNumberOfBlocks(rel);
	int n = (int) Min(512, nb / 4);
	BlockNumber *blk = palloc_array(BlockNumber, Max(n, 1));
	BlockNumber first = n > 0 ? pg_prng_uint64_range(&pg_global_prng_state, 0, nb - n) : 0;
	for (int i = 0; i < n; i++)
		blk[i] = first + i;
	double us = r3_probe_read_us(rel, blk, n);
	pfree(blk);
	return us;
}
BtCosts colb_btree_costs(Relation heap) {
#ifdef SIFT_TESTING
	if (sift_test_col_pick_random_us >= 0 && sift_test_col_pick_seq_us >= 0)
		return (BtCosts) {.random_us = sift_test_col_pick_random_us, .seq_us = sift_test_col_pick_seq_us, .measured = false};
#endif
	BlockNumber nb = RelationGetNumberOfBlocks(heap);
	int n = (int) Min(512, nb / 4);
	BlockNumber *blk = palloc_array(BlockNumber, Max(n, 1));
	double sq = r3_seq_probe_us(heap);
	for (int i = 0; i < n; i++)
		blk[i] = (BlockNumber) pg_prng_uint64_range(&pg_global_prng_state, 0, nb - 1);
	double rd = r3_probe_read_us(heap, blk, n);
	pfree(blk);
	BtCosts c = {.seq_us = sift_rs_bld_clamp_us(sq), .measured = true};
	c.random_us = Max(sift_rs_bld_clamp_us(rd), c.seq_us);
	return c;
}
BtPlan *colb_btree_best(Relation heap, Relation index, IndexInfo *info, List *cands, uint64 tuples, int participants, MemoryContext plan_cx, StringInfo names, BtPricing *price) {
	MemoryContext walk_cx = CurrentMemoryContext, pcx = AllocSetContextCreate(plan_cx, "sift_col build choice", ALLOCSET_DEFAULT_SIZES);
	BtPlan *best = NULL;
	ListCell *lc;
	SiftMemTracker mt;
	sift_mem_init_sub(&mt, "col_btree_pick", pcx, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	MemoryContextSwitchTo(pcx);
	foreach(lc, cands) {
		Relation bt = index_open(lfirst_oid(lc), AccessShareLock);
		if (RelationGetNumberOfBlocks(bt) <= Max(RelationGetNumberOfBlocks(heap) / 8, 4096)) {
			if (!price->costed) {
				price->cost = colb_btree_costs(heap);
				price->costed = true;
			}
			MemoryContext cx = AllocSetContextCreate(pcx, "sift_col build pick", ALLOCSET_DEFAULT_SIZES);
			MemoryContextSwitchTo(cx);
			uint32 cblks = (uint32) NBuffers;
#ifdef SIFT_TESTING
			if (sift_test_col_pick_cache_blocks >= 0)
				cblks = (uint32) sift_test_col_pick_cache_blocks;
#endif
			void *sim = sift_rs_pick_sim_new(cblks);
			FmgrInfo *cmp = index_getprocinfo(bt, 1, BTORDER_PROC);
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(bt), 0);
			uint64 step = Max(tuples / 256, 1), next_sample = 0;
			int nbound = 0, maxbound = 512;
			BtBound *bound = palloc(maxbound * sizeof(BtBound));
			BufferAccessStrategy strat = GetAccessStrategy(BAS_BULKREAD);
			Buffer buf = _bt_get_endpoint(bt, 0, false);
			while (BufferIsValid(buf)) {
				Page pg = BufferGetPage(buf);
				BTPageOpaque op = BTPageGetOpaque(pg);
				BlockNumber next = op->btpo_next;
				if (!P_IGNORE(op) && P_ISLEAF(op)) {
					OffsetNumber maxoff = PageGetMaxOffsetNumber(pg);
					for (OffsetNumber off = P_FIRSTDATAKEY(op); off <= maxoff; off++) {
						ItemId id = PageGetItemId(pg, off);
						if (ItemIdIsDead(id))
							continue;
						IndexTuple itup = (IndexTuple) PageGetItem(pg, id);
						uint64 ent = sift_rs_pick_sim_entries(sim);
						if (ent >= next_sample) {
							bool isnull;
							Datum key = index_getattr(itup, 1, RelationGetDescr(bt), &isnull);
							next_sample = ent + step;
							if (!isnull && nbound < maxbound && (nbound == 0 || DatumGetInt32(FunctionCall2Coll(cmp, bt->rd_indcollation[0], bound[nbound - 1].key, key)) < 0))
								bound[nbound++] = (BtBound) {datumCopy(key, att->attbyval, att->attlen), ent};
						}
						if (BTreeTupleIsPosting(itup))
							for (int i = 0; i < BTreeTupleGetNPosting(itup); i++)
								sift_rs_pick_sim_entry(sim, ItemPointerGetBlockNumber(BTreeTupleGetPostingN(itup, i)));
						else
							sift_rs_pick_sim_entry(sim, ItemPointerGetBlockNumber(&itup->t_tid));
					}
				}
				UnlockReleaseBuffer(buf);
				if (next == P_NONE)
					break;
				buf = ReadBufferExtended(bt, MAIN_FORKNUM, next, RBM_NORMAL, strat);
				LockBuffer(buf, BUFFER_LOCK_SHARE);
				CHECK_FOR_INTERRUPTS();
			}
			FreeAccessStrategy(strat);
#ifdef SIFT_TESTING
			sift_test_col_pick_walk_bytes = (int) (MemoryContextMemAllocated(cx, true) + sift_rs_pick_sim_bytes(sim));
#endif
			PickSimResultC sr;
			sift_rs_pick_sim_finish(sim, RelationGetNumberOfBlocks(bt), (double) participants, &price->cost, &sr);
			MemoryContextSwitchTo(plan_cx);
			BtPlan *c = palloc0(sizeof(BtPlan));
			c->btree = RelationGetRelid(bt);
			c->name = pstrdup(RelationGetRelationName(bt));
			c->entries = sr.entries;
			c->random_reads = sr.random_reads;
			c->reads = sr.reads;
			c->cost = price->cost;
			c->seq_blocks = sr.seq_blocks;
			c->degree = (double) participants;
			c->heap_blocks = RelationGetNumberOfBlocks(heap);
			c->btree_us = sr.btree_us;
			c->nbound = nbound;
			c->bound = palloc(nbound * sizeof(BtBound));
			for (int i = 0; i < nbound; i++)
				c->bound[i] = (BtBound){datumCopy(bound[i].key, att->attbyval, att->attlen), bound[i].before};
#ifdef SIFT_TESTING
			sift_test_col_pick_entries = (int) sr.entries;
			sift_test_col_pick_blocks = (int) sr.blocks;
			sift_test_col_pick_reads = (int) sr.reads;
			sift_test_col_pick_random = (int) sr.random_reads;
#endif
			MemoryContextSwitchTo(pcx);
			MemoryContextDelete(cx);
			appendStringInfo(names, "%s%s %.0f reads", names->len ? ", " : "", RelationGetRelationName(bt), c->reads);
			if (best == NULL || c->btree_us < best->btree_us)
				best = c;
		}
		index_close(bt, NoLock);
	}
	if (best != NULL && !(price->old_us <= best->btree_us && price->old_us <= price->heap_floor_us)) {
		price->row_bytes = colb_spill_price(heap, index, info, best->entries);
		price->files_priced = true;
		sift_rs_bld_price_files(best->entries, price->row_bytes, best->heap_blocks, best->seq_blocks, best->random_reads, best->degree, price->cost.seq_us, &best->spool_mb, &best->spool_us, &best->break_even_us);
#ifdef SIFT_TESTING
		sift_test_col_pick_spool_bytes = (int) (best->spool_mb * 1048576.0);
#endif
	}
	sift_mem_assert_within(&mt);
	MemoryContextSwitchTo(walk_cx);
	MemoryContextDelete(pcx);
	return best;
}
List *colb_btree_candidates(Relation index, Relation heap, const IndexInfo *info) {
	int leaf = colb_key_leaf(sift_col_rel(index));
	List *found = NIL;
	ListCell *lc;
	if (leaf < 0 || info->ii_Predicate != NIL)
		return NIL;
	const SiftColDef *def = &sift_col_rel(index)->schema->cols[leaf];
	AttrNumber attno = index->rd_index->indkey.values[def->attno - 1];
	bool plain = def->path[0] == '\0' && !(def->flags & SIFT_COLD_DERIVED);
	Oid typid = attno > 0 ? getBaseType(TupleDescAttr(RelationGetDescr(heap), attno - 1)->atttypid) : InvalidOid;
	if (!plain || !sift_rs_bld_key_type_ordered(typid))
		return NIL;
	Oid opc = GetDefaultOpClass(typid, BTREE_AM_OID);
	foreach(lc, RelationGetIndexList(heap)) {
		Relation bt = index_open(lfirst_oid(lc), AccessShareLock);
		bool ord = bt->rd_rel->relam == BTREE_AM_OID && (
#ifdef SIFT_TESTING
			sift_test_col_btree_gate_open ||
#endif
			(bt->rd_index->indkey.values[0] == attno && bt->rd_indoption[0] == 0 && OidIsValid(opc) && get_opclass_family(opc) == bt->rd_opfamily[0]));
		Form_pg_index ix = bt->rd_index;
		bool all = ix->indisvalid && ix->indisready && ix->indislive && RelationGetIndexPredicate(bt) == NIL && (!ix->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(bt->rd_indextuple->t_data), TransactionXmin));
		if (ord && all)
			found = lappend_oid(found, RelationGetRelid(bt));
		index_close(bt, (ord && all) ? NoLock : AccessShareLock);
	}
	return found;
}
typedef struct BtRun {
	uint16 n;
	OffsetNumber off[MaxHeapTuplesPerPage];
} BtRun;
typedef struct BtFeed {
	IndexScanDesc scan;
	int entries;
	bool have, done;
	ItemPointerData next;
} BtFeed;
static bool r3_feed_peek(BtFeed *f) {
	ItemPointer t;
	if (f->have)
		return true;
	if (f->done || (t = index_getnext_tid(f->scan, ForwardScanDirection)) == NULL)
		return f->done = true, false;
	f->entries++;
	f->next = *t;
	return f->have = true;
}
static BlockNumber r3_feed_next(ReadStream *s, void *arg, void *pb) {
	BtFeed *f = arg;
	BtRun *run = pb;
	(void) s;
	if (!r3_feed_peek(f))
		return InvalidBlockNumber;
	BlockNumber blk = ItemPointerGetBlockNumber(&f->next);
	run->n = 0;
	while (r3_feed_peek(f) && ItemPointerGetBlockNumber(&f->next) == blk && run->n < MaxHeapTuplesPerPage) {
		run->off[run->n++] = ItemPointerGetOffsetNumber(&f->next);
		f->have = false;
	}
	return blk;
}
double colb_btree_scan(ColBuild *b, Relation heap, IndexInfo *info, Snapshot snap, Oid btree, const BtRange *rg) {
	Relation bt = index_open(btree, AccessShareLock);
	BtFeed feed = {0};
	ScanKeyData keys[2];
	int nkeys = 0;
	if (rg != NULL) {
		Oid tp = bt->rd_opcintype[0];
		if (rg->nulls)
			ScanKeyEntryInitialize(&keys[nkeys++], SK_ISNULL | SK_SEARCHNULL, 1, BTEqualStrategyNumber, InvalidOid, InvalidOid, InvalidOid, (Datum) 0);
		if (rg->has_lo)
			ScanKeyInit(&keys[nkeys++], 1, BTGreaterEqualStrategyNumber, get_opcode(get_opfamily_member(bt->rd_opfamily[0], tp, tp, BTGreaterEqualStrategyNumber)), rg->lo);
		if (rg->has_hi)
			ScanKeyInit(&keys[nkeys++], 1, BTLessStrategyNumber, get_opcode(get_opfamily_member(bt->rd_opfamily[0], tp, tp, BTLessStrategyNumber)), rg->hi);
	}
	MemoryContext old = MemoryContextSwitchTo(b->cxt);
	int kleaf = colb_key_leaf(b->r);
	const SiftColDef *kdef = &b->r->schema->cols[kleaf];
	bool kstart = false, ktail = false;
	int64 kval = 0;
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	EState *estate = CreateExecutorState();
	ExprContext *ec = GetPerTupleExprContext(estate);
	Datum vals[INDEX_MAX_KEYS];
	bool isnull[INDEX_MAX_KEYS];
	HeapTupleData ht;
	double tuples = 0;
#ifdef SIFT_TESTING
	int blocks = 0;
#endif
	ec->ecxt_scantuple = slot;
	feed.scan = sift_index_beginscan(heap, bt, snap, nkeys);
	index_rescan(feed.scan, keys, nkeys, NULL, 0);
	ReadStream *stream = read_stream_begin_relation(READ_STREAM_MAINTENANCE, NULL, heap, MAIN_FORKNUM, r3_feed_next, &feed, sizeof(BtRun));
	b->spill_tried = b->spill_final = true;
	uint32 aim = sift_colk_aim_rows(b->index);
	if (aim == 0 && b->heap_pages > 0)
		aim = (uint32) Min((double) b->total_rows / b->heap_pages * SIFT_SB_PAGES, (double) sift_limit(unit_rows, SIFT_COL_UNIT_MAX_ROWS));
	b->spill_aim = aim;
	if (rg != NULL)
		b->unit_base = rg->unit_base;
	b->batch->keyed = b->batch->unsorted = true;
	for (;;) {
		BtRun *run;
		Buffer buf = read_stream_next_buffer(stream, (void **) &run);
		if (!BufferIsValid(buf))
			break;
		BlockNumber blk = BufferGetBlockNumber(buf);
#ifdef SIFT_TESTING
		blocks++;
#endif
		for (int i = 0; i < run->n; i++) {
			ItemPointerData root, hit;
			SiftColRow row;
			ItemPointerSet(&root, blk, run->off[i]);
			hit = root;
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			if (!heap_hot_search_buffer(&hit, heap, buf, snap, &ht, NULL, true)) {
				LockBuffer(buf, BUFFER_LOCK_UNLOCK);
				continue;
			}
			LockBuffer(buf, BUFFER_LOCK_UNLOCK);
			IncrBufferRefCount(buf);
			ExecStorePinnedBufferHeapTuple(&ht, slot, buf);
			FormIndexDatum(info, slot, estate, vals, isnull);
			sift_col_make_row(b->r, &root, vals, isnull, &row, b->tmpcxt);
			const SiftColValue *v = &row.val[kleaf];
			bool t = v->isnull || v->overflow;
			int64 kv = t ? 0 : colb_key_of(kdef, v);
			bool same = kstart && t == ktail && kv == kval;
			if (same ? (b->batch->nrows >= 1024 && b->batch->nrows % 1024 == 0 && MemoryContextMemAllocated(b->heldcxt, true) > b->run_cap) : (b->batch->nrows >= 2048)) {
				colb_flush_batch(b);
				b->batch->keyed = b->batch->unsorted = true;
			}
			kstart = true;
			ktail = t;
			kval = kv;
			sift_cbatch_add(b->batch, &row);
			MemoryContextReset(b->tmpcxt);
			ResetExprContext(ec);
			if (++b->indexed - b->reported >= 1024)
				colb_report_rows(b);
			tuples++;
		}
		ExecClearTuple(slot);
		ReleaseBuffer(buf);
		if (rg != NULL && rg->unit_limit > 0 && b->unit_base > rg->unit_limit)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift_col build: a range of the btree needs more units than the %u reserved for it", rg->unit_limit - rg->unit_base), errhint("Drop the btree and build again: the key ranges number their units themselves.")));
		CHECK_FOR_INTERRUPTS();
	}
	read_stream_end(stream);
	index_endscan(feed.scan);
	ExecDropSingleTupleTableSlot(slot);
	FreeExecutorState(estate);
	index_close(bt, NoLock);
	if (rg != NULL) {
		colb_flush_batch(b);
		if (b->held != NIL) {
			colb_write_run(b, false);
			b->batch = sift_cbatch_create(b->heldcxt, b->r->schema);
		}
		b->batch->keyed = b->batch->unsorted = true;
		if (rg->unit_limit > 0 && b->unit_base > rg->unit_limit)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift_col build: a range of the btree needs more units than the %u reserved for it", rg->unit_limit - rg->unit_base), errhint("Drop the btree and build again: the key ranges number their units themselves.")));
	}
#ifdef SIFT_TESTING
	sift_test_col_btree_entries = feed.entries;
	sift_test_col_btree_visible = (int) tuples;
	sift_test_col_btree_blocks = blocks;
#endif
	colb_report_rows(b);
	MemoryContextSwitchTo(old);
	return tuples;
}
#define R3_MAX_RANGES ((SIFT_COL_BTREE_WORKERS + 1) * 4 + 2)
typedef struct BtShared {
	SiftParCommon common;
	Oid btree;
	Size budget;
	int segcap, nslots, nlaunched, nranges, nbound;
	uint32 unit_base[R3_MAX_RANGES + 1];
	pg_atomic_uint32 next;
	ColScanAcc scan;
	SiftColParGate gate;
	char keys[FLEXIBLE_ARRAY_MEMBER];
} BtShared;
static BtRange r3_bt_range_of(const BtShared *sh, int i) {
	BtRange rg = {0};
	const char *p = sh->keys;
	bool isnull;
	rg.nulls = i == sh->nbound + 1;
	rg.has_lo = !rg.nulls && i >= 1;
	rg.has_hi = !rg.nulls && i < sh->nbound;
	for (int k = 0; k <= i && k < sh->nbound; k++) {
		Datum key = datumRestore((char **) &p, &isnull);
		if (k == i - 1)
			rg.lo = key;
		if (k == i)
			rg.hi = key;
	}
	rg.unit_base = sh->unit_base[i];
	rg.unit_limit = i < sh->nbound + 1 ? sh->unit_base[i + 1] : 0;
	return rg;
}
static void r3_bt_participate(BtShared *sh, char *parts, int slot, Relation heap, Relation index, IndexInfo *info, Snapshot snap) {
	SiftColPart *part = sift_colp_part(parts, sh->segcap, slot);
	SiftWriteTarget *wt = sift_wt_begin(index, SIFT_WRITE_SHARED);
	ColBuild *b = sift_colb_begin(index, wt, sh->budget, part->segs, sh->segcap, true, sh->nslots, false);
	double reltuples = 0;
	uint32 i;
	SiftMemTracker mt;
	sift_mem_init_sub(&mt, "col_build", b->cxt, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, sh->nslots, 1));
	PG_TRY();
	{
		sift_colb_scan_watch(&sh->scan);
		while ((i = pg_atomic_fetch_add_u32(&sh->next, 1)) < sh->nranges) {
			BtRange rg = r3_bt_range_of(sh, i);
			reltuples += colb_btree_scan(b, heap, info, snap, sh->btree, &rg);
			sift_mem_assert_within(&mt);
		}
		part->nsegs = sift_colb_end(b);
	}
	PG_FINALLY();
	{
		sift_colb_scan_watch(NULL);
	}
	PG_END_TRY();
	sift_colp_finish_part(part, b, wt, &sh->gate, reltuples);
}
IndexBuildResult *colb_btree_build_par(Relation heap, Relation index, IndexInfo *info, const BtPlan *plan, int nworkers) {
	Relation bt = index_open(plan->btree, AccessShareLock);
	const FormData_pg_attribute *att = TupleDescAttr(RelationGetDescr(bt), 0);
	index_close(bt, NoLock);
	if (plan->nbound < 2)
		return NULL;
	Size kb = 0;
	for (int i = 0; i < plan->nbound; i++)
		kb += datumEstimateSpace(plan->bound[i].key, false, att->attbyval, att->attlen);
	int segcap = sift_colb_segs_bound(index, ((uint64) RelationGetNumberOfBlocks(heap) + SIFT_SB_PAGES - 1) >> SIFT_SB_SHIFT);
	Snapshot snap = info->ii_Concurrent ? NULL : RegisterSnapshot(GetLatestSnapshot());
	SiftParLeader *ldr = sift_par_enter(info->ii_Concurrent);
	if (snap != NULL)
		ldr->snapshot = snap;
	if (!sift_par_setup(ldr, "sift_col_btree_worker", nworkers, offsetof(BtShared, keys) + kb, mul_size(sift_colp_part_size(segcap), nworkers + 1), ldr->snapshot))
		return NULL;
	BtShared *sh = ldr->shared;
	*sh = (BtShared) {.common = {RelationGetRelid(heap), RelationGetRelid(index), info->ii_Concurrent}, .btree = plan->btree, .budget = sift_colb_budget(nworkers + 1), .segcap = segcap, .nslots = nworkers + 1};
	sift_colp_gate_init(&sh->gate);
	pg_atomic_init_u32(&sh->next, 0);
	SpinLockInit(&sh->scan.mutex);
	int nb = Min(plan->nbound, (nworkers + 1) * 4 - 1);
	char *p = sh->keys;
	sh->nbound = nb;
	sh->nranges = nb + 2;
	sh->unit_base[0] = 0;
	for (int k = 0; k < nb; k++) {
		const BtBound *bd = &plan->bound[(k + 1) * plan->nbound / (nb + 1)];
		datumSerialize(bd->key, false, att->attbyval, att->attlen, &p);
		sh->unit_base[k + 1] = (uint32) (bd->before / 32) + (k + 1) * 1024;
	}
	sh->unit_base[nb + 1] = (uint32) (plan->entries / 32) + (nb + 1) * 1024;
	sh->unit_base[nb + 2] = 0;
	info->ii_BrokenHotChain = true;
	if (!sift_par_launch(ldr, "sift_col", index, nworkers, NULL))
		return NULL;
	sift_colb_init_meta(index);
	sh->nlaunched = ldr->pcxt->nworkers_launched;
	sift_colp_gate_open(&sh->gate);
	IndexBuildResult *res = palloc0(sizeof(IndexBuildResult));
	sift_build_heap_total(heap);
	pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, SIFT_COL_PHASE_SCAN);
	r3_bt_participate(sh, ldr->parts, sh->nlaunched, heap, index, info, ldr->snapshot);
	sift_par_wait(ldr);
	sift_colb_scan_report(index, &sh->scan);
	pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, SIFT_COL_PHASE_WRITE);
	res->heap_tuples = sh->gate.reltuples;
	res->index_tuples = sh->gate.indexed;
#ifdef SIFT_TESTING
	sift_test_col_workers = sh->nlaunched;
#endif
	int nsegs;
	SiftSegEntry *segs = sift_colp_collect(ldr->parts, sh->segcap, sh->nlaunched + 1, &nsegs);
	sift_par_end(ldr);
	sift_colb_publish(index, segs, nsegs, !info->ii_Concurrent && sift_col_track_on(index));
	return res;
}
SiftStatus sift_r3_bld_btree_worker_exec(void *seg, void *toc, SiftErrBuf *eb) {
	CF_TRY(eb,
		(void) seg;
		SiftParWorker w;
		sift_par_worker_begin(&w, (shm_toc *) toc);
		sift_colp_gate_await(&((BtShared *) w.shared)->gate);
		r3_bt_participate(w.shared, w.parts, ParallelWorkerNumber, w.heap, w.index, w.info, w.snapshot);
		sift_par_worker_end(&w);
	);
}
PGDLLEXPORT void sift_col_btree_worker(dsm_segment *seg, shm_toc *toc);
typedef struct FromOld {
	SiftSegEntry *in;
	int n, nbuffers;
	SiftSegEntry *buffers;
} FromOld;
struct ColOld {
	Relation view;
	FromOld from;
	const char *why;
	uint64 rows;
	BlockNumber blocks;
};
typedef struct ClsVer {
	ItemPointerData self, next;
	RelFileNumber file;
	Oid space;
} ClsVer;
static bool r3_replaced_locator(Relation index, RelFileLocator *loc) {
	Relation cr = table_open(RelationRelationId, AccessShareLock);
	ScanKeyData k;
	SysScanDesc sc;
	HeapTuple tp;
	List *vers = NIL;
	ClsVer *cur = NULL, *prev;
	ScanKeyInit(&k, Anum_pg_class_oid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(index)));
	sc = systable_beginscan(cr, ClassOidIndexId, true, SnapshotAny, 1, &k);
	while (HeapTupleIsValid(tp = systable_getnext(sc))) {
		Form_pg_class f = (Form_pg_class) GETSTRUCT(tp);
		ClsVer *v = palloc(sizeof(ClsVer));
		*v = (ClsVer){tp->t_self, tp->t_data->t_ctid, f->relfilenode, f->reltablespace};
		vers = lappend(vers, v);
		if (ItemPointerEquals(&v->self, &v->next))
			cur = v;
	}
	systable_endscan(sc);
	table_close(cr, AccessShareLock);
	SIFT_INVARIANT(cur != NULL && cur->file == index->rd_locator.relNumber, "sift: no current pg_class row names the file of index %u", RelationGetRelid(index));
	for (;;) {
		prev = NULL;
		foreach_ptr (ClsVer, v, vers)
			if (ItemPointerEquals(&v->next, &cur->self) && !ItemPointerEquals(&v->self, &cur->self)) {
				prev = v;
				break;
			}
		if (prev != NULL && prev->file == cur->file)
			cur = prev;
		else
			break;
	}
	if (prev == NULL)
		return false;
	*loc = (RelFileLocator) {.spcOid = prev->space != InvalidOid ? prev->space : MyDatabaseTableSpace, .dbOid = MyDatabaseId, .relNumber = prev->file};
	return true;
}
static bool r3_old_same_leaves(const SiftColSchema *a, const SiftColSchema *b, void *vp) { return sift_cschema_same_leaves(a, b, RelationGetDescr((Relation) vp)); }
static bool r3_old_xstamp_ok(const SiftSegEntry *in, int n) { return TransactionIdIsNormal(sift_xstamp_inputs(in, n).next); }
static SiftStatus r3_ob_fill_begin(void *idx, MemoryContext cx, uint64 br, void **out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_conn_fill_begin((Relation) idx, cx, br)); }
static SiftStatus r3_ob_fill_end(void *fl, SiftErrBuf *eb) { CF_TRY(eb, sift_conn_fill_end((SiftColFill *) fl)); }
static void r3_ob_set_xstamp(SiftSegEntry *e, const void *xw) { sift_seg_set_xstamp(e, sift_xstamp_make((SiftXWait *) xw)); }
ColOld *colb_old_open(Relation heap, Relation index, IndexInfo *info) {
#ifdef SIFT_TESTING
	sift_test_col_from_index_used = 0;
	if (sift_test_col_from_index_off)
		return NULL;
#endif
	RelFileLocator loc;
	if (info->ii_Concurrent || !ReindexIsProcessingIndex(RelationGetRelid(index)) || !(index->rd_index->indisvalid && index->rd_index->indisready && index->rd_index->indislive) ||
		heap->rd_createSubid != InvalidSubTransactionId || heap->rd_newRelfilelocatorSubid != InvalidSubTransactionId || !r3_replaced_locator(index, &loc)) return NULL;
	Relation view = sift_col_rel_file_view(index, &loc);
	ColOld *o = palloc0(sizeof(ColOld));
	o->view = view;
	const SiftColRel *r = sift_col_rel_private(index, CurrentMemoryContext);
	if ((o->why = sift_rs_bld_new_layout_refusal(sift_col_format_minor, r->nscope, r->f1->nconn)) == NULL) {
		SiftMetaPeek pk = sift_meta_peek_format(view);
		if (sift_index_quarantined(view))
			o->why = "the index is out of service";
		else if (pk.status != SIFT_FMT_KNOWN || pk.major != SIFT_FORMAT_MAJOR)
			o->why = "the replaced index is not Format 1";
		else {
			SiftDirSnapshot *snap = sift_col_dir_read(view, false);
			MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_col from-index check", ALLOCSET_SMALL_SIZES), seg_cx = sift_mem_allocset_create(cx, "sift_col from-index check segment");
			const char *why = NULL;
			FromOld *f = &o->from;
			f->in = palloc(Max(snap->nsegs, 1) * sizeof(SiftSegEntry));
			f->buffers = palloc(Max(snap->nsegs, 1) * sizeof(SiftSegEntry));
			CF_CALL(view, sift_rs_colb_old_check_segs(view, r->schema, seg_cx, snap->segs, snap->nsegs, r->track, sift_col_key_cut(r), r->f1->cut, r->f1->ncut, ReadNextTransactionId(), r3_old_same_leaves, r3_old_xstamp_ok, f->in, &f->n, f->buffers, &f->nbuffers, &o->rows, &why, &_sift_eb));
			MemoryContextDelete(cx);
			sift_dir_free(snap);
			o->why = why;
		}
	}
	o->blocks = RelationGetNumberOfBlocks(view);
	return o;
}
void colb_old_close(ColOld *o) { sift_col_rel_file_view_close(o->view); }
IndexBuildResult *colb_old_build(Relation heap, Relation index, ColOld *o) {
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_col from-index", ALLOCSET_DEFAULT_SIZES), caller = MemoryContextSwitchTo(cx);
	SiftMemTracker mt;
	sift_mem_init_sub(&mt, "col_from_index", cx, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	const SiftColRel *r = sift_col_rel_private(index, cx);
	FromOld *f = &o->from;
#ifdef SIFT_TESTING
	if (sift_test_col_from_index_mutant == 1)
		f->nbuffers = 0;
#endif
	SiftSegEntry *in = palloc((f->n + f->nbuffers) * sizeof(SiftSegEntry)), *out;
	memcpy(in, f->in, f->n * sizeof(SiftSegEntry));
	int nin = f->n, nout = 0, nrel = 0;
	SiftWriteTarget *wt = NULL;
	SiftExtent *rel = NULL;
	double rows = 0;
	sift_colb_init_meta(index);
	if (f->nbuffers > 0) {
		wt = sift_wt_begin(index, SIFT_WRITE_SHARED);
		CF_CALL(index, sift_rs_colb_old_build_bufs(index, o->view, wt, cx, r->schema, r->f1->policy, &r->f1->pagg, r->f1->cut, r->f1->ncut, sift_col_key_cut(r), r->track, f->buffers, f->nbuffers, in, &nin, r3_ob_fill_begin, r3_ob_fill_end, sift_colk_run_rows, r3_ob_set_xstamp, &rel, &nrel, &_sift_eb));
	}
	out = sift_col_merge_from(index, o->view, in, nin, f->n, &nout);
	if (wt != NULL) {
		sift_wt_release(wt, rel, nrel);
		sift_wt_finish(wt);
	}
	for (int i = 0; i < nin; i++)
		rows += in[i].ndocs;
	sift_colb_publish(index, out, nout, false);
	IndexBuildResult *res = MemoryContextAllocZero(caller, sizeof(IndexBuildResult));
	res->index_tuples = rows;
	res->heap_tuples = heap->rd_rel->reltuples >= 0 ? heap->rd_rel->reltuples : rows;
	sift_mem_assert_within(&mt);
	MemoryContextSwitchTo(caller);
	MemoryContextDelete(cx);
#ifdef SIFT_TESTING
	sift_test_col_from_index_used = 1;
#endif
	return res;
}
static uint64 f64_bits(double v) {
	uint64 u;
	memcpy(&u, &v, sizeof(u));
	return u;
}
SiftStatus sift_cpg_bt_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
		case 0: {
			Relation heap = c->p[0], index = c->p[1];
			IndexInfo *info = c->p[2];
			MemoryContext caller = CurrentMemoryContext;
			MemoryContext pcx = AllocSetContextCreate(caller, "sift_col build choose", ALLOCSET_SMALL_SIZES);
			bool par = info->ii_ParallelWorkers > 0 && sift_scope_specs(index) == NULL;
			bool early = c->b[0] || sift_col_journal_empty;
			c->p[3] = pcx;
			c->p[4] = caller;
			c->i[0] = par ? 1 + Min(info->ii_ParallelWorkers, SIFT_COL_BTREE_WORKERS) : 1;
			c->b[1] = early;
			c->b[2] = sift_col_key_cut(sift_col_rel(index));
			if (!early) {
				BlockNumber pages;
				double tuples, avf;
				int ords;
				uint64 rows;
				table_relation_estimate_size(heap, NULL, &pages, &tuples, &avf);
				rows = (uint64)tuples;
				c->u[0] = RelationGetNumberOfBlocks(heap);
				c->u[1] = rows;
				c->i[1] = rows > (uint64)sift_limit(eset_rows, SIFT_ESET_ROWS) ? sift_colw_entry_leaves(&sift_col_rel(index)->f1->pagg, sift_col_rel(index)->schema->ncols, &ords) : 0;
				MemoryContextSwitchTo(pcx);
			}
			break;
		}
		case 1: {
			Relation heap = c->p[0], index = c->p[1];
			ColOld *old = colb_old_open(heap, index, c->p[2]);
			c->p[3] = old;
			if (old != NULL) {
				c->u[0] = old->rows;
				c->u[1] = old->blocks;
				c->p[4] = (void *)old->why;
				if (old->why == NULL)
					c->d[0] = colb_seq_us(old->view);
				else
					elog(DEBUG1, "sift_col index \"%s\" is built from the heap: %s", RelationGetRelationName(index), old->why);
			}
			break;
		}
		case 2: {
			Relation heap = c->p[0], index = c->p[1];
			IndexInfo *info = c->p[2];
			c->p[4] = NULL;
			c->p[5] = NULL;
			c->b[0] = false;
			c->b[1] = false;
			if (colb_spill_leaf_of(sift_col_rel(index), c->u[0], c->u[1], (Size)c->u[2]) >= 0) {
				StringInfoData nm;
				BtPricing price = {.old_us = c->d[0], .heap_floor_us = c->d[1]};
				BtPlan *bt;
				initStringInfo(&nm);
				bt = colb_btree_best(heap, index, info, colb_btree_candidates(index, heap, info), c->u[1], (int)c->i[0], c->p[3], &nm, &price);
				if (bt != NULL) {
					c->p[4] = bt;
					c->p[5] = nm.data;
					c->b[0] = price.files_priced;
					if (price.files_priced) {
						double al = 0;
						c->b[1] = !colb_spill_fits(bt->spool_mb * 1048576.0, &al);
						c->u[3] = f64_bits(al / 1048576.0);
					}
				}
			}
			break;
		}
		case 3: {
			const BtPlan *bt = c->p[0];
			c->p[1] = (void *)bt->name;
			c->u[0] = f64_bits(bt->reads);
			c->u[1] = f64_bits(bt->random_reads);
			c->u[2] = f64_bits(bt->cost.random_us);
			c->u[3] = f64_bits(bt->btree_us);
			c->u[4] = f64_bits(bt->break_even_us);
			c->b[0] = bt->cost.measured;
			c->d[0] = bt->spool_us;
			c->d[1] = bt->spool_mb;
			break;
		}
		case 4: {
			const char *nm = sift_col_final_name(c->p[0]);
			const char *det = c->p[1], *bt_name = c->p[2];
			int src = (int)c->i[0];
			if (src == COLB_OLD)
				ereport(NOTICE, (errmsg("sift_col index \"%s\": rows taken from the index it replaces, no heap read and no row files", nm), errdetail("%s", det), errhint("SET sift.col_build_source = heap reads the heap, as releases before 5.1 did.")));
			else if (src == COLB_BTREE && c->b[0])
				ereport(NOTICE, (errmsg("sift_col index \"%s\": no room for the key ranges' files, heap read through the btree \"%s\"", nm, bt_name), errdetail("The key ranges need about %.0f MB of temporary files, %.0f MB are allowed. %s", c->d[0], c->d[1], det), errhint("SET sift.col_build_source = heap reads the heap, as releases before 5.1 did.")));
			else if (src == COLB_BTREE)
				ereport(NOTICE, (errmsg("sift_col index \"%s\": heap read through the btree \"%s\" in key order, no row files", nm, bt_name), errdetail("%s", det), errhint("SET sift.col_build_source = heap reads the heap, as releases before 5.1 did.")));
			else
				ereport(NOTICE, (errmsg("sift_col index \"%s\": the heap is read, which costs less than the other sources of rows", nm), errdetail("%s", det), errhint("SET sift.col_build_source = heap reads the heap, as releases before 5.1 did.")));
			break;
		}
		case 5: {
			SiftMemTracker mt;
			MemoryContextSwitchTo(c->p[0]);
			sift_mem_init_sub(&mt, "col_build_choose", c->p[1], false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
			sift_mem_assert_within(&mt);
			break;
		}
		case 6:
			if (c->p[0] != NULL)
				colb_old_close(c->p[0]);
			MemoryContextDelete(c->p[1]);
			break;
		case 7:
			c->p[3] = colb_old_build(c->p[0], c->p[1], c->p[2]);
			break;
		case 8:
			c->p[4] = colb_btree_build_par(c->p[0], c->p[1], c->p[2], c->p[3], (int)c->i[0]);
			break;
		default:
			break;
		}
	);
}
double colb_seq_us(Relation rel) {
#ifdef SIFT_TESTING
	if (sift_test_col_pick_seq_us >= 0)
		return sift_test_col_pick_seq_us;
#endif
	return sift_rs_bld_clamp_us(r3_seq_probe_us(rel));
}
