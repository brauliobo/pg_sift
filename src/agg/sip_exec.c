/*
 * agg/sip_exec.c - execution, parallel DSM setup, build, and EXPLAIN for Sift Join Filter (agg/sip_scan.h).
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "storage/shm_toc.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/uuid.h"

#include "agg/agg.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/kern/kern.h"
#include "agg/sip_int.h"
#include "agg/source_rel.h"
#include "core/memtrack.h"

typedef struct SipParDSM
{
	uint32		nrefs;
	uint32		ref_bytes;
	uint32		nstaged;
	Size		sip_off;
	Size		refs_off;
	Size		staged_off;
	uint64		next_unit;
	uint64		granules_probed;
	uint64		granules_pruned;
	uint64		rows_in;
	uint64		rows_out;
} SipParDSM;

typedef struct SipState
{
	CustomScanState css;
	List	   *priv;
	ExprState  *dimqual;
	AttrNumber *attnos;			/* the columns of the table the plan reads */
	int			nattrs;
	int		   *slots;			/* the column of the batch of each of them, NULL: they are fetched from the table */
	SiftAggInCol *cols;			/* how the batch gives each of them */
	uint64		fetches;		/* rows fetched from the table */
	Datum	   *fvals;
	bool	   *fnull;
	MemoryContext cx;
	MemoryContext par_cx;
	SiftSipFilter *sip;
	SiftSipFilter *par_sip;
	SiftParPlan par_plan;
	Size		dsm_sip_off;
	Size		dsm_sip_sz;
	Size		dsm_refs_off;
	Size		dsm_staged_off;
	SipParDSM  *dsm;
	SiftSourceParState par_state;
	SiftSipStats par_totals;
	bool		has_par_totals;
	bool		stats_flushed;
	SiftAggSource *src;
	SiftSipStats stats;
	SiftAggBatch b;
	uint16		pos;
	bool		in_batch;
	bool		ran;
} SipState;

void
sift_agg_sip_begin_attrs(Relation rel, const CustomScan *cs, AttrNumber **attnos, int *nattrs, Datum **fvals, bool **fnull)
{
	*attnos = palloc(Max(RelationGetNumberOfAttributes(rel), 1) * sizeof(AttrNumber));
	*nattrs = sift_agg_sip_read_attrs(rel, list_make2(cs->scan.plan.targetlist, cs->scan.plan.qual),
									  cs->scan.scanrelid, *attnos);
	*fvals = palloc(Max(*nattrs, 1) * sizeof(Datum));
	*fnull = palloc(Max(*nattrs, 1) * sizeof(bool));
}

static void
sip_begin(CustomScanState *node, EState *estate, int eflags)
{
	SipState   *st = (SipState *) node;
	const CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	Relation	rel = node->ss.ss_currentRelation;

	st->priv = cs->custom_private;
	st->dimqual = ExecInitQual(list_nth(st->priv, SIFT_SIP_PRIV_DIM_QUALS), NULL);
	sift_agg_sip_begin_attrs(rel, cs, &st->attnos, &st->nattrs, &st->fvals, &st->fnull);
}

static void
insert_dim_key(SiftSipFilter *sip, Oid typid, Datum d)
{
	if (typid == TEXTOID || typid == VARCHAROID)
	{
		struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));

		sift_sip_insert_hash(sip, sift_aggk_hash1(sift_aggk_hash_lenpfx(VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t))));
	}
	else if (typid == UUIDOID)
		sift_sip_insert_hash(sip, sift_aggk_hash_bytes(DatumGetUUIDP(d)->data, UUID_LEN));
	else
		sift_agg_sip_add_key(sip, typid == INT2OID ? DatumGetInt16(d) :
							 typid == INT8OID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID ? DatumGetInt64(d) : DatumGetInt32(d));
}

/* the keys of the rows of the dimension that pass its conditions, in a filter of max_bytes at most */
static SiftSipFilter *
sip_build(SipState *st, EState *estate, MemoryContext cxt, SiftVecType key_type, uint64 max_bytes)
{
	const List *ints = linitial(st->priv);
	Relation	dim = table_open((Oid) list_nth_int(ints, 2), AccessShareLock);
	ExprContext *ec = st->css.ss.ps.ps_ExprContext;
	TableScanDesc scan = sift_table_beginscan(dim, estate->es_snapshot, 0, NULL);
	TupleTableSlot *slot = table_slot_create(dim, NULL);
	SiftSipFilter *sip = sift_agg_sip_start(cxt, key_type, (double) list_nth_int(ints, 6), max_bytes);
	const AttrNumber key = (AttrNumber) list_nth_int(ints, 5);
	const Oid	typid = getBaseType(TupleDescAttr(RelationGetDescr(dim), key - 1)->atttypid);

	while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		MemoryContext old;
		bool		isnull;
		Datum		d;

		ec->ecxt_scantuple = slot;
		if (st->dimqual != NULL && !ExecQual(st->dimqual, ec))
		{
			ResetExprContext(ec);
			continue;
		}
		old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
		d = slot_getattr(slot, key, &isnull);
		if (!isnull)
			insert_dim_key(sip, typid, d);
		MemoryContextSwitchTo(old);
		ResetExprContext(ec);
		CHECK_FOR_INTERRUPTS();
	}
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan);
	table_close(dim, NoLock);
	sift_agg_sip_finish(sip);
	return sip;
}

static void
sip_bind_dsm(SipState *st, SipParDSM *dsm)
{
	st->dsm = dsm;
	st->sip = (SiftSipFilter *) ((char *) dsm + dsm->sip_off);
	st->par_state = (SiftSourceParState) {
		.refs = dsm->nrefs > 0 ? (char *) dsm + dsm->refs_off : NULL,
		.nrefs = dsm->nrefs,
		.ref_bytes = dsm->ref_bytes,
		.staged_dead = dsm->nstaged > 0 ? (const uint64 *) ((char *) dsm + dsm->staged_off) : NULL,
		.nstaged = dsm->nstaged,
		.next_unit = &dsm->next_unit
	};
}

/* The segment is the Gather's: it is gone once the Gather shut down, so a node that ends after that never touches it */
static void
sip_forget_dsm(SipState *st)
{
	st->dsm = NULL;
	st->sip = NULL;
	st->par_state = (SiftSourceParState) {0};
}

static void
sip_flush_par_stats(SipState *st)
{
	if (st->dsm == NULL || st->stats_flushed)
		return;
	__atomic_fetch_add(&st->dsm->granules_probed, st->stats.granules_probed, __ATOMIC_RELAXED);
	__atomic_fetch_add(&st->dsm->granules_pruned, st->stats.granules_pruned, __ATOMIC_RELAXED);
	__atomic_fetch_add(&st->dsm->rows_in, st->stats.rows_in, __ATOMIC_RELAXED);
	__atomic_fetch_add(&st->dsm->rows_out, st->stats.rows_out, __ATOMIC_RELAXED);
	st->stats_flushed = true;
}

/* The columns of the source, bound to the execution, and the slot of the key of the fact table among them; enter: its rows are read under the snapshot of the statement */
static int
key_input(SipState *st, EState *estate, bool enter, SiftAggInput *in)
{
	const List *ints = linitial(st->priv);
	const bool	is_table = list_nth_int(ints, 7);
	const AttrNumber fact_key = (AttrNumber) list_nth_int(ints, 4);
	Relation	source = sift_agg_source_open((Oid) list_nth_int(ints, 0), is_table, AccessShareLock, in);

	if (enter)
		sift_agg_source_enter(source, is_table, estate->es_snapshot);
	sift_agg_input_bind(in, estate);
	sift_agg_source_close(source, is_table, NoLock);
	return sift_agg_sip_add_key_col(in, makeVar((Index) list_nth_int(ints, 1), fact_key,
												TupleDescAttr(RelationGetDescr(st->css.ss.ss_currentRelation), fact_key - 1)->atttypid, -1, InvalidOid, 0));
}

static void
sip_run(SipState *st, EState *estate)
{
	const List *ints = linitial(st->priv);
	const List *pushed = list_nth(st->priv, SIFT_SIP_PRIV_FACT_QUALS);
	SiftAggInput in = {0};
	SiftAggVexpr quals;
	const int	slot = key_input(st, estate, st->dsm == NULL, &in);
	bool		compiled;

	st->cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg sip");
	if (list_nth_int(ints, 8))
	{
		st->slots = MemoryContextAlloc(st->cx, Max(st->nattrs, 1) * sizeof(int));
		st->cols = MemoryContextAlloc(st->cx, Max(st->nattrs, 1) * sizeof(SiftAggInCol));
		compiled = sift_agg_sip_covered(&in, (Index) list_nth_int(ints, 1), RelationGetRelid(st->css.ss.ss_currentRelation), st->attnos, st->nattrs, st->slots);
		SIFT_INVARIANT(compiled, "relation %u does not give the columns its plan reads from it", (Oid) list_nth_int(ints, 0));
		for (int i = 0; i < st->nattrs; i++)
			st->cols[i] = in.col[st->slots[i]];
	}
	compiled = slot >= 0 && sift_agg_vexpr_quals(st->cx, pushed, (Index) list_nth_int(ints, 1), estate->es_param_list_info, &in, &quals);
	SIFT_INVARIANT(compiled, "the filtered scan of relation %u is not compiled", (Oid) list_nth_int(ints, 0));
	if (st->dsm == NULL)
		st->sip = sip_build(st, estate, st->cx, in.col[slot].type, sift_sip_budget_bytes());
	st->stats = (SiftSipStats) {0};
	st->stats_flushed = false;
	st->ran = true;
	if (sift_sip_is_empty(st->sip))
		return;
	in.sip = st->sip;
	in.sip_slot = slot;
	in.sip_stats = &st->stats;
	if (st->dsm != NULL)
		in.par = &st->par_state;
	st->src = sift_agg_sip_wrap(st->cx, sift_agg_rel_open(estate, &in, pushed == NIL ? NULL : &quals, false), st->sip, slot, &st->stats);
}

/* Advance *pos through batch b and emit the next active row into slot, or NULL when the batch is exhausted. */
TupleTableSlot *
sift_agg_sip_emit_row(TupleTableSlot *slot, SiftAggSource *src, const SiftAggBatch *b, uint16 *pos,
					  const AttrNumber *attnos, int nattrs, Datum *fvals, bool *fnull,
					  const int *slots, const SiftAggInCol *cols, MemoryContext per_tuple_mcx,
					  uint64 *fetches)
{
	int			r = -1;

	while (*pos < b->n)
	{
		const int	cand = (*pos)++;

		if (b->mask == NULL || ((b->mask[cand / 64] >> (cand % 64)) & 1))
		{
			r = cand;
			break;
		}
	}
	if (r < 0)
		return NULL;
	ExecClearTuple(slot);
	memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
	if (slots != NULL)
	{
		const MemoryContext old = MemoryContextSwitchTo(per_tuple_mcx);

		for (int i = 0; i < nattrs; i++)
			fvals[i] = sift_agg_vec_datum(&b->col[slots[i]], (uint16) r, cols[i].typid, cols[i].scale, &fnull[i]);
		MemoryContextSwitchTo(old);
	}
	else
	{
		const bool	fetched = b->tag != NULL && src->fetch(src, b->tag[r], attnos, nattrs, fvals, fnull);

		SIFT_INVARIANT(fetched, "a row of the filtered scan has no columns to fetch");
		(*fetches)++;
	}
	for (int i = 0; i < nattrs; i++)
	{
		slot->tts_values[attnos[i] - 1] = fvals[i];
		slot->tts_isnull[attnos[i] - 1] = fnull[i];
	}
	return ExecStoreVirtualTuple(slot);
}

static TupleTableSlot *
sip_next(ScanState *ss)
{
	SipState   *st = (SipState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	if (!st->ran)
		sip_run(st, ss->ps.state);
	while (st->src != NULL)
	{
		TupleTableSlot *res;

		if (!st->in_batch)
		{
			if (!st->src->next(st->src, &st->b))
			{
				sip_flush_par_stats(st);
				return NULL;
			}
			st->in_batch = true;
			st->pos = 0;
		}
		res = sift_agg_sip_emit_row(slot, st->src, &st->b, &st->pos, st->attnos, st->nattrs,
									st->fvals, st->fnull, st->slots, st->cols,
									st->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory, &st->fetches);
		if (res != NULL)
			return res;
		st->in_batch = false;
	}
	sip_flush_par_stats(st);
	return NULL;
}

static bool
sip_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
sip_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, sip_next, sip_recheck);
}

static void
sip_release(SipState *st)
{
	if (st->src != NULL)
		st->src->close(st->src);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	st->src = NULL;
	if (st->dsm == NULL)
		st->sip = NULL;
	st->cx = NULL;
	st->slots = NULL;
	st->cols = NULL;
	st->in_batch = false;
	st->ran = false;
}

static void
sip_end(CustomScanState *node)
{
	SipState   *st = (SipState *) node;

	sip_release(st);
	sip_forget_dsm(st);
	if (st->par_cx != NULL)
	{
		MemoryContextDelete(st->par_cx);
		st->par_cx = NULL;
	}
}

static void
sip_rescan(CustomScanState *node)
{
	SipState   *st = (SipState *) node;

	st->stats_flushed = false;
	sip_release(st);
	sift_cscan_rescan(node);
}

static Size
sip_par_estimate(CustomScanState *node, ParallelContext *pcxt)
{
	SipState   *st = (SipState *) node;
	EState	   *estate = node->ss.ps.state;
	SiftAggInput in = {0};
	int			slot;
	MemoryContext old;
	Size		refs_sz,
				staged_sz;

	if (!((const CustomScan *) node->ss.ps.plan)->scan.plan.parallel_aware)
		return 0;
	st->par_cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg sip par");
	old = MemoryContextSwitchTo(st->par_cx);
	slot = key_input(st, estate, true, &in);
	SIFT_INVARIANT(slot >= 0, "parallel join filter key column missing");
	st->par_sip = sip_build(st, estate, st->par_cx, in.col[slot].type, sift_sip_budget_bytes());
	st->par_plan = (SiftParPlan) {0};
	sift_agg_rel_par_plan(estate, &in, &st->par_plan);
	MemoryContextSwitchTo(old);

	st->dsm_sip_off = TYPEALIGN(SIFT_SBBF_BLOCK_BYTES, sizeof(SipParDSM));
	st->dsm_sip_sz = add_size(SIFT_SIP_HDR_BYTES, mul_size(st->par_sip->n_blocks, SIFT_SBBF_BLOCK_BYTES));
	st->dsm_refs_off = MAXALIGN(add_size(st->dsm_sip_off, st->dsm_sip_sz));
	refs_sz = mul_size(st->par_plan.nrefs, st->par_plan.ref_bytes);
	st->dsm_staged_off = MAXALIGN(add_size(st->dsm_refs_off, refs_sz));
	staged_sz = mul_size(st->par_plan.nstaged, sizeof(uint64));
	return MAXALIGN(add_size(st->dsm_staged_off, staged_sz));
}

static void
sip_par_initialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	SipState   *st = (SipState *) node;
	SipParDSM  *dsm = (SipParDSM *) coordinate;

	if (!((const CustomScan *) node->ss.ps.plan)->scan.plan.parallel_aware)
		return;
	memset(dsm, 0, sizeof(SipParDSM));
	dsm->nrefs = st->par_plan.nrefs;
	dsm->ref_bytes = st->par_plan.ref_bytes;
	dsm->nstaged = st->par_plan.nstaged;
	dsm->sip_off = st->dsm_sip_off;
	dsm->refs_off = st->dsm_refs_off;
	dsm->staged_off = st->dsm_staged_off;
	memcpy((char *) dsm + dsm->sip_off, st->par_sip, st->dsm_sip_sz);
	if (dsm->nrefs > 0)
		memcpy((char *) dsm + dsm->refs_off, st->par_plan.refs, (Size) dsm->nrefs * dsm->ref_bytes);
	if (dsm->nstaged > 0)
		memcpy((char *) dsm + dsm->staged_off, st->par_plan.staged_dead, (Size) dsm->nstaged * sizeof(uint64));
	sip_bind_dsm(st, dsm);
	if (st->par_cx != NULL)
	{
		MemoryContextDelete(st->par_cx);
		st->par_cx = NULL;
	}
}

/* A rescan of the Gather (a parameter of the dimension's conditions changed): the filter of the keys is read again into its place in the segment, the size its estimate fixed (not the
 * work_mem of now), and the totals of the last run are gone */
static void
sip_par_reinitialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	SipState   *st = (SipState *) node;
	SipParDSM  *dsm = (SipParDSM *) coordinate;
	SiftSipFilter *shared;
	MemoryContext cx;
	SiftSipFilter *sip;

	if (!((const CustomScan *) node->ss.ps.plan)->scan.plan.parallel_aware)
		return;
	shared = (SiftSipFilter *) ((char *) dsm + dsm->sip_off);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg sip rescan");
	sip = sip_build(st, node->ss.ps.state, cx, shared->key_type, (uint64) shared->n_blocks * SIFT_SBBF_BLOCK_BYTES);
	SIFT_INVARIANT(sip->n_blocks == shared->n_blocks, "the join filter of a rescan has %u blocks, its segment %u", sip->n_blocks, shared->n_blocks);
	memcpy(shared, sip, SIFT_SIP_HDR_BYTES + (Size) sip->n_blocks * SIFT_SBBF_BLOCK_BYTES);
	MemoryContextDelete(cx);
	sip_bind_dsm(st, dsm);
	dsm->next_unit = 0;
	dsm->granules_probed = 0;
	dsm->granules_pruned = 0;
	dsm->rows_in = 0;
	dsm->rows_out = 0;
	st->has_par_totals = false;
}

static void
sip_par_worker(CustomScanState *node, shm_toc *toc, void *coordinate)
{
	if (!((const CustomScan *) node->ss.ps.plan)->scan.plan.parallel_aware)
		return;
	sip_bind_dsm((SipState *) node, (SipParDSM *) coordinate);
}

static void
sip_par_shutdown(CustomScanState *node)
{
	SipState   *st = (SipState *) node;

	if (st->dsm == NULL)
		return;
	sip_flush_par_stats(st);
	st->par_totals.granules_probed = __atomic_load_n(&st->dsm->granules_probed, __ATOMIC_ACQUIRE);
	st->par_totals.granules_pruned = __atomic_load_n(&st->dsm->granules_pruned, __ATOMIC_ACQUIRE);
	st->par_totals.rows_in = __atomic_load_n(&st->dsm->rows_in, __ATOMIC_ACQUIRE);
	st->par_totals.rows_out = __atomic_load_n(&st->dsm->rows_out, __ATOMIC_ACQUIRE);
	st->has_par_totals = true;
	sip_release(st);
	sip_forget_dsm(st);
}

static void
sip_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	SipState   *st = (SipState *) node;
	const SiftSipStats *ss = st->has_par_totals ? &st->par_totals : &st->stats;

	sift_agg_explain_index(es, (Oid) linitial_int(linitial(st->priv)), list_nth_int(linitial(st->priv), 7));
	ExplainPropertyList("Lookup Joins", list_make1(get_rel_name((Oid) list_nth_int(linitial(st->priv), 2))), es);
	if (st->ran || st->has_par_totals)
	{
		ExplainPropertyInteger("Join Key Filters", NULL, 1, es);
		if (es->analyze && !st->has_par_totals)
			ExplainPropertyUInteger("Rows Reread From Heap", NULL, st->fetches, es);
		if (ss->granules_pruned > 0)
			sift_agg_explain_count(es, "Granules Pruned", (int64) ss->granules_pruned);
		sift_agg_explain_count(es, "Rows Before Join Filter", (int64) ss->rows_in);
		sift_agg_explain_count(es, "Rows After Join Filter", (int64) ss->rows_out);
	}
}

static const CustomExecMethods sip_exec_methods = {
	.CustomName = "Sift Join Filter",
	.BeginCustomScan = sip_begin,
	.ExecCustomScan = sip_exec,
	.EndCustomScan = sip_end,
	.ReScanCustomScan = sip_rescan,
	.ExplainCustomScan = sip_explain,
	.EstimateDSMCustomScan = sip_par_estimate,
	.InitializeDSMCustomScan = sip_par_initialize,
	.ReInitializeDSMCustomScan = sip_par_reinitialize,
	.InitializeWorkerCustomScan = sip_par_worker,
	.ShutdownCustomScan = sip_par_shutdown,
};

SIFT_CSCAN_CREATE_STATE(sip_create_state, SipState, sip_exec_methods, &TTSOpsVirtual)

const CustomScanMethods sift_agg_sip_plan_methods = {"Sift Join Filter", sip_create_state};
