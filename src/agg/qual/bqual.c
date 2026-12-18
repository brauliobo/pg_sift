/*
 * agg/qual/bqual.c - the quals of the scan that no scan key says, over the vectors of a batch (agg/qual/bqual.h): the clauses the machine of agg/vexpr/vexpr.h runs, then the ones it does not, which
 * PostgreSQL's executor evaluates for the rows that are left (agg/qual/pg.h). A clause of a calendar step of a timestamp column (agg/qual/step.h) is evaluated for the first row of each run of rows
 * in one step, and its verdict holds for the rest of the run.
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"

#include "agg/text_qual.h"
#include "agg/qual/bqual.h"
#include "agg/pg_exec.h"
#include "agg/qual/pg.h"
#include "agg/vexpr/str.h"
#include "agg/qual/step.h"
#include "core/popcount.h"
#include "core/scan_types.h"

typedef struct BqText
{
	int			slot;			/* the column of the input that holds the strings */
	int			clause_index;
	SiftTextQual q;
} BqText;

/* a clause of a calendar step: the program or the expression that evaluates it, the input column of the step, and the step */
typedef struct BqStep
{
	SiftAggVexpr vx;
	SiftAggPgQual *pg;
	int			slot;
	SiftAggStep	step;
} BqStep;

struct SiftAggBq
{
	SiftAggVexpr vx;
	bool		has_vx;
	int			nstep;
	int			step_cap;
	BqStep	   *step;
	SiftAggPgQual *pg;
	SiftAggPgQual *pgx;			/* the clauses that need the node's executor */
	int			ntext;			/* the clauses over the bytes of a text column (text_qual.h), which no executor runs */
	int			text_cap;
	int			first_unsafe;
	int			end_unsafe;
	BqText	   *text;
	SiftVexprCtx *ctx;
	SiftAggInput in;
	const SiftVec *src[SIFT_AGG_MAX_COLS];
	SiftVec		col[SIFT_AGG_MAX_COLS];
	int32	   *narrow[SIFT_AGG_MAX_COLS];
};

static bool
compile(MemoryContext cx, const List *quals, SiftAggInput *in, SiftAggVexpr *vx)
{
	return sift_store_ops_any() && sift_agg_vexpr_quals(cx, quals, SIFT_AGG_BQ_RELID, NULL, in, vx) && in->nmasks == 0 && vx->zone == NULL;
}

/* the machine runs the clause: it has no stable function either (what it reads of the session or the snapshot is not known to a program made with the path), nor a sub-plan or executor parameter (the node's) */
static bool
reads_numeric(Node *n, void *context)
{
	return n != NULL && ((IsA(n, Var) && ((Var *) n)->vartype == NUMERICOID && ((Var *) n)->vartypmod >= 0) || expression_tree_walker(n, reads_numeric, context));
}

/* a numeric is not run by the machine: it reads scaled integers and has no NaN, which PostgreSQL's own functions on the datums do */
static bool
machine_eligible(const Expr *clause)
{
	return !contain_mutable_functions((Node *) clause) && !sift_agg_pgexpr_exec((const Node *) clause) && !reads_numeric((Node *) clause, NULL);
}

static bool
machine_runs(const SiftAggInput *in, const Expr *clause)
{
	SiftAggInput scratch = *in;
	SiftAggVexpr vx;

	return machine_eligible(clause) && compile(CurrentMemoryContext, list_make1((void *) clause), &scratch, &vx);
}

static bool
machine_compile(MemoryContext cx, const List *quals, SiftAggInput *in, SiftAggVexpr *vx)
{
	SiftAggInput scratch = *in;
	SiftAggVexpr prog;
	MemoryContext old = MemoryContextSwitchTo(cx);
	bool		ok = compile(cx, quals, &scratch, &prog);

	MemoryContextSwitchTo(old);
	if (ok)
	{
		*in = scratch;
		*vx = prog;
	}
	return ok;
}

/* the clause is a text qual of the bytes, and the input decodes its column as strings: the slot of the column in in, else -1 */
static int
text_slot(SiftAggInput *in, const Expr *clause, SiftTextQual *q)
{
	const Var  *column;

	return sift_text_qual_of((const Node *) clause, SIFT_AGG_BQ_RELID, q, &column) ? sift_agg_input_add_text(in, column) : -1;
}

int
sift_agg_bq_plan_stage(PlannerInfo *root, const SiftAggInput *in, const Expr *clause)
{
	SiftAggInput scratch = *in;
	SiftTextQual q;
	const Var  *col;
	bool		local;

	if (text_slot(&scratch, clause, &q) >= 0)
		return SIFT_BQ_TEXT;
	if (sift_agg_pgexpr_exec((const Node *) clause))
		return sift_agg_pgqual_plan_ok(root, in, clause) ? SIFT_BQ_PGX : -1;
	if (sift_agg_calendar_step((const Node *) clause, SIFT_AGG_BQ_RELID, &col, &local) > 0)
		return machine_runs(in, clause) || sift_agg_pgqual_plan_ok(root, in, clause) ? SIFT_BQ_STEP : -1;
	if (machine_runs(in, clause))
		return SIFT_BQ_VX;
	return sift_agg_pgqual_plan_ok(root, in, clause) ? SIFT_BQ_PG : -1;
}

bool
sift_agg_bq_plan_ok(PlannerInfo *root, const SiftAggInput *in, const Expr *clause)
{
	SiftAggInput scratch = *in;
	SiftTextQual q;

	return text_slot(&scratch, clause, &q) >= 0 || machine_runs(in, clause) || sift_agg_pgqual_plan_ok(root, in, clause);
}

int
sift_agg_bq_clause_stage(const SiftAggInput *in, const Expr *clause)
{
	SiftAggInput scratch = *in;
	SiftTextQual q;

	if (text_slot(&scratch, clause, &q) >= 0)
		return SIFT_BQ_TEXT;
	if (sift_agg_bq_step(clause) > 0)
		return SIFT_BQ_STEP;
	if (sift_agg_pgexpr_exec((const Node *) clause))
		return SIFT_BQ_PGX;
	if (machine_runs(in, clause))
		return SIFT_BQ_VX;
	return SIFT_BQ_PG;
}

/* True if all SIFT_BQ_VX clauses compile as one program with no deferred insets that would run after later raising ops */
bool
sift_agg_bq_vx_stable(const SiftAggInput *in, const List *quals)
{
	List	   *machine = NIL;
	SiftAggInput scratch = *in;
	SiftAggVexpr vx;
	MemoryContext trial;
	bool		ok;

	foreach_ptr(Expr, clause, quals)
		if (sift_agg_bq_clause_stage(in, clause) == SIFT_BQ_VX)
			machine = lappend(machine, clause);
	if (machine == NIL)
		return true;
	trial = AllocSetContextCreate(CurrentMemoryContext, "sift batch qual stage probe", ALLOCSET_SMALL_SIZES);
	ok = machine_compile(trial, machine, &scratch, &vx) && vx.ninsets == 0;
	MemoryContextDelete(trial);
	list_free(machine);
	return ok;
}

int64
sift_agg_bq_step(const Expr *clause)
{
	const Var  *col;
	SiftTextQual q;
	const Var  *column;
	bool		local;

	return sift_agg_pgexpr_exec((const Node *) clause) || sift_text_qual_of((const Node *) clause, SIFT_AGG_BQ_RELID, &q, &column) ? 0 :
		sift_agg_calendar_step((const Node *) clause, SIFT_AGG_BQ_RELID, &col, &local);
}

/* the clause of a calendar step, opened over the input: the machine runs it when it can, else PostgreSQL's executor */
static void
step_open(SiftAggBq *bq, MemoryContext cx, Expr *clause, BqStep *st)
{
	const Var  *col;
	List	   *qual = list_make1(clause);

	sift_agg_step_open(cx, (const Node *) clause, SIFT_AGG_BQ_RELID, &st->step, &col);

	if (!machine_eligible(clause) || !machine_compile(cx, qual, &bq->in, &st->vx))
		st->pg = sift_agg_pgqual_open(cx, qual, &bq->in, NULL);
	list_free(qual);
	st->slot = sift_agg_input_add_var(&bq->in, col);
	SIFT_INVARIANT(st->slot >= 0, "the scan decodes the column of a calendar step of relation %u", bq->in.indexoid);
}

bool
sift_agg_bq_runs_pg(const SiftAggInput *in, const Expr *clause)
{
	SiftAggInput scratch = *in;
	SiftTextQual q;

	return text_slot(&scratch, clause, &q) < 0 && (sift_agg_pgexpr_exec((const Node *) clause) || !machine_runs(in, clause));
}

List *
sift_agg_bq_pg_clauses(const IndexOptInfo *ix, const List *vqual)
{
	SiftAggInput in = {.indexoid = ix->indexoid};
	List	   *pg = NIL;

	if (vqual == NIL)
		return NIL;
	sift_agg_input_init_info(&in, ix);
	foreach_ptr(Expr, clause, (List *) vqual)
		if (sift_agg_bq_runs_pg(&in, clause))
			pg = lappend(pg, clause);
	return pg;
}

static BqText *
push_text(SiftAggBq *bq, MemoryContext cx)
{
	if (bq->ntext == bq->text_cap)
	{
		bq->text_cap = bq->text_cap ? bq->text_cap * 2 : 8;
		bq->text = bq->text ? repalloc(bq->text, (Size) bq->text_cap * sizeof(BqText)) :
			MemoryContextAllocZero(cx, (Size) bq->text_cap * sizeof(BqText));
	}
	return &bq->text[bq->ntext++];
}

static BqStep *
push_step(SiftAggBq *bq, MemoryContext cx)
{
	BqStep	   *st;

	if (bq->nstep == bq->step_cap)
	{
		bq->step_cap = bq->step_cap ? bq->step_cap * 2 : 8;
		bq->step = bq->step ? repalloc(bq->step, (Size) bq->step_cap * sizeof(BqStep)) :
			MemoryContextAllocZero(cx, (Size) bq->step_cap * sizeof(BqStep));
	}
	st = &bq->step[bq->nstep++];
	memset(st, 0, sizeof(*st));
	return st;
}

static bool
machine_open(SiftAggBq *bq, MemoryContext cx, const List *clauses)
{
	MemoryContext trial = AllocSetContextCreate(cx, "sift batch qual program", ALLOCSET_SMALL_SIZES);
	const bool	ok = machine_compile(trial, clauses, &bq->in, &bq->vx);

	if (!ok)
		MemoryContextDelete(trial);
	return ok;
}

/* compile all eligible clauses once; on failure, drop uncompilable clauses in O(Q) and binary-search the longest compiling prefix */
static void
open_machine(SiftAggBq *bq, MemoryContext cx, List *machine, List **pg)
{
	List	   *valid = NIL;
	int			lo,
				hi;

	if (machine == NIL)
		return;
	if (machine_open(bq, cx, machine))
	{
		bq->has_vx = true;
		return;
	}
	foreach_ptr(Expr, clause, machine)
	{
		if (machine_runs(&bq->in, clause))
			valid = lappend(valid, clause);
		else
			*pg = lappend(*pg, clause);
	}
	if (valid == NIL)
		return;
	if (machine_open(bq, cx, valid))
	{
		bq->has_vx = true;
		list_free(valid);
		return;
	}
	lo = 0;
	hi = list_length(valid) - 1;
	while (lo < hi)
	{
		const int	mid = (lo + hi + 1) / 2;
		List	   *pref = list_copy_head(valid, mid);
		SiftAggInput scratch = bq->in;
		SiftAggVexpr probe;
		MemoryContext trial = AllocSetContextCreate(cx, "sift batch qual probe", ALLOCSET_SMALL_SIZES);
		const bool	ok = machine_compile(trial, pref, &scratch, &probe);

		MemoryContextDelete(trial);
		list_free(pref);
		if (ok)
			lo = mid;
		else
			hi = mid - 1;
	}
	if (lo > 0)
	{
		List	   *pref = list_copy_head(valid, lo);

		if (machine_open(bq, cx, pref))
			bq->has_vx = true;
		else
			lo = 0;
		list_free(pref);
	}
	for (int i = lo; i < list_length(valid); i++)
		*pg = lappend(*pg, list_nth(valid, i));
	list_free(valid);
}

static SiftAggBq *
bq_open(MemoryContext cx, const List *quals, const SiftAggInput *in, SiftAggBqCol col, void *arg, SiftAggPgExpr *prepared, bool ordered)
{
	SiftAggBq   *bq = MemoryContextAllocZero(cx, sizeof(SiftAggBq));
	MemoryContext old = MemoryContextSwitchTo(cx);
	List	   *machine = NIL,
			   *pg = NIL,
			   *needs_exec = NIL;

	bq->in = *in;
	if (ordered)
	{
		bool		has_exec = false;

		foreach_ptr(Expr, clause, quals)
			has_exec |= sift_agg_pgexpr_exec((const Node *) clause);
		if (has_exec)
			needs_exec = list_copy(quals);
		else
			pg = list_copy(quals);
	}
	else
		foreach_ptr(Expr, clause, quals)
		{
			SiftTextQual tq;
			int			tslot;

			if ((tslot = text_slot(&bq->in, clause, &tq)) >= 0)
			{
				BqText	   *t = push_text(bq, cx);

				t->slot = tslot;
				t->clause_index = foreach_current_index(clause);
				t->q = tq;
			}
			else if (sift_agg_bq_step(clause) > 0)
				step_open(bq, cx, clause, push_step(bq, cx));
			else if (sift_agg_pgexpr_exec((const Node *) clause))
				needs_exec = lappend(needs_exec, clause);
			else if (machine_eligible(clause))
				machine = lappend(machine, clause);
			else
				pg = lappend(pg, clause);
		}
	open_machine(bq, cx, machine, &pg);
	list_free(machine);
	if (pg != NIL)
		bq->pg = sift_agg_pgqual_open(cx, pg, &bq->in, NULL);
	if (needs_exec != NIL)
	{
		SIFT_INVARIANT(prepared != NULL, "the node of the aggregate scan of relation %u prepared its batch quals that need the executor", in->indexoid);
		bq->pgx = sift_agg_pgqual_open(cx, needs_exec, &bq->in, prepared);
	}
	bq->ctx = sift_vexpr_ctx_new(cx);
	for (int i = 0; i < bq->in.ncols; i++)
	{
		bq->src[i] = col(arg, &bq->in.col[i]);
		SIFT_INVARIANT(bq->src[i] != NULL, "the scan decodes the columns of its batch quals");
		if (bq->in.col[i].type == SVEC_I32)
			bq->narrow[i] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(int32) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	}
	MemoryContextSwitchTo(old);
	return bq;
}

SiftAggBq *
sift_agg_bq_open(MemoryContext cx, const List *quals, const SiftAggInput *in, SiftAggBqCol col, void *arg, const struct SiftAggExec *exec, bool ordered)
{
	return bq_open(cx, quals, in, col, arg, exec != NULL ? exec->qual : NULL, ordered);
}

static bool
bqual_reads_raising(Node *n, void *context)
{
	return n != NULL && ((IsA(n, Var) && sift_agg_vatt_raises(((const Var *) n)->varattno)) || expression_tree_walker(n, bqual_reads_raising, context));
}

List *
sift_agg_bq_uncast(const List *quals)
{
	List	   *uncast = NIL;

	foreach_ptr(Node, q, quals)
		if (!bqual_reads_raising(q, NULL))
			uncast = lappend(uncast, q);
	if (list_length(uncast) < list_length(quals))
		return uncast;
	list_free(uncast);
	return NIL;
}

SiftAggBq *
sift_agg_bq_open_uncast(MemoryContext cx, const List *quals, const SiftAggInput *in, SiftAggBqCol col, void *arg, const struct SiftAggExec *exec, bool ordered)
{
	List	   *uncast = sift_agg_bq_uncast(quals);
	SiftAggBq   *bq = uncast != NIL ? bq_open(cx, uncast, in, col, arg, exec != NULL ? exec->qual_uncast : NULL, ordered) : NULL;

	list_free(uncast);
	return bq;
}

static void
filter_machine(SiftAggBq *bq, SiftBatchSel *bs)
{
	uint64		out[SIFT_VEC_WORDS];
	const SiftAggBatch b = {.n = bs->n_raw,.col = bq->col,.mask = bs->mask};
	uint16		left;

	for (int i = 0; i < bq->in.ncols; i++)
	{
		const SiftAggInCol *c = &bq->in.col[i];

		bq->col[i] = *bq->src[i];
		if (bq->src[i]->type != SVEC_DICT32)
			bq->col[i].type = c->type;
		bq->col[i].scale = c->scale;
		if (c->type == SVEC_I32 && bq->src[i]->type != SVEC_I32)
		{
			const int64 *wide = bq->src[i]->data;

			for (uint16 r = 0; r < bs->n_raw; r++)
				bq->narrow[i][r] = (int32) wide[r];
			bq->col[i].data = bq->narrow[i];
		}
	}
	left = sift_agg_vexpr_filter(bq->ctx, &bq->vx, &b, out);
	memcpy(bs->mask, out, sizeof(uint64) * ((bs->n_raw + 63) / 64));
	bs->n_active = left;
	bs->all_active = left == bs->n_raw;
	bs->has_sel = false;
}

/* the rows of bs whose string passes the qual; a NULL string passes none */
static void
filter_text(const BqText *t, const SiftVec *v, SiftBatchSel *bs)
{
	uint16		left = 0;

	const bool	is_dict = (v->type == SVEC_DICT32);
	const SiftGranuleDict *d = is_dict ? v->dict : NULL;
	const uint32 *codes = is_dict ? v->data : NULL;
	const SiftStrView *views = is_dict ? NULL : v->data;

	for (uint16 w = 0; w < (bs->n_raw + 63) / 64; w++)
	{
		uint64		keep = 0;

		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));
			const bool	valid = v->all_valid || ((v->valid[w] >> (r & 63)) & 1);

			if (!valid)
				continue;
			if (is_dict)
			{
				const uint32 c = codes[r];
				const uint8 *p = (const uint8 *) (d->bytes + d->off[c]);
				const uint32 len = d->off[c + 1] - d->off[c];

				keep |= (uint64) sift_text_qual_holds(&t->q, p, len) << (r & 63);
			}
			else
				keep |= (uint64) sift_text_qual_holds(&t->q, (const uint8 *) sift_vstr_bytes(&views[r]), views[r].len) << (r & 63);
		}
		bs->mask[w] = keep;
		left += (uint16) sift_pc64(keep);
	}
	bs->n_active = left;
	bs->all_active = left == bs->n_raw;
	bs->has_sel = false;
}

/* the rows of bs whose run's first row passes the clause */
static void
filter_step(SiftAggBq *bq, BqStep *st, SiftBatchSel *bs)
{
	SiftBatchSel heads;
	uint16		head_of[SIFT_VEC_LEN];
	uint64		pass[SIFT_VEC_WORDS];
	uint16		left = 0;

	sift_agg_step_runs(&st->step, bq->src[st->slot], bs, &heads, head_of);
	if (st->pg != NULL)
	{
		sift_agg_pgqual_filter(st->pg, &heads, bq->src);
		memcpy(pass, heads.mask, sizeof(pass));
	}
	else
	{
		const SiftAggBatch b = {.n = bs->n_raw,.col = bq->col,.mask = heads.mask};

		bq->col[st->slot] = *bq->src[st->slot];
		bq->col[st->slot].type = bq->in.col[st->slot].type;
		sift_agg_vexpr_filter(bq->ctx, &st->vx, &b, pass);
	}
	for (uint16 w = 0; w < (bs->n_raw + 63) / 64; w++)
	{
		uint64		keep = 0;

		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

			keep |= ((pass[head_of[r] >> 6] >> (head_of[r] & 63)) & 1) << (r & 63);
		}
		bs->mask[w] = keep;
		left += (uint16) sift_pc64(keep);
	}
	bs->n_active = left;
	bs->all_active = left == bs->n_raw;
	bs->has_sel = false;
}

void
sift_agg_bq_filter(SiftAggBq *bq, SiftBatchSel *bs)
{
	if (bs->n_active == 0)
		return;
	if (bq->has_vx)
		filter_machine(bq, bs);
	for (int i = 0; i < bq->nstep && bs->n_active > 0; i++)
		filter_step(bq, &bq->step[i], bs);
	for (int i = 0; i < bq->ntext && bs->n_active > 0; i++)
		filter_text(&bq->text[i], bq->src[bq->text[i].slot], bs);
	if (bq->pg != NULL)
		sift_agg_pgqual_filter(bq->pg, bs, bq->src);
	if (bq->pgx != NULL)
		sift_agg_pgqual_filter(bq->pgx, bs, bq->src);
}

void
sift_agg_bq_limit_text_pruning(SiftAggBq *bq, int safe_prefix, int nquals)
{
	bq->first_unsafe = safe_prefix;
	bq->end_unsafe = nquals;
}

const SiftTextQual *
sift_agg_bq_text(const SiftAggBq *bq, int *next, AttrNumber *attno)
{
	if (bq == NULL)
		return NULL;
	while (*next < bq->ntext)
	{
		const BqText *t = &bq->text[(*next)++];

		if (t->clause_index < bq->first_unsafe || t->clause_index >= bq->end_unsafe)
		{
			*attno = bq->in.col[t->slot].attno;
			return &t->q;
		}
	}
	return NULL;
}
