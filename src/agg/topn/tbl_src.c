/*
 * agg/topn/tbl_src.c - Top-N tournament source over a sift_table (agg/topn/topn.h):
 * when the store format provides zone-pruned ordered row scans (SiftStoreOps.zone + order->scan_rows),
 * compiles WHERE clauses into store predicates and runs scan_rows with a leading-key Top-N bound so
 * granules outside the WHERE zones or unable to beat the Top-K threshold are pruned unread; otherwise
 * falls back to streaming batches from sift_agg_rel_open. Fetches full tuples only for the winning rows.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/engine.h"
#include "agg/expr/pg.h"
#include "agg/qual/bqual.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "core/memtrack.h"
#include "core/store/ops.h"

typedef struct TblTopSrc
{
	SiftAggSource *src;
	Relation	rel;
	const SiftStoreOps *ops;
	EState	   *estate;
	MemoryContext cx;
	SiftAggTopNSpec spec;
	List	   *clauses;
	int			key_slot[SIFT_TOURN_MAX_KEYS];
	SiftAggSkipStats skips;
	uint64		fetches;
} TblTopSrc;

static inline bool
vec_valid(const SiftVec *v, int r)
{
	return v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
}

static inline int64
key_i64(const SiftVec *v, Oid typid, int r)
{
	if (typid == FLOAT8OID)
		return sift_f64_order_i64(((const double *) v->data)[r]);
	if (v->type == SVEC_I32)
		return ((const int32 *) v->data)[r];
	return ((const int64 *) v->data)[r];
}

static inline int64
datum_order_i64(Datum d, Oid typid)
{
	switch (typid)
	{
		case INT2OID:
			return DatumGetInt16(d);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(d);
		case FLOAT8OID:
			return sift_f64_order_i64(DatumGetFloat8(d));
		default:
			return DatumGetInt64(d);
	}
}

/* False when a leading key cannot beat or tie theta (tie needed for multi-key or WITH TIES) */
static inline bool
lead_may_win(const SiftTournKey *k0, bool allow_tie, int64 val, bool isnull, int64 th_val, bool th_null)
{
	if (isnull != th_null)
		return isnull ? k0->nulls_first : !k0->nulls_first;
	if (isnull)
		return allow_tie;
	if (val == th_val)
		return allow_tie;
	return k0->desc ? val > th_val : val < th_val;
}

static Node *
strip_domain_relabel(Node *n)
{
	const RelabelType *r = (const RelabelType *) n;

	return IsA(n, RelabelType) && IsA(r->arg, Var) && getBaseType(exprType((Node *) r->arg)) == r->resulttype ?
		(Node *) r->arg : n;
}

static bool
index_operand_ok(const Node *n)
{
	if (IsA(n, Const))
		return !((const Const *) n)->constisnull;
	return IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXTERN;
}

static bool
index_var_ok(const Var *v, Index rti, const SiftStoreSchema *schema, bool need_opfamily)
{
	return v->varno == rti && v->varattno >= 1 && v->varattno <= schema->natts &&
		schema->att_first != NULL && schema->att_first[v->varattno] >= 0 &&
		(!need_opfamily ||
		 (schema->att_opfamily != NULL && OidIsValid(schema->att_opfamily[v->varattno]) &&
		  sift_agg_class(v->vartype) != SAGG_C_TEXT && v->vartype != NUMERICOID));
}

/* Convert a table WHERE clause into an INDEX_VAR store qual when the store decides it exactly; NULL otherwise. */
static Expr *
clause_to_indexqual(Expr *clause, Index rti, const SiftStoreSchema *schema)
{
	if (IsA(clause, NullTest))
	{
		NullTest   *nt = (NullTest *) clause;
		Node	   *arg = strip_domain_relabel((Node *) nt->arg);

		if (!nt->argisrow && IsA(arg, Var) && index_var_ok((const Var *) arg, rti, schema, false))
		{
			NullTest   *q = copyObject(nt);
			Var		   *v = copyObject((Var *) arg);

			v->varno = INDEX_VAR;
			q->arg = (Expr *) v;
			return (Expr *) q;
		}
		return NULL;
	}
	if (IsA(clause, OpExpr))
	{
		OpExpr	   *op = (OpExpr *) clause;
		Node	   *l,
				   *r;
		Oid			opno = op->opno;
		int			strat;

		if (list_length(op->args) != 2)
			return NULL;
		l = strip_domain_relabel(linitial(op->args));
		r = strip_domain_relabel(lsecond(op->args));
		if (IsA(r, Var) && index_operand_ok(l))
		{
			Node	   *tmp = l;

			opno = get_commutator(opno);
			if (!OidIsValid(opno))
				return NULL;
			l = r;
			r = tmp;
		}
		if (!IsA(l, Var) || !index_operand_ok(r) || !index_var_ok((const Var *) l, rti, schema, true))
			return NULL;
		strat = get_op_opfamily_strategy(opno, schema->att_opfamily[((const Var *) l)->varattno]);
		if (strat < BTLessStrategyNumber || strat > BTGreaterStrategyNumber)
			return NULL;
		{
			OpExpr	   *q = copyObject(op);
			Var		   *v = copyObject((Var *) l);

			v->varno = INDEX_VAR;
			q->opno = opno;
			q->opfuncid = get_opcode(opno);
			q->args = list_make2(v, copyObject(r));
			return (Expr *) q;
		}
	}
	if (IsA(clause, ScalarArrayOpExpr))
	{
		ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) clause;
		Node	   *l,
				   *r;

		if (!sa->useOr || list_length(sa->args) != 2)
			return NULL;
		l = strip_domain_relabel(linitial(sa->args));
		r = lsecond(sa->args);
		if (!IsA(l, Var) || !IsA(r, Const) || ((const Const *) r)->constisnull ||
			!index_var_ok((const Var *) l, rti, schema, true))
			return NULL;
		if (get_op_opfamily_strategy(sa->opno, schema->att_opfamily[((const Var *) l)->varattno]) != BTEqualStrategyNumber)
			return NULL;
		{
			ScalarArrayOpExpr *q = copyObject(sa);
			Var		   *v = copyObject((Var *) l);

			v->varno = INDEX_VAR;
			q->args = list_make2(v, copyObject(r));
			return (Expr *) q;
		}
	}
	return NULL;
}

static void
tbl_seed(void *vsrc, SiftTournament *t)
{
	(void) vsrc;
	sift_tourn_push(t, STOK_L0_SLAB, 0, 0, 0, NULL, NULL);
}

static void
tbl_expand(void *vsrc, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	(void) vsrc;
	(void) t;
	(void) tok;
}

/* Zone- and bound-pruned sift_table scan through SiftStoreOps: feeds only the Top-K winners into SiftTournament. */
static void
tbl_scan_pruned(TblTopSrc *s, SiftTournament *t)
{
	const SiftAggTopNSpec *spec = &s->spec;
	MemoryContext scx = sift_mem_allocset_create(s->cx, "sift topn tbl scan");
	MemoryContext old = MemoryContextSwitchTo(scx);
	SiftStoreSchema schema = {0};
	List	   *indexqual = NIL;
	List	   *vqual = NIL;
	SiftAggCol	keys[SIFT_TOURN_MAX_KEYS];
	SiftAggSpec agg_spec = {0};
	struct SiftStoreQuals *sq;
	ExprContext *ec;
	SiftAggRows *rows;
	SiftAggScanStats stats = {0};
	uint32		source = 0;
	uint64		tid = 0;

	(void) s->ops->schema(spec->indexoid, true, &schema);
	foreach_ptr(Expr, clause, s->clauses)
	{
		Expr	   *iq = clause_to_indexqual(clause, spec->rti, &schema);

		if (iq != NULL)
			indexqual = lappend(indexqual, iq);
		else
		{
			Node	   *q = copyObject((Node *) clause);

			ChangeVarNodes(q, spec->rti, SIFT_AGG_BQ_RELID, 0);
			vqual = lappend(vqual, q);
		}
	}
	for (int k = 0; k < spec->nkeys; k++)
	{
		keys[k] = spec->key[k];
		agg_spec.topk_item[k] = (SiftAggTopKItem) {
			.pos = k,
			.sortop = spec->sortop[k],
			.collid = spec->collation[k],
			.nulls_first = spec->order[k].nulls_first,
		};
	}
	agg_spec.relid = spec->indexoid;
	agg_spec.is_table = true;
	agg_spec.rows = true;
	agg_spec.nkeys = spec->nkeys;
	agg_spec.key = keys;
	agg_spec.ntopk = spec->nkeys;
	agg_spec.topk = (uint32) spec->rows;
	agg_spec.topk_ties = spec->with_ties;
	agg_spec.vqual = vqual;
	agg_spec.vqual_prune_n = list_length(vqual);
	sift_agg_bind_params(&agg_spec, s->estate->es_param_list_info);

	sq = s->ops->zone->compile_quals(s->rel, indexqual, NIL, scx);
	ec = CreateExprContext(s->estate);
	s->ops->zone->bind_quals(s->rel, sq, ec);
	FreeExprContext(ec, false);

	rows = sift_agg_rows_new(scx, &agg_spec);
	s->ops->order->scan_rows(&agg_spec, rows, NULL, NULL, s->rel, NULL, NULL, 0, sq, s->estate->es_snapshot, NULL,
							 &stats, NULL, NULL, NULL);
	sift_agg_rows_finish(rows);
	while (sift_agg_rows_next(rows, &source, &tid))
	{
		SiftTopNWinRow row = {.tid = tid};

		for (int k = 0; k < spec->nkeys; k++)
		{
			bool		isnull;
			Datum		d = sift_agg_rows_key(rows, k, &isnull);

			if (isnull)
				row.nulls |= (uint8) (1u << k);
			else
				row.key[k] = datum_order_i64(d, spec->key[k].typid);
		}
		sift_tourn_offer(t, &row);
	}
	sift_agg_rows_end(rows);
	s->skips.granules = stats.grans_pruned_zone + stats.grans_pruned_skip + stats.grans_pruned_dict;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scx);
}

static void
tbl_scan(void *vsrc, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	TblTopSrc  *s = vsrc;
	const SiftAggTopNSpec *spec = &s->spec;
	const bool	allow_tie = spec->nkeys > 1 || spec->with_ties;
	SiftAggBatch b;

	(void) tok;
	if (s->ops != NULL)
	{
		tbl_scan_pruned(s, t);
		return;
	}
	while (s->src->next(s->src, &b))
	{
		const SiftVec *k0 = &b.col[s->key_slot[0]];
		int64		th_val = 0;
		bool		th_null = false;
		bool		has_th = sift_tourn_theta(t, &th_val, &th_null);

		CHECK_FOR_INTERRUPTS();
		for (int w = 0; w < (b.n + 63) / 64; w++)
		{
			for (uint64 bits = b.mask != NULL ? b.mask[w] : ~UINT64CONST(0); bits != 0; bits &= bits - 1)
			{
				const int	r = w * 64 + __builtin_ctzll(bits);
				SiftTopNWinRow row;
				bool		null0;
				int64		val0;

				if (r >= b.n)
					break;
				null0 = !vec_valid(k0, r);
				val0 = null0 ? 0 : key_i64(k0, spec->key[0].typid, r);
				if (has_th && !lead_may_win(&spec->order[0], allow_tie, val0, null0, th_val, th_null))
					continue;
				row = (SiftTopNWinRow) {.tid = b.tag[r]};
				row.key[0] = val0;
				row.nulls = null0 ? 1 : 0;
				for (int k = 1; k < spec->nkeys; k++)
				{
					const SiftVec *kv = &b.col[s->key_slot[k]];

					if (!vec_valid(kv, r))
						row.nulls |= (uint8) (1u << k);
					else
						row.key[k] = key_i64(kv, spec->key[k].typid, r);
				}
				if (sift_tourn_offer(t, &row))
					has_th = sift_tourn_theta(t, &th_val, &th_null);
			}
		}
	}
}

static bool
tbl_fetch(void *vsrc, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	TblTopSrc  *s = vsrc;

	s->fetches++;
	return s->src->fetch(s->src, w->tid, attnos, n, values, isnull);
}

static uint64
tbl_fetches(void *vsrc)
{
	return ((const TblTopSrc *) vsrc)->fetches;
}

static void
tbl_close(void *vsrc)
{
	TblTopSrc  *s = vsrc;

	if (s->src != NULL)
		s->src->close(s->src);
	if (s->rel != NULL)
		table_close(s->rel, AccessShareLock);
	pfree(s);
}

bool
sift_agg_topn_table_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(spec->indexoid, true);
	bool		use_pruned = ops != NULL && ops->schema != NULL && ops->zone != NULL &&
		ops->zone->compile_quals != NULL && ops->zone->bind_quals != NULL &&
		ops->order != NULL && ops->order->scan_rows != NULL;
	SiftAggInput kin = *in;
	int			slots[SIFT_TOURN_MAX_KEYS];
	TblTopSrc  *s;

	if (use_pruned)
		foreach_ptr(Expr, clause, clauses)
			if (sift_agg_pgexpr_exec((const Node *) clause))
			{
				use_pruned = false;
				break;
			}

	for (int k = 0; k < spec->nkeys; k++)
	{
		SiftAggInCol col;
		int			found = -1;

		if (!sift_agg_vec_type(spec->key[k].typid, -1, &col))
			return false;
		col.attno = spec->key[k].attno;
		for (int c = 0; c < kin.ncols; c++)
			if (kin.col[c].attno == col.attno)
			{
				found = c;
				break;
			}
		if (found < 0)
		{
			if (kin.ncols >= SIFT_AGG_MAX_COLS || !sift_agg_input_holds(&kin, col.attno, sift_agg_class(col.typid)))
				return false;
			found = kin.ncols++;
			kin.col[found] = col;
		}
		slots[k] = found;
	}
	s = palloc0(sizeof(TblTopSrc));
	s->spec = *spec;
	s->estate = estate;
	s->cx = CurrentMemoryContext;
	s->clauses = clauses;
	for (int k = 0; k < spec->nkeys; k++)
		s->key_slot[k] = slots[k];
	if (use_pruned)
	{
		s->ops = ops;
		s->rel = table_open(spec->indexoid, AccessShareLock);
	}
	s->src = sift_agg_rel_open(estate, &kin, use_pruned ? NULL : quals, false);
	*dst = (SiftAggTopNSource) {
		.ops = {.expand = tbl_expand, .scan = tbl_scan},
		.src = s,
		.seed = tbl_seed,
		.fetch = tbl_fetch,
		.close = tbl_close,
		.fetches = tbl_fetches,
		.skips = use_pruned ? &s->skips : NULL,
	};
	return true;
}
