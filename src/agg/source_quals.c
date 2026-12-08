/*
 * agg/source_quals.c - the WHERE quals of an operator over a source: the machine's clauses go to the source, the clauses over text narrow its batches (agg/source_quals.h).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"
#include "rewrite/rewriteManip.h"

#include "agg/qual/bqual.h"
#include "agg/safety.h"
#include "agg/source_quals.h"
#include "core/sift.h"

static bool
text_clause(const Node *clause, Index relid)
{
	List	   *vars = pull_var_clause((Node *) clause, 0);

	if (vars == NIL || contain_volatile_functions((Node *) clause) || agg_node_has_param((Node *) clause))
		return false;
	foreach_ptr(Var, v, vars)
		if (v->varno != relid || v->varlevelsup != 0 || (v->vartype != TEXTOID && v->vartype != VARCHAROID))
			return false;
	return true;
}

bool
sift_agg_split_quals(MemoryContext cx, PlannerInfo *root, const List *quals, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggSplitQuals *out)
{
	List	   *machine = NIL;

	*out = (SiftAggSplitQuals) {.text = NIL};
	foreach_ptr(Node, clause, quals)
	{
		SiftAggInput scratch = *in;
		SiftAggVexpr probe;

		if (!text_clause(clause, relid) && sift_agg_vexpr_quals(cx, list_make1(clause), relid, params, &scratch, &probe))
			machine = lappend(machine, clause);
		else if (text_clause(clause, relid))
		{
			Node	   *batch = copyObject(clause);

			ChangeVarNodes(batch, relid, SIFT_AGG_BQ_RELID, 0);
			if (root != NULL && !sift_agg_bq_plan_ok(root, in, (Expr *) batch))
				return false;
			out->text = lappend(out->text, batch);
		}
		else
			return false;
	}
	out->has_machine = machine != NIL;
	return machine == NIL || sift_agg_vexpr_quals(cx, machine, relid, params, in, &out->machine);
}

void
sift_agg_split_quals_columns(SiftAggInput *in, const SiftAggSplitQuals *sq)
{
	foreach_ptr(Node, clause, sq->text)
		foreach_ptr(Var, v, pull_var_clause(clause, 0))
		{
			const int	slot = sift_agg_input_add_text(in, v);

			SIFT_INVARIANT(slot >= 0, "the source decodes the text columns of its quals");
		}
}

typedef struct QualSource
{
	SiftAggSource src;
	SiftAggSource *inner;
	SiftAggBq   *bq;
	SiftAggInput in;
	SiftVec		held[SIFT_AGG_MAX_COLS];
	SiftBatchSel *sel;
	uint64		mask[SIFT_VEC_WORDS];
} QualSource;

static const SiftVec *
held_col(void *arg, const SiftAggInCol *col)
{
	QualSource *q = arg;

	for (int i = 0; i < q->in.ncols; i++)
		if (q->in.col[i].attno == col->attno)
			return &q->held[i];
	return NULL;
}

static void
take_rows(SiftBatchSel *sel, const SiftAggBatch *b)
{
	const int	words = (b->n + 63) / 64;

	sel->n_raw = b->n;
	for (int w = 0; w < words; w++)
		sel->mask[w] = b->mask != NULL ? b->mask[w] : (w * 64 + 64 <= b->n ? ~UINT64CONST(0) : (UINT64CONST(1) << (b->n & 63)) - 1);
	sel->n_active = 0;
	for (int w = 0; w < words; w++)
		sel->n_active += (uint16) pg_popcount64(sel->mask[w]);
	sel->all_active = sel->n_active == b->n;
	sel->has_sel = false;
}

static bool
qual_next(SiftAggSource *s, SiftAggBatch *out)
{
	QualSource *q = (QualSource *) s;

	if (!q->inner->next(q->inner, out))
		return false;
	for (int i = 0; i < q->in.ncols; i++)
		q->held[i] = out->col[i];
	take_rows(q->sel, out);
	sift_agg_bq_filter(q->bq, q->sel);
	memcpy(q->mask, q->sel->mask, sizeof(uint64) * ((out->n + 63) / 64));
	out->mask = q->mask;
	return true;
}

static void
qual_skip(SiftAggSource *s, const int64 *part_key, const bool *part_nulls)
{
	QualSource *q = (QualSource *) s;

	if (q->inner->skip != NULL)
		q->inner->skip(q->inner, part_key, part_nulls);
}

static bool
qual_fetch(SiftAggSource *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	QualSource *q = (QualSource *) s;

	return q->inner->fetch(q->inner, tag, attnos, n, values, isnull);
}

static void
qual_close(SiftAggSource *s)
{
	QualSource *q = (QualSource *) s;

	q->inner->close(q->inner);
}

SiftAggSource *
sift_agg_source_over_quals(MemoryContext cx, SiftAggSource *inner, const SiftAggInput *in, const SiftAggSplitQuals *sq)
{
	QualSource *q;

	if (sq->text == NIL)
		return inner;
	q = MemoryContextAllocZero(cx, sizeof(QualSource));
	q->inner = inner;
	q->in = *in;
	q->sel = MemoryContextAllocAligned(cx, sizeof(SiftBatchSel), 64, MCXT_ALLOC_ZERO);
	q->bq = sift_agg_bq_open(cx, sq->text, &q->in, held_col, q, NULL, false);
	q->src = (SiftAggSource) {.next = qual_next,.skip = inner->skip != NULL ? qual_skip : NULL,.fetch = qual_fetch,.close = qual_close};
	return &q->src;
}
