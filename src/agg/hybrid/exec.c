/*
 * agg/hybrid/exec.c - the executor of Sift Hybrid Scan, over a sift_col index or a sift_table (its store scan decides visibility: no heap vet). Direction A: the store scan fills a bridge,
 * the ranked search of the text index reads only what the bridge holds, and each row is fetched from the heap for its tuple. Direction B: the ranked search streams hits in score order
 * into chunks of a bridge; the store scan keeps the rows of each chunk, with the columns the query reads decoded from the store (no heap fetch), and the rows leave by score (a scan that
 * is neither ranked nor reads a score takes the matches in heap order, with no search). A column the store does not hold, or a qual it did not decide for the values it got, is read from
 * the heap for the rows that survive. The steps it shares with Sift Hybrid Aggregate are in hybrid_store.c.
 *
 * check-memory: allow-allocs every array here follows one chunk of hits or one batch of rows, which the byte budget of the bridge and the granule bound
 */
#include "postgres.h"

#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "commands/explain.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/memutils.h"
#include "utils/ruleutils.h"
#include "utils/snapmgr.h"
#include "utils/uuid.h"
#include "port/pg_bitutils.h"

#include "agg/engine.h"
#include "agg/budget.h"
#include "agg/cscan.h"
#include "agg/hybrid/state.h"
#include "core/sift.h"
#include "core/memtrack.h"
#include "core/float4.h"

/* The value of row r of a leaf as a datum of the column's type, in the current memory context; false for a row whose value the leaf did not keep */
static bool
view_datum(const HybridCol *col, const ColView *cv, int r, Datum *out, bool *isnull)
{
	*isnull = cv->isnull != NULL && cv->isnull[r];
	if (*isnull)
	{
		*out = (Datum) 0;
		return cv->tag == NULL || cv->tag[r] == 0;
	}
	switch (col->typid)
	{
		case BOOLOID:
			*out = BoolGetDatum(cv->i[r] != 0);
			break;
		case INT2OID:
			*out = Int16GetDatum((int16) cv->i[r]);
			break;
		case INT4OID:
			*out = Int32GetDatum((int32) cv->i[r]);
			break;
		case DATEOID:
			*out = DateADTGetDatum((DateADT) cv->i[r]);
			break;
		case NUMERICOID:
			{
				int64		v = cv->i[r];

				*out = sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) v,.hi = v < 0 ? -1 : 0}, col->scale);
				break;
			}
		case FLOAT4OID:
			*out = sift_f4_datum(cv->f[r]);
			break;
		case FLOAT8OID:
			*out = Float8GetDatum(cv->f[r]);
			break;
		case TEXTOID:
		case VARCHAROID:
			*out = PointerGetDatum(cstring_to_text_with_len(cv->s[r], (int) cv->slen[r]));
			break;
		case UUIDOID:
			{
				pg_uuid_t  *u = palloc(UUID_LEN);

				memcpy(u->data, cv->s[r], UUID_LEN);
				*out = UUIDPGetDatum(u);
			}
			break;
		case TEXTARRAYOID:
		case INT4ARRAYOID:
		case INT8ARRAYOID:
			{
				void	   *img = palloc(cv->slen[r]);

				memcpy(img, cv->s[r], cv->slen[r]);
				*out = PointerGetDatum(img);
			}
			break;
		default:
			*out = Int64GetDatum(cv->i[r]);
	}
	return true;
}

static Size
row_var_bytes(const HybridState *st, const SiftHybridBatch *b, int r)
{
	const ColView *views = b->cols;
	Size		bytes = 0;

	for (int c = 0; c < st->ncols; c++)
	{
		const HybridCol *col = &st->col[c];
		const ColView *cv;

		if (col->kind != HC_VAR)
			continue;
		cv = &views[col->leaf];
		if (cv->isnull != NULL && cv->isnull[r])
			continue;
		switch (col->typid)
		{
			case TEXTOID:
			case VARCHAROID:
				bytes += MAXALIGN(cv->slen[r] + VARHDRSZ) + 16;
				break;
			case TEXTARRAYOID:
			case INT4ARRAYOID:
			case INT8ARRAYOID:
				bytes += MAXALIGN(cv->slen[r]) + 16;
				break;
			case UUIDOID:
				bytes += MAXALIGN(UUID_LEN) + 16;
				break;
			case NUMERICOID:
				bytes += 48;
				break;
			default:
				break;
		}
	}
	return bytes;
}

static void
keep_row(HybridState *st, const SiftHybridBatch *b, int r)
{
	const ColView *views = b->cols;
	const Size	budget = (Size) Max(work_mem, 1) * 1024 / 2;
	const Size	rows_budget = Max(budget, (Size) 64 * 1024);
	HybridRow  *row;
	Size		vbytes;

	if (st->nrows == st->rows_cap)
	{
		const int64 max_rows = (int64) Max(rows_budget / sizeof(HybridRow), 64);
		int64		next_cap = Max((int64) 64, 2 * st->rows_cap);

		if (st->rows_cap < max_rows && next_cap > max_rows)
			next_cap = max_rows;
		else if (next_cap > max_rows)
			next_cap = st->rows_cap + 64;
		st->rows_cap = next_cap;
		/* check-memory: allow bounded to one chunk of hits under work_mem */
		SIFT_REGROW_HUGE_IN(st->cxt, st->rows, (Size) st->rows_cap * sizeof(HybridRow));
	}
	row = &st->rows[st->nrows++];
	row->key = b->tid[r];
	row->score = b->score ? b->score[r] : 0;
	row->need_heap = st->fetch_heap || st->chunk_full || (b->maybe != NULL && (b->maybe[r / 64] >> (r % 64) & 1));
	if (row->need_heap)
		return;
	if (st->nrows > st->vals_cap)
	{
		int64		next_cap = (int64) pg_nextpower2_64((uint64) st->nrows);
		Size		cap = (Size) next_cap * (Size) st->ncols;
		Size		need = cap * (sizeof(Datum) + sizeof(bool));
		/* check-complexity: allow mem-alloc-hot: checked only when doubling vals_cap, not per row */
		Size		used = MemoryContextMemAllocated(st->chunk_cxt, false);
		Size		old_vals = (Size) st->vals_cap * (Size) st->ncols * sizeof(Datum);
		Size		old_nulls = (Size) st->vals_cap * (Size) st->ncols * sizeof(bool);
		Size		reclaim = (old_vals > SIFT_MEM_INIT_BLOCK ? old_vals : 0) + (old_nulls > SIFT_MEM_INIT_BLOCK ? old_nulls : 0);
		Size		proj = (used > reclaim ? used - reclaim : 0) + need;

		st->chunk_bytes = used;
		if (proj > budget)
		{
			row->need_heap = true;
			st->chunk_full = true;
			return;
		}
		st->vals_cap = next_cap;
		/* check-memory: allow bounded by pre-grow check against work_mem / 2 */
		SIFT_REGROW_HUGE_IN(st->chunk_cxt, st->vals, cap * sizeof(Datum));
		/* check-memory: allow bounded by pre-grow check against work_mem / 2 */
		SIFT_REGROW_HUGE_IN(st->chunk_cxt, st->nulls, cap * sizeof(bool));
		st->chunk_bytes = proj;
	}
	vbytes = row_var_bytes(st, b, r);
	if (vbytes > 0 && st->chunk_bytes + vbytes > budget)
	{
		row->need_heap = true;
		if (st->chunk_bytes >= budget || vbytes <= budget)
			st->chunk_full = true;
		return;
	}
	row->value_at = (Size) (st->nrows - 1) * st->ncols;
	for (int c = 0; c < st->ncols; c++)
		if (st->col[c].kind == HC_VAR)
		{
			MemoryContext old = MemoryContextSwitchTo(st->chunk_cxt);

			row->need_heap |= !view_datum(&st->col[c], &views[st->col[c].leaf], r, &st->vals[row->value_at + c], &st->nulls[row->value_at + c]);
			MemoryContextSwitchTo(old);
		}
	st->chunk_bytes += vbytes;
}

/* the values of the chunk's rows take the other half of work_mem: past it a row is read from the heap (exact check every 64 rows, wide rows checked per row) */
static void
row_sink(void *arg, const SiftHybridBatch *b)
{
	HybridState *st = arg;
	const Size	budget = (Size) Max(work_mem, 1) * 1024 / 2;

	if (b->sel != NULL)
	{
		if (b->sel->kind == SIFT_GSEL_EMPTY)
			return;
		if (b->sel->kind == SIFT_GSEL_SPARSE_SELECTED)
		{
			if (!st->chunk_full)
			{
				/* check-complexity: allow mem-alloc-hot: once per sparse granule batch */
				st->chunk_bytes = MemoryContextMemAllocated(st->chunk_cxt, false);
				st->chunk_full = st->chunk_bytes > budget;
			}
			for (uint32 i = 0; i < b->sel->nselected; i++)
				keep_row(st, b, (int) b->sel->offsets[i]);
			return;
		}
	}
	for (int r = 0; r < b->n; r++)
	{
		if ((r & 63) == 0 && !st->chunk_full)
		{
			/* check-complexity: allow mem-alloc-hot: a stride of 64 rows over a context of no children */
			st->chunk_bytes = MemoryContextMemAllocated(st->chunk_cxt, false);
			st->chunk_full = st->chunk_bytes > budget;
		}
		if (b->live[r / 64] >> (r % 64) & 1)
			keep_row(st, b, r);
	}
}

static int
row_cmp(const void *a, const void *b)
{
	const HybridRow *x = a,
			   *y = b;

	return x->score > y->score ? -1 : x->score < y->score ? 1 : x->key < y->key ? -1 : x->key > y->key;
}

/* The next match of the page in heap order, taken off the page from the word on */
bool
sift_match_page_next(SiftPageMatch *pm, int *word, SiftKey *key)
{
	for (; *word < SIFT_OFFMASK_WORDS; (*word)++)
	{
		const uint64 m = pm->offmask[*word];
		ItemPointerData tid;

		if (m == 0)
			continue;
		pm->offmask[*word] &= m - 1;
		ItemPointerSet(&tid, pm->blk, *word * 64 + __builtin_ctzll(m) + 1);
		*key = sift_f2_tid(&tid);
		return true;
	}
	return false;
}

/* The next match of the iteration in heap order, which carries no score */
bool
sift_match_keys_next(void *arg, SiftKey *key, float4 *score)
{
	SiftMatchKeys *mk = arg;

	*score = 0;
	while (!sift_match_page_next(&mk->pm, &mk->word, key))
	{
		if (!sift_iter_next(mk->it, &mk->pm))
			return false;
		mk->word = 0;
	}
	return true;
}

/* The next whole page of unscored matches from the iterator */
bool
sift_match_pages_next(void *arg, BlockNumber *blk, uint64 *offmask)
{
	SiftMatchKeys *mk = arg;

	if (!sift_iter_next(mk->it, &mk->pm))
		return false;
	*blk = mk->pm.blk;
	memcpy(offmask, mk->pm.offmask, sizeof(mk->pm.offmask));
	return true;
}

static bool
next_chunk(HybridState *st)
{
	if (st->matches.it)
	{
		if (sift_plan_recheck_needed(st->plan))
			return sift_hybrid_b_chunk(st->run, sift_hybrid_next_candidate, st, false);
		return sift_hybrid_b_chunk_pages(st->run, sift_match_pages_next, &st->matches);
	}
	return sift_hybrid_b_chunk(st->run, sift_hybrid_next_hit, st, st->scored);
}

static void
fill_chunk(HybridState *st)
{
	const Size	rows_budget = Max((Size) Max(work_mem, 1) * 1024 / 2, (Size) 64 * 1024);

	MemoryContextReset(st->chunk_cxt);
	if (st->rows != NULL && (Size) st->rows_cap * sizeof(HybridRow) > rows_budget)
	{
		pfree(st->rows);
		st->rows = NULL;
		st->rows_cap = 0;
	}
	st->nrows = st->pos = 0;
	st->vals_cap = 0;
	st->vals = NULL;
	st->nulls = NULL;
	st->chunk_bytes = 0;
	st->chunk_full = false;
	while (st->nrows == 0 && !st->chunks_done)
	{
		if (!next_chunk(st))
		{
			st->chunks_done = true;
			break;
		}
		sift_hybrid_b_emit(st->run, row_sink, st);
		if (st->rank && st->ranked)
			sift_rank_feedback(st->rank, st->run->stats.bridge_tids, st->run->stats.rows_emitted, st->k);
	}
	if (st->ranked)
		qsort(st->rows, st->nrows, sizeof(HybridRow), row_cmp);
}

/* The types the store of a sift_table hands back, and those a sift_col does from a leaf that keeps the value (an array image the index left out is NULL in the leaf) */
static bool
usable_output(const HybridState *st, const HybridCol *c)
{
	const Oid	typid = c->typid;

	if (st->is_table)
		return typid == BOOLOID || typid == INT2OID || typid == INT4OID || typid == INT8OID || typid == DATEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID;
	if (sift_col_rel(st->store_index)->schema->cols[c->leaf].flags & (SIFT_COLD_NOIMAGE | SIFT_COLD_LOSSY))
		return false;
	return sift_hybrid_type_usable(typid) || typid == TEXTARRAYOID || typid == INT4ARRAYOID || typid == INT8ARRAYOID;
}

static void
setup_columns(HybridState *st, CustomScan *cs)
{
	int			n = 0;

	st->ncols = list_length(cs->custom_scan_tlist);
	st->col = palloc0(st->ncols * sizeof(HybridCol));
	st->leaves = palloc(st->ncols * sizeof(int));
	st->covered = true;
	foreach_node(TargetEntry, te, cs->custom_scan_tlist)
	{
		HybridCol  *c = &st->col[n++];
		bool		is_max;

		if (IsA(te->expr, Var))
		{
			Var		   *v = (Var *) te->expr;

			c->kind = v->varattno == SelfItemPointerAttributeNumber ? HC_CTID : HC_VAR;
			c->attno = v->varattno;
			c->typid = v->vartype;
			c->leaf = -1;
			if (c->kind == HC_VAR)
			{
				if (st->is_table)
					c->leaf = st->tsch.att_first[c->attno];
				else
					for (int i = 0; i < st->store_index->rd_index->indnatts; i++)
						if (st->store_index->rd_index->indkey.values[i] == c->attno)
							c->leaf = sift_col_rel(st->store_index)->first[i + 1];
				if (!st->is_table && c->leaf >= 0 && c->typid == NUMERICOID)
				{
					const SiftColDef *def = &sift_col_rel(st->store_index)->schema->cols[c->leaf];

					if (sift_hybrid_numeric_stored(st->store_index, def))
					{
						c->scale = def->scale;
						st->leaves[st->nleaves++] = c->leaf;
						continue;
					}
				}
				if (c->leaf >= 0 && usable_output(st, c))
					st->leaves[st->nleaves++] = c->leaf;
				else
					st->covered = false;
			}
		}
		else
		{
			SIFT_INVARIANT(sift_is_score_expr((Node *) te->expr, cs->scan.scanrelid, &is_max) && !is_max, "sift: the hybrid scan outputs scores only");
			c->kind = HC_SCORE;
			st->scored = true;
		}
	}
}

static void
hybrid_begin(CustomScanState *node, EState *estate, int eflags)
{
	HybridState *st = (HybridState *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;

	sift_hybrid_open(st, cs, estate, node->ss.ss_currentRelation);
	setup_columns(st, cs);
}

/* B without a score to read or an order to give: the matches in heap order, with no search, unless the plan needs the text of a hit (a phrase) */
void
sift_hybrid_unscored_plan(HybridState *st)
{
	SiftPlan   *scored = st->plan;

	st->plan = sift_plan_bind(st->ist, st->bound_queries, st->nqueries, 0);
	if (sift_plan_recheck_needed(st->plan))
		st->plan = scored;
}

static void store_row(HybridState *st, TupleTableSlot *slot, const HybridRow *row, ItemPointer tid, float4 score);

static bool
or_columnar_row(HybridState *st, const SiftHybridBatch *b, int r, TupleTableSlot *slot, ItemPointer tid)
{
	if (b->maybe && (b->maybe[r / 64] >> (r % 64) & 1))
		return false;
	st->out_tid = *tid;
	for (int c = 0; c < st->ncols; c++)
	{
		const HybridCol *col = &st->col[c];

		if (col->kind == HC_CTID)
		{
			slot->tts_values[c] = PointerGetDatum(&st->out_tid);
			slot->tts_isnull[c] = false;
		}
		else if (!view_datum(col, &((const ColView *) b->cols)[col->leaf], r, &slot->tts_values[c], &slot->tts_isnull[c]))
			return false;
	}
	ExecStoreVirtualTuple(slot);
	return true;
}

static bool
row_live(const SiftHybridBatch *b, int r)
{
	return b->live == NULL || (b->live[r / 64] >> (r % 64) & 1);
}

/* The live rows whose page the map has all-visible; the store is asked once, after the map was read for every row, whether what it said holds for the batch */
static uint64 *
vm_rows(HybridState *st, const SiftHybridBatch *b)
{
	const int	words = Max((b->n + 63) / 64, 1);
	uint64	   *vis = palloc0(words * sizeof(uint64));

	if (!IsMVCCSnapshot(st->css.ss.ps.state->es_snapshot))
		return vis;
	for (int r = 0; r < b->n; r++)
	{
		ItemPointerData tid = sift_hybrid_tid_of(b->tid[r]);

		if (row_live(b, r) && VM_ALL_VISIBLE(st->heap, ItemPointerGetBlockNumber(&tid), &st->vmbuf))
			vis[r / 64] |= UINT64_C(1) << (r % 64);
	}
	if (b->vm_trusted != NULL && !b->vm_trusted(b->vm_arg))
		memset(vis, 0, words * sizeof(uint64));
	return vis;
}

static void
or_sink(void *arg, const SiftHybridBatch *b)
{
	HybridState *st = arg;
	TupleTableSlot *slot = st->css.ss.ss_ScanTupleSlot;
	MemoryContext old = MemoryContextSwitchTo(st->chunk_cxt);
	const bool	columnar = b->cols != NULL && st->covered && st->exact_quals;
	const uint64 *vis = columnar && !b->exact_vis ? vm_rows(st, b) : NULL;

	for (int r = 0; r < b->n; r++)
	{
		ItemPointerData tid;

		if (!row_live(b, r))
			continue;
		tid = sift_hybrid_tid_of(b->tid[r]);
		ExecClearTuple(slot);
		if (!columnar || (vis != NULL && !(vis[r / 64] >> (r % 64) & 1)) || !or_columnar_row(st, b, r, slot, &tid))
		{
			if (!sift_hybrid_heap_check(st, b->tid[r], true))
				continue;
			tid = st->fetched_tid;
			store_row(st, slot, NULL, &tid, 0);
		}
		tuplestore_puttupleslot(st->or_rows, slot);
		sift_hybrid_or_remember(st, sift_f2_tid(&tid));
	}
	ExecClearTuple(slot);
	MemoryContextSwitchTo(old);
	MemoryContextReset(st->chunk_cxt);
}

static void
start_or(HybridState *st)
{
	EState	   *estate = st->css.ss.ps.state;
	MemoryContext old = MemoryContextSwitchTo(st->cxt);

	if (sift_hybrid_bind(st))
	{
		sift_vis_begin(&st->vis, st->heap, estate->es_snapshot, st->text_index, sift_plan_dir_version(st->plan));
		st->vis_open = true;
		st->or_rows = tuplestore_begin_heap(false, false, Max(64, work_mem / 2));
		st->or_slot = MakeSingleTupleTableSlot(st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, &TTSOpsMinimalTuple);
		st->or_taken_max = sift_u64set_cap_from_work_mem(4, 1024);
		sift_u64set_init(&st->or_taken, 0);
		st->scan_columns = st->covered;
		if (!st->or_col_empty)
			st->store.scan_quals(st->store.arg, or_sink, st);
		sift_hybrid_unscored_plan(st);
		if (sift_plan_recheck_needed(st->plan))
			st->rank = sift_rank_begin(st->plan, 0, sift_hybrid_verify_rest, st);
		else
			st->matches.it = sift_iter_begin(st->plan);
	}
	MemoryContextSwitchTo(old);
}

static void
start_directed(HybridState *st)
{
	MemoryContext old = MemoryContextSwitchTo(st->cxt);
	bool		a;

	if (!sift_hybrid_bind(st))
	{
		MemoryContextSwitchTo(old);
		return;
	}
	if (st->par.sh != NULL)
	{
		st->dir = SIFT_HYB_BM25_TO_COL;
		st->resolved = true;
		st->point = false;
		st->fetch_heap = !st->covered || !st->exact_quals;
		st->store.exact_quals = st->exact_quals;
		st->run = sift_hybrid_begin(st->cxt, SIFT_HYB_BM25_TO_COL, &st->store, (Size) work_mem * 1024 / 2, sift_hybrid_heap_check, st);
		sift_hybrid_open_visibility(st);
		sift_hybrid_set_batch_check(st->run, sift_hybrid_visible_batch);
		st->matches.it = sift_iter_begin(st->plan);
		st->matches.word = SIFT_OFFMASK_WORDS;
		sift_iter_ranges(st->matches.it, sift_par_next_range, &st->par);
		MemoryContextSwitchTo(old);
		return;
	}
	if (!sift_hybrid_runtime_route(st, false))
	{
		MemoryContextSwitchTo(old);
		return;
	}
	a = st->dir == SIFT_HYB_COL_TO_BM25;
	st->point = !a && sift_plan_docs(st->plan) <= SIFT_TIDB_POINT_MAX;
	st->fetch_heap = !st->covered || !st->exact_quals;
	st->store.exact_quals = st->exact_quals;
	if (!a && !st->point && !st->ranked && !st->scored)
		sift_hybrid_unscored_plan(st);
	st->run = sift_hybrid_begin(st->cxt, st->dir, &st->store, (Size) work_mem * 1024 / 2, sift_hybrid_heap_check, st);
	if (a)
	{
		st->bridge = sift_hybrid_a_bridge(st->run, false, false);
		if (!st->run->stats.empty)
		{
			sift_hybrid_bind_candidates(st, st->bridge, st->ranked || st->scored);
			sift_hybrid_open_visibility(st);
			if (st->ranked || st->scored)
			{
				st->rank = sift_rank_begin(st->plan, st->k, sift_hybrid_verify_a, st);
				if (st->ties)
					sift_rank_ties(st->rank);
			}
		}
	}
	else
	{
		sift_hybrid_open_visibility(st);
		sift_hybrid_set_limit(st->run, st->ranked ? st->k : 0);
		sift_hybrid_set_batch_check(st->run, sift_hybrid_visible_batch);
		if (st->point || st->ranked || st->scored || sift_plan_recheck_needed(st->plan))
			st->rank = sift_rank_begin(st->plan, st->k, st->point ? sift_hybrid_verify_point : sift_hybrid_verify_b, st);
		else
			st->matches.it = sift_iter_begin(st->plan);
	}
	MemoryContextSwitchTo(old);
}

static void
start_scan(HybridState *st)
{
	if (st->dir == SIFT_HYB_OR)
		start_or(st);
	else
		start_directed(st);
}

static void
store_row(HybridState *st, TupleTableSlot *slot, const HybridRow *row, ItemPointer tid, float4 score)
{
	st->out_tid = *tid;
	for (int c = 0; c < st->ncols; c++)
	{
		if (st->col[c].kind == HC_SCORE)
			slot->tts_values[c] = sift_f4_datum(score);
		else if (st->col[c].kind == HC_CTID)
			slot->tts_values[c] = PointerGetDatum(&st->out_tid);
		else if (row)
		{
			slot->tts_values[c] = st->vals[row->value_at + c];
			slot->tts_isnull[c] = st->nulls[row->value_at + c];
			continue;
		}
		else
			slot->tts_values[c] = slot_getattr(st->heapslot, st->col[c].attno, &slot->tts_isnull[c]);
		if (st->col[c].kind != HC_VAR)
			slot->tts_isnull[c] = false;
	}
	ExecStoreVirtualTuple(slot);
}

static TupleTableSlot *
next_a(HybridState *st, TupleTableSlot *slot)
{
	ItemPointerData tid;
	float4		score;
	bool		visible;

	if (st->rank == NULL || !sift_rank_next(st->rank, &tid, &score))
		return NULL;
	visible = sift_vis_fetch(&st->vis, &tid, st->heapslot);
	SIFT_INVARIANT(visible, "sift: a hit of the hybrid scan is no longer visible");
	store_row(st, slot, NULL, &tid, score);
	return slot;
}

static TupleTableSlot *
next_a_unscored(HybridState *st, TupleTableSlot *slot)
{
	SiftKey		key;
	float4		score;

	while (sift_hybrid_next_candidate(st, &key, &score))
	{
		ItemPointerData tid = sift_hybrid_tid_of(key);

		if (sift_hybrid_verify_a(st, &tid, false, NULL) &&
			(st->fetched || sift_vis_fetch(&st->vis, &tid, st->heapslot)))
		{
			store_row(st, slot, NULL, &tid, 0);
			return slot;
		}
	}
	return NULL;
}

static TupleTableSlot *
next_b(HybridState *st, TupleTableSlot *slot)
{
	for (;;)
	{
		const HybridRow *row;
		ItemPointerData tid;

		CHECK_FOR_INTERRUPTS();
		if (st->pos == st->nrows)
			fill_chunk(st);
		if (st->pos == st->nrows)
			return NULL;
		row = &st->rows[st->pos++];
		tid = sift_hybrid_tid_of(row->key);
		if (!row->need_heap || sift_vis_fetch(&st->vis, &tid, st->heapslot))
		{
			store_row(st, slot, row->need_heap ? NULL : row, &tid, row->score);
			return slot;
		}
	}
}

static TupleTableSlot *
next_or_key(HybridState *st, TupleTableSlot *slot)
{
	if (tuplestore_gettupleslot(st->or_rows, true, false, st->or_slot))
		return ExecCopySlot(slot, st->or_slot);
	st->or_matches = true;
	return NULL;
}

static TupleTableSlot *
next_or_match(HybridState *st, TupleTableSlot *slot)
{
	SiftKey		key;
	float4		score;
	ItemPointerData tid;

	if (st->rank)
		return next_a(st, slot);
	while (sift_match_keys_next(&st->matches, &key, &score))
	{
		CHECK_FOR_INTERRUPTS();
		tid = sift_hybrid_tid_of(key);
		if (sift_hybrid_rest_row(st, &tid))
		{
			store_row(st, slot, NULL, &tid, 0);
			return slot;
		}
	}
	return NULL;
}

static TupleTableSlot *
next_or(HybridState *st, TupleTableSlot *slot)
{
	TupleTableSlot *keyed = st->or_matches ? NULL : next_or_key(st, slot);

	return keyed ? keyed : next_or_match(st, slot);
}

static TupleTableSlot *
hybrid_next(ScanState *ss)
{
	HybridState *st = (HybridState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	if (!st->started)
		start_scan(st);
	ExecClearTuple(slot);
	CHECK_FOR_INTERRUPTS();
	if (st->empty)
		return NULL;
	if (st->dir == SIFT_HYB_OR)
		return next_or(st, slot);
	if (st->dir == SIFT_HYB_COL_TO_BM25 && st->matches.it)
		return next_a_unscored(st, slot);
	return st->dir == SIFT_HYB_COL_TO_BM25 || st->point ? next_a(st, slot) : next_b(st, slot);
}

static bool
hybrid_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
hybrid_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, hybrid_next, hybrid_recheck);
}

static void
hybrid_rescan(CustomScanState *node)
{
	HybridState *st = (HybridState *) node;

	sift_hybrid_finish(st);
	MemoryContextReset(st->cxt);
	st->nrows = st->pos = st->rows_cap = 0;
	st->rows = NULL;
	st->chunk_bytes = 0;
	st->chunks_done = st->or_matches = st->or_overflow = st->chunk_full = false;
	st->granules_seen = st->granules_skipped = st->parts_skipped = st->point_verifies = 0;
	st->empty = false;
	st->point = false;
	if (st->adaptive)
	{
		st->dir = SIFT_HYB_ADAPTIVE;
		st->resolved = false;
	}
	sift_cscan_rescan(node);
}

static void
hybrid_end(CustomScanState *node)
{
	HybridState *st = (HybridState *) node;

	sift_hybrid_finish(st);
	sift_hybrid_close(st);
}

void
sift_hybrid_explain_strategy(const HybridState *st, List *ancestors, ExplainState *es)
{
	const char *strategy = sift_hybrid_dir_name(st->dir);

	if (strategy != NULL && (!st->adaptive || st->resolved))
		ExplainPropertyText("Search Strategy", strategy, es);
	if (st->adaptive)
		ExplainPropertyBool("Adaptive Strategy", true, es);
	if (st->point)
		ExplainPropertyText("Columnar Access", "Point lookup", es);
	ExplainPropertyText("Columnar Source", st->is_table ? "sift_table" : "sift_col", es);
	if (st->pushed_quals != NIL)
	{
		List	   *context = set_deparse_context_plan(es->deparse_cxt, st->css.ss.ps.plan, ancestors);
		Node	   *qual = (Node *) make_ands_explicit(st->pushed_quals);

		ExplainPropertyText("Pushed Filter", deparse_expression(qual, context, false, false), es);
	}
}

static void
hybrid_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	HybridState *st = (HybridState *) node;
	const SiftHybridStats *s = st->started && st->run ? &st->run->stats : &st->stats;

	sift_hybrid_explain_strategy(st, ancestors, es);
	if (!es->analyze)
		return;
	ExplainPropertyInteger("Candidate Row Batches", NULL, s->chunks, es);
	ExplainPropertyInteger("Candidate Tuple IDs", NULL, s->bridge_tids, es);
	ExplainPropertyInteger("Exact Candidate Pages", NULL, s->pages_exact, es);
	ExplainPropertyInteger("Lossy Candidate Pages", NULL, s->pages_lossy, es);
	ExplainPropertyInteger("Granules Skipped", NULL, s->granules_skipped, es);
	ExplainPropertyInteger("Granules Considered", NULL, s->granules_seen, es);
	if (st->parts_skipped > 0)
		ExplainPropertyInteger("Storage Parts Skipped", NULL, st->parts_skipped, es);
	ExplainPropertyInteger("Rows Probed", NULL, s->rows_probed, es);
	ExplainPropertyInteger("Rows Returned", NULL, st->point ? st->point_verifies : st->dir == SIFT_HYB_BM25_TO_COL ? s->rows_emitted : s->zero_heap_rows + s->heap_verifies, es);
	if (st->dir == SIFT_HYB_COL_TO_BM25)
	{
		ExplainPropertyBool("Candidate Point Lookup", s->point, es);
		ExplainPropertyBool("Empty Candidate Set", s->empty || st->empty, es);
		ExplainPropertyInteger("Heap Rechecks", NULL, s->heap_verifies, es);
		ExplainPropertyInteger("Lossy Candidate Rechecks", NULL, s->lossy_rechecks, es);
	}
}

static void
hybrid_prepare_shared(HybridState *st, int nworkers, bool rescan)
{
	uint32		nsb = (uint32) (((uint64) sift_vis_nblocks(st->heap) + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES);
	MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid par dir");
	MemoryContext old = MemoryContextSwitchTo(tmp);
	SiftIndexState *ist = sift_state_open(st->text_index, tmp);
	Size		len = 0;
	void	   *blob = sift_dir_export(ist->dir, &len);

	if (rescan)
		sift_par_reinit(st->par.sh, st->par.area, nworkers, nsb);
	else
		sift_par_init(st->par.sh, nworkers, nsb);
	sift_par_set_bind(st->par.sh, st->par.area, blob, len);
	sift_state_close(ist);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
}

static Size
hybrid_estimate_dsm(CustomScanState *node, ParallelContext *pcxt)
{
	return sift_par_estimate(pcxt->nworkers);
}

static void
hybrid_initialize_dsm(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	HybridState *st = (HybridState *) node;

	st->par = (SiftPar) {.sh = coordinate,.area = node->ss.ps.state->es_query_dsa};
	hybrid_prepare_shared(st, pcxt->nworkers, false);
}

static void
hybrid_reinitialize_dsm(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	HybridState *st = (HybridState *) node;

	st->par.area = node->ss.ps.state->es_query_dsa;
	hybrid_prepare_shared(st, pcxt->nworkers, true);
}

static void
hybrid_initialize_worker(CustomScanState *node, shm_toc *toc, void *coordinate)
{
	HybridState *st = (HybridState *) node;

	st->par = (SiftPar) {.sh = coordinate,.area = node->ss.ps.state->es_query_dsa};
}

static const CustomExecMethods hybrid_exec_methods = {
	.CustomName = "Sift Hybrid Scan",
	.BeginCustomScan = hybrid_begin,
	.ExecCustomScan = hybrid_exec,
	.EndCustomScan = hybrid_end,
	.ReScanCustomScan = hybrid_rescan,
	.ExplainCustomScan = hybrid_explain,
	.EstimateDSMCustomScan = hybrid_estimate_dsm,
	.InitializeDSMCustomScan = hybrid_initialize_dsm,
	.ReInitializeDSMCustomScan = hybrid_reinitialize_dsm,
	.InitializeWorkerCustomScan = hybrid_initialize_worker,
};

SIFT_CSCAN_CREATE_STATE(hybrid_create_state, HybridState, hybrid_exec_methods, NULL)

const CustomScanMethods sift_hybrid_plan_methods = {"Sift Hybrid Scan", hybrid_create_state};
