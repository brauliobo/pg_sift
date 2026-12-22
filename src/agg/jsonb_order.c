/*
 * agg/jsonb_order.c - where the scan may raise the error of `(doc ->> 'key')::float8` (or `::bool`, `::int4`) for a row whose key holds a text that is no number (no boolean) or a container (the leaf of the key cannot
 * hold it: the scan reads it from the exception of its chunk and converts it as PostgreSQL does). PostgreSQL raises only for a row that reaches the cast: one that the conditions of the WHERE it tests
 * before, which its own plan orders by cost and then by position, keep. The scan decides its scan keys on every row first and converts the others on the rows they keep, so it raises for the same rows
 * only when no other condition of the statement can drop a row after the cast has run; a format that raises only for the rows its batch quals keep (SiftJsonbOps.raise_after_quals) lets those run too, and
 * converts the value of a WHERE clause on the rows its other batch quals keep, which PostgreSQL tests before it, when those raise no error of their own. An unnest that reads a row whose cast raises
 * from the heap has its WHERE clauses decide it there in PostgreSQL's order: the casts of several members, and batch quals or tests of the elements PostgreSQL tests
 * before or after them, raise as PostgreSQL does.
 */
/* check-memory: allow-allocs every list here follows the quals of one statement, not the rows of the table */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/plan/int.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/expr/pg.h"
#include "agg/ext.h"
#include "agg/jsonb_check.h"
#include "agg/safety.h"
#include "agg/star/star.h"
#include "agg/unnest/jsonb.h"

static bool
raising_attno(int attno)
{
	return sift_agg_vatt_raises(attno);
}

/* the read of a member of a document by a path (SiftAggCol.jmember), its virtual attribute past the leaves */
static int
member_read(int attno)
{
	return SIFT_AGG_JVIRT_SPAN + attno - SIFT_AGG_JMEMBER_VATT;
}

/*
 * The read of a column whose conversion raises for some value, as the member of the bitmaps of reads (-1: none): the float8 or bool cast of a key of a document (its leaf), or the cast of a member
 * that the scan reads by a path, which raises for a value that is no number
 */
static int
raising_read(const SiftAggCol *c)
{
	if (c->jmember > 0)
		return c->typid != TEXTOID && c->typid != JSONBOID && (c->typid != BOOLOID || c->jsonb_cast) ? member_read(sift_agg_col_input_attno(c)) : -1;
	if (c->jleaf > 0 && !c->jtype && (c->typid == FLOAT8OID || c->typid == FLOAT4OID || c->typid == BOOLOID || c->jint))
		return c->jleaf - 1;
	return -1;
}

static int
col_raising_read(const AggPlan *p, const SiftAggCol *c)
{
	const int	r = raising_read(c);

	return r >= 0 && sift_agg_json_check_safe(p, c) ? -1 : r;
}

static bool
vatt_raising(const AggPlan *p, int attno)
{
	return (raising_attno(attno) || sift_agg_vatt_is_member(attno)) && !sift_agg_json_check_vatt_safe(p, attno);
}

/* the FILTER of the aggregate is the presence of the one key it reads a value of that raises: a row the FILTER drops has not the key, so no value to convert */
static bool
filter_is_presence(const SiftAggSpec *s, int fclause, const Bitmapset *own)
{
	const List *quals = list_nth(s->filter, fclause - 1);
	const OpExpr *op = list_length(quals) == 1 ? linitial(quals) : NULL;
	const Var  *v = op != NULL && IsA(op, OpExpr) && list_length(op->args) == 2 ? linitial(op->args) : NULL;
	const Const *c = v != NULL ? lsecond(op->args) : NULL;

	return v != NULL && IsA(v, Var) && sift_agg_vatt_is_presence(v->varattno) && IsA(c, Const) && DatumGetBool(c->constvalue) && bms_num_members(own) == 1 &&
		bms_is_member(sift_agg_vatt_leaf(v->varattno), own);
}

/* an expression that evaluates its operands in an order, or not at all, so that a cast under it runs for fewer rows than the scan converts */
static bool
short_circuits(Node *n, void *context)
{
	if (n == NULL)
		return false;
	return IsA(n, CaseExpr) || IsA(n, CoalesceExpr) || IsA(n, BoolExpr) || IsA(n, MinMaxExpr) || IsA(n, RowCompareExpr) || IsA(n, JsonExpr) ||
		expression_tree_walker(n, short_circuits, context);
}

typedef struct Reads
{
	const AggPlan *p;
	const SiftAggSpec *s;
	Bitmapset  *leaves;
	bool		inputs;			/* an expression of SiftAggSpec.pgexpr, whose Vars are its inputs: the inputs read, not the reads */
	bool		rcols;			/* an expression of SiftAggExt (kexpr/resid/on/jexpr), whose Vars index x->rcol */
	const List *ints;			/* inputs: the ints of the item, which say what each input is */
	bool		guarded;		/* a read counts as always made because a test of its key comes first: the scan raises it in the order of its columns, not of the expression */
} Reads;

static void
note_col(const AggPlan *p, Bitmapset **leaves, const SiftAggCol *c)
{
	const int	read = col_raising_read(p, c);

	if (read >= 0)
		*leaves = bms_add_member(*leaves, read);
}

/* a Var of the virtual attributes of the keys of a document or of the columns of the elements that reads a value that raises */
static void
note_var(Reads *r, const Var *v)
{
	if (r->rcols)
	{
		if (r->s->ext != NULL && v->varattno >= 1 && v->varattno <= r->s->ext->nrcol)
			note_col(r->p, &r->leaves, &r->s->ext->rcol[v->varattno - 1]);
	}
	else if (r->inputs)
		r->leaves = bms_add_member(r->leaves, v->varattno);
	else if (sift_agg_vatt_is_member(v->varattno))
	{
		if (!sift_agg_json_check_vatt_safe(r->p, v->varattno))
			r->leaves = bms_add_member(r->leaves, member_read(v->varattno));
	}
	else if (raising_attno(v->varattno))
	{
		if (!sift_agg_json_check_vatt_safe(r->p, v->varattno))
			r->leaves = bms_add_member(r->leaves, sift_agg_vatt_leaf(v->varattno));
	}
	else if (v->varattno >= SIFT_AGG_ELEM_VATT && v->varattno < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS)
		note_col(r->p, &r->leaves, &(SiftAggCol) {.typid = v->vartype,.src = SAGG_SRC_ELEM,.slot = v->varattno - SIFT_AGG_ELEM_VATT});
}

typedef struct RaisingVarsCtx
{
	const AggPlan *p;
	List	   *vars;
} RaisingVarsCtx;

/* the Vars of an expression whose conversion can raise: a key of a document as a type, a member of a map */
static bool
raising_vars(Node *n, RaisingVarsCtx *ctx)
{
	if (n != NULL && IsA(n, Var) && vatt_raising(ctx->p, ((const Var *) n)->varattno))
		ctx->vars = list_append_unique(ctx->vars, n);
	return n != NULL && !IsA(n, Var) && expression_tree_walker(n, raising_vars, ctx);
}

/* the reads that raise of an expression */
static bool
reads_raising_var(Node *n, Reads *r)
{
	if (n != NULL && IsA(n, Var))
		note_var(r, (const Var *) n);
	return n != NULL && !IsA(n, Var) && expression_tree_walker(n, reads_raising_var, r);
}

/* the read that raises of an input of an SiftAggSpec.pgexpr item (attno, c), -1: none */
static int
input_read(const AggPlan *p, int attno, const SiftAggCol *c)
{
	if (sift_agg_vatt_is_member(attno))
		return sift_agg_json_check_vatt_safe(p, attno) ? -1 : member_read(attno);
	if (raising_attno(attno))
		return sift_agg_json_check_vatt_safe(p, attno) ? -1 : sift_agg_vatt_leaf(attno);
	return col_raising_read(p, c);
}

/* the read that raises of input idx (1-based) of an SiftAggSpec.pgexpr item, -1: none */
static int
input_leaf(const AggPlan *p, const List *ints, int idx)
{
	const int	i = 1 + (idx - 1) * SIFT_AGG_PGX_INTS;
	const SiftAggCol in = {.typid = (Oid) list_nth_int(ints, i + 1),.src = (SiftAggSrc) list_nth_int(ints, i + 3),.slot = list_nth_int(ints, i + 4)};

	return input_read(p, list_nth_int(ints, i), &in);
}

/* the leaf whose key the test n is the presence of (`doc ? 'k'`, alone or `= true`), -1: none */
static int
presence_leaf(const Reads *r, Node *n)
{
	const OpExpr *op = IsA(n, OpExpr) ? (const OpExpr *) n : NULL;
	int			attno;

	if (op != NULL && list_length(op->args) == 2 && IsA(lsecond(op->args), Const) && DatumGetBool(((const Const *) lsecond(op->args))->constvalue))
		n = linitial(op->args);
	if (!IsA(n, Var))
		return -1;
	attno = r->inputs ? list_nth_int(r->ints, 1 + (((const Var *) n)->varattno - 1) * SIFT_AGG_PGX_INTS) : ((const Var *) n)->varattno;
	return sift_agg_vatt_is_presence(attno) ? sift_agg_vatt_leaf(attno) : -1;
}

static bool always_reads(Node *n, Reads *r);

/*
 * the reads that raise of n, evaluated only for the rows that hold the key of leaf (a test of its presence came first): those of that leaf are evaluated on every row that can raise them, a row
 * without the key reading NULL
 */
static void
guarded_reads(Node *n, Reads *r, int leaf)
{
	Reads		g = {r->p, r->s,.inputs = r->inputs,.ints = r->ints};
	int			m = -1;

	if (leaf < 0)
		return;
	(void) always_reads(n, &g);
	while ((m = bms_next_member(g.leaves, m)) >= 0)
		if ((r->inputs ? input_leaf(r->p, r->ints, m) : m) == leaf)
		{
			r->leaves = bms_add_member(r->leaves, m);
			r->guarded = true;
		}
}

/* the reads that raise of the conjuncts of an AND that PostgreSQL meets on every row: the first one's, and the second one's of the key the first tests the presence of */
static void
always_conjuncts(List *quals, Reads *r)
{
	if (quals == NIL)
		return;
	(void) always_reads(linitial(quals), r);
	if (list_length(quals) > 1)
		guarded_reads(lsecond(quals), r, presence_leaf(r, linitial(quals)));
}

/*
 * the reads that raise that PostgreSQL evaluates on every row an expression meets: the first operand of an AND (and the second's under a test of its key), OR or NOT, the first condition of a
 * CASE (and its result's under a test of its key), nothing else under an expression that may skip its operands
 */
static int
neg_presence_leaf(const Reads *r, Node *n)
{
	if (is_notclause(n))
		return presence_leaf(r, (Node *) get_notclausearg((Expr *) n));
	return -1;
}

static bool
always_reads(Node *n, Reads *r)
{
	if (n == NULL || IsA(n, MinMaxExpr))
		return false;
	if (IsA(n, CoalesceExpr))
	{
		const CoalesceExpr *c = (const CoalesceExpr *) n;

		if (c->args != NIL)
			(void) always_reads((Node *) linitial(c->args), r);
		return false;
	}
	if (IsA(n, RowCompareExpr))
	{
		const RowCompareExpr *rc = (const RowCompareExpr *) n;

		if (rc->largs != NIL)
			(void) always_reads((Node *) linitial(rc->largs), r);
		if (rc->rargs != NIL)
			(void) always_reads((Node *) linitial(rc->rargs), r);
		return false;
	}
	if (IsA(n, JsonExpr))
	{
		(void) always_reads(((const JsonExpr *) n)->formatted_expr, r);
		return false;
	}
	if (IsA(n, CaseExpr))
	{
		const CaseExpr *c = (const CaseExpr *) n;

		if (c->arg != NULL)
			(void) always_reads((Node *) c->arg, r);
		else if (c->args != NIL)
		{
			const CaseWhen *w = linitial(c->args);

			(void) always_reads((Node *) w->expr, r);
			guarded_reads((Node *) w->result, r, presence_leaf(r, (Node *) w->expr));
			if (list_length(c->args) == 1 && c->defresult != NULL)
				guarded_reads((Node *) c->defresult, r, neg_presence_leaf(r, (Node *) w->expr));
		}
		return false;
	}
	if (IsA(n, Var))
		note_var(r, (const Var *) n);
	if (is_andclause(n))
		always_conjuncts(((BoolExpr *) n)->args, r);
	else if (IsA(n, BoolExpr))
		(void) always_reads(linitial(((const BoolExpr *) n)->args), r);
	return !IsA(n, Var) && !IsA(n, BoolExpr) && expression_tree_walker(n, always_reads, r);
}

static Bitmapset *
expr_leaves(const AggPlan *p, const SiftAggSpec *s, const Expr *e)
{
	Reads		r = {p, s};

	(void) reads_raising_var((Node *) e, &r);
	return r.leaves;
}

static bool filter_quiet(const SiftAggSpec *s, int f);

/* format can raise a FILTER-guarded aggregate argument error only for rows that pass its FILTER */
static bool
filter_arg_raise_ok(const AggPlan *p)
{
	if (!p->ops->jsonb->raise_after_filter)
		return false;
	if (p->xseed == NULL)
		return true;
	return !p->xseed->unnest ? p->ops->jsonb->raise_in_groups :
		p->xseed->row_tests ? p->ops->jsonb->tests_raise_in_groups : p->ops->jsonb->unnest_raise_rows;
}

/* format can gate a raising JSONB cast in a later FILTER conjunct on the preceding conjuncts (Format 2) */
static bool
filter_conjunct_raise_ok(const AggPlan *p)
{
	return filter_arg_raise_ok(p) && p->ops->jsonb->raise_in_groups;
}

/* every raising read of q is evaluated unconditionally within its own top-level conjunct or flat OR arm */
static bool
filter_arm_always(const AggPlan *p, const SiftAggSpec *s, Node *q, bool *guarded)
{
	Bitmapset  *qreads;
	Reads		qalways = {p, s};

	if (is_orclause(q))
	{
		foreach_ptr(Node, arm, ((const BoolExpr *) q)->args)
			if (!filter_arm_always(p, s, arm, guarded))
				return false;
		return true;
	}
	qreads = expr_leaves(p, s, (const Expr *) q);
	if (qreads == NULL)
		return true;
	(void) always_reads(q, &qalways);
	if (!bms_is_subset(qreads, qalways.leaves))
		return false;
	*guarded |= qalways.guarded;
	return true;
}

static bool
filter_conjuncts_always(const AggPlan *p, const SiftAggSpec *s, const List *quals, bool *guarded)
{
	foreach_ptr(Node, q, quals)
		if (!filter_arm_always(p, s, q, guarded))
			return false;
	return true;
}

/*
 * The reads that raise of the FILTER clauses: PostgreSQL evaluates the conjuncts of a FILTER in their order and stops at the first that is false, so the scan, which converts a value on every row it
 * keeps, raises as PostgreSQL does only for a read the first conjunct makes on every row — or when Format 2 gates later top-level conjuncts on the preceding quiet conjuncts (filtered: a clause reads another)
 */
static Bitmapset *
filter_leaves(const AggPlan *p, const SiftAggSpec *s, bool *filtered, bool *guarded)
{
	Bitmapset  *leaves = NULL;

	foreach_ptr(List, quals, s->filter)
	{
		Reads		always = {p, s};
		Bitmapset  *reads = expr_leaves(p, s, (const Expr *) quals);

		always_conjuncts(quals, &always);
		if (!bms_is_subset(reads, always.leaves))
		{
			const int	f = foreach_current_index(quals) + 1;

			if (!(filter_conjunct_raise_ok(p) && filter_quiet(s, f) && filter_conjuncts_always(p, s, quals, guarded)))
				*filtered = true;
		}
		*guarded |= always.guarded;
		leaves = bms_union(leaves, reads);
	}
	return leaves;
}

/* the reads that raise of a column an aggregate takes: its own, or of a derived one those of what the derivation computes it from */
static void
note_arg(const AggPlan *p, const SiftAggSpec *s, Bitmapset **own, Bitmapset **derived, const SiftAggCol *c)
{
	const SiftAggDerive *d = c->derive > 0 ? &s->derive[c->derive - 1] : NULL;
	SiftAggPgItem it;

	if (d == NULL)
		note_col(p, own, c);
	else if (d->kind != SVD_PG_EXPR)
	{
		note_col(p, derived, &d->src);
		for (int i = 0; i < d->ncond; i++)
			note_col(p, derived, &d->cond[i]);
	}
	else
	{
		sift_agg_pgexpr_item(s, d, &it);
		for (int i = 0; i < it.nin; i++)
			if (input_read(p, it.col[i].attno, &it.col[i]) >= 0)
				*derived = bms_add_member(*derived, input_read(p, it.col[i].attno, &it.col[i]));
	}
}

/* the reads that raise the first conjunct of FILTER clause f makes on every row: PostgreSQL meets their error there before the aggregate casts anything */
static Bitmapset *
filter_always(const AggPlan *p, const SiftAggSpec *s, int f)
{
	Reads		always = {p, s};

	always_conjuncts(list_nth(s->filter, f - 1), &always);
	return always.leaves;
}

/* FILTER clause f raises no error of its own: neither the clause nor an expression the scan computes for it (SiftAggSpec.pgexpr) applies a function that may raise */
static bool
filter_quiet(const SiftAggSpec *s, int f)
{
	if (contain_leaked_vars(list_nth(s->filter, f - 1)))
		return false;
	if (s->ext != NULL && s->ext->jexpr != NIL && contain_leaked_vars((Node *) s->ext->jexpr))
		return false;
	foreach_ptr(List, item, s->pgexpr)
	{
		const Node *expr = linitial(item);

		if (IsA(expr, OpExpr))
		{
			const OpExpr *op = (const OpExpr *) expr;

			if (get_opcode(op->opno) == F_JSONB_EXISTS && IsA(linitial(op->args), Var) && IsA(lsecond(op->args), Const))
				continue;
		}
		if (contain_leaked_vars(unconstify(Node *, expr)))
			return false;
	}
	return true;
}

/*
 * The FILTER of aggregate a decides for each row whether PostgreSQL casts its argument, and the scan casts it for every row: it raises where PostgreSQL does not unless the FILTER raises the same
 * error first or keeps only the rows that hold the key, or the format raises the error of a column only for the rows the FILTER of an aggregate that reads it keeps (SiftJsonbOps.raise_after_filter)
 * and the FILTER raises nothing of its own, which the scan would meet before the cast of an earlier row. A derivation computes its value from the column for every row
 */
static bool
filter_misses_raise(const AggPlan *p, const SiftAggCall *a, const Bitmapset *own, const Bitmapset *derived)
{
	const Bitmapset *always = filter_always(p, &p->spec, a->fclause);

	if (bms_is_subset(own, always) && bms_is_subset(derived, always))
		return false;
	return derived != NULL || !(filter_is_presence(&p->spec, a->fclause, own) || (filter_arg_raise_ok(p) && filter_quiet(&p->spec, a->fclause)));
}

/* made, pairs of a read and a type, holds read as type: an expression converts it so on every row, and PostgreSQL meets that error in the row whatever another expression skips */
static bool
converted(const List *made, int read, Oid type)
{
	bool		found = false;

	for (int i = 0; i + 1 < list_length(made); i += 2)
		found |= list_nth_int(made, i) == read && (Oid) list_nth_int(made, i + 1) == type;
	return found;
}

static bool
rcol_in_list(Node *n, void *attno)
{
	return n != NULL && ((IsA(n, Var) && ((const Var *) n)->varattno == *(const int *) attno) || expression_tree_walker(n, rcol_in_list, attno));
}

static bool
rcol_in_join(const SiftAggExt *x, int idx)
{
	int			att = idx + 1;

	if (rcol_in_list((Node *) x->resid, &att) || rcol_in_list((Node *) x->jexpr, &att) || rcol_in_list((Node *) x->kexpr, &att))
		return true;
	for (int d = 0; d < x->ndims; d++)
		if (rcol_in_list((Node *) x->on[d], &att))
			return true;
	return false;
}

static bool
is_array_length_col(const AggPlan *p, const SiftAggCol *c)
{
	const SiftColSchema *sch = p->leaves.schema;

	return c->jmember > 0 && c->jleaf > 0 && sch != NULL && c->jleaf <= sch->ncols &&
		sch->cols[c->jleaf - 1].kind == SIFT_COLK_GROUP;
}

/* Format 2 star join and row-test unnest evaluate rewritten jexpr on raising rows in exact PG short-circuit order when every skipped raising rcol is a jsonb_array_length member and jexpr has no other raising ops */
static bool
jexpr_lazy_ok(const AggPlan *p, const SiftAggSpec *s, const Bitmapset *skipped)
{
	Bitmapset  *lazy = NULL;

	if (!(s->ext->unnest ? (s->ext->row_tests && p->ops->jsonb->tests_raise_in_groups) : p->ops->jsonb->raise_in_groups) || s->rows ||
		contain_leaked_vars((Node *) s->ext->jexpr) || contain_subplans((Node *) s->ext->jexpr))
		return false;
	for (int i = 0; i < s->ext->nrcol; i++)
		if (is_array_length_col(p, &s->ext->rcol[i]))
			note_col(p, &lazy, &s->ext->rcol[i]);
	return bms_is_subset(skipped, lazy);
}

static bool
join_exprs_computed(const AggPlan *p, const SiftAggSpec *s, List *exprs, bool allow_lazy)
{
	foreach_ptr(Expr, e, exprs)
	{
		Reads		all = {p, s, .rcols = true};
		Reads		always = {p, s, .rcols = true};

		if (!short_circuits((Node *) e, NULL))
			continue;
		(void) reads_raising_var((Node *) e, &all);
		(void) always_reads((Node *) e, &always);
		if (!bms_is_subset(all.leaves, always.leaves) &&
			!(allow_lazy && jexpr_lazy_ok(p, s, bms_difference(all.leaves, always.leaves))))
			return true;
	}
	return false;
}

/* the leaves the scan converts outside its quals, for the rows it keeps: the keys, the arguments and what is computed from them */
static Bitmapset *
read_leaves(const AggPlan *p, bool *filtered, bool *computed, bool *guarded)
{
	const SiftAggSpec *s = &p->spec;
	List	   *made = NIL;
	Bitmapset  *leaves = filter_leaves(p, s, filtered, guarded);

	for (int i = 0; i < s->nkeys; i++)
		note_col(p, &leaves, &s->key[i]);
	for (int i = 0; s->ext != NULL && p->ops != NULL && p->ops->jsonb != NULL && i < s->ext->nrcol; i++)
		if (!(s->ext->unnest && !s->ext->row_tests && p->ops->jsonb->unnest_raise_rows) && (p->ops->jsonb->raise_in_groups || rcol_in_join(s->ext, i)))
			note_col(p, &leaves, &s->ext->rcol[i]);
	if (s->ext != NULL && p->ops != NULL && p->ops->jsonb != NULL)
	{
		*computed |= join_exprs_computed(p, s, s->ext->kexpr, false) || join_exprs_computed(p, s, s->ext->resid, false) || join_exprs_computed(p, s, s->ext->jexpr, true);
		for (int d = 0; d < s->ext->ndims; d++)
			*computed |= join_exprs_computed(p, s, s->ext->on[d], false);
	}
	for (int a = 0; a < s->naggs; a++)
	{
		Bitmapset  *own = NULL,
				   *derived = NULL;

		note_arg(p, s, &own, &derived, &s->agg[a].arg);
		note_arg(p, s, &own, &derived, &s->agg[a].arg2);
		for (int c = 0; c < s->agg[a].nxcols; c++)
			note_arg(p, s, &own, &derived, &s->agg[a].xcol[c]);
		*filtered |= (own != NULL || derived != NULL) && s->agg[a].fclause != 0 && filter_misses_raise(p, &s->agg[a], own, derived);
		if (col_raising_read(p, &s->agg[a].arg) >= 0 && (s->agg[a].fclause == 0 || filter_is_presence(s, s->agg[a].fclause, own)))
			made = lappend_int(lappend_int(made, col_raising_read(p, &s->agg[a].arg)), (int) s->agg[a].arg.typid);
		leaves = bms_union(leaves, bms_union(own, derived));
	}
	for (int d = 0; d < s->nderive; d++)
		note_col(p, &leaves, &s->derive[d].src);
	for (int pass = 0; pass < 2; pass++)
		foreach_ptr(List, item, s->pgexpr)
		{
			const List *ints = lsecond(item);
			Reads		always = {p, s,.inputs = true,.ints = ints};

			(void) always_reads(linitial(item), &always);
			*guarded |= always.guarded;
			for (int i = 1; i < list_length(ints); i += SIFT_AGG_PGX_INTS)
			{
				const SiftAggCol in = {.typid = (Oid) list_nth_int(ints, i + 1),.src = (SiftAggSrc) list_nth_int(ints, i + 3),.slot = list_nth_int(ints, i + 4)};
				const int	read = input_read(p, list_nth_int(ints, i), &in);
				const bool	every = bms_is_member(1 + (i - 1) / SIFT_AGG_PGX_INTS, always.leaves);

				if (read < 0 || (pass == 0 && !every))
					continue;
				if (pass == 0)
					made = lappend_int(lappend_int(made, read), (int) in.typid);
				else
					*computed |= !every && !converted(made, read, in.typid) && short_circuits(linitial(item), NULL);
				leaves = bms_add_member(leaves, read);
			}
		}
	return leaves;
}

/* the batch quals other than the one that casts raise no error (their functions are leakproof): the cast's error is the first PostgreSQL raises, whichever row it is */
static bool
others_quiet(const AggPlan *p, const SiftAggSpec *s)
{
	foreach_ptr(Node, q, s->vqual)
		if (expr_leaves(p, s, (const Expr *) q) == NULL && contain_leaked_vars(q))
			return false;
	return true;
}

/* a join of dimensions that drops fact rows after the scan converted them: an inner, semi, anti or right one, or a condition of the join no key says (a format may raise the cast of a WHERE clause at once, as PostgreSQL tests the quals of the fact table before the join, and hold the errors of the reads of its rows until they reach the groups, SiftJsonbOps.raise_in_groups) */
static bool
join_drops_rows(const SiftAggExt *x)
{
	bool		drops = x != NULL && x->resid != NIL;

	for (int d = 0; x != NULL && d < x->ndims; d++)
		drops |= !sift_star_keeps_fact(x->dim[d].mode);
	return drops;
}

/*
 * the scan raises the errors of its reads of a row (not of its quals: casts says those) for the rows that reach the groups through the join: a star join of a format that holds them there
 * (SiftJsonbOps.raise_in_groups), an unnest of tests alone (SiftJsonbOps.tests_raise_in_groups, whose late_reads gate raises in reach_groups after every dimension), or a lateral unnest of one
 * that preserves no dimension and tests no condition after its keys (SiftJsonbOps.unnest_raise_rows)
 */
static bool
raises_in_groups(const AggPlan *p, const List *casts, const Bitmapset *other, bool raise_rows)
{
	const SiftAggExt *x = p->xseed;
	bool		held = casts == NIL && x->resid == NIL &&
		(x->row_tests ? p->ops->jsonb->tests_raise_in_groups : p->ops->jsonb->unnest_raise_rows);

	if (!x->unnest)
		return p->ops->jsonb->raise_in_groups;
	if (other == NULL && casts != NIL && (raise_rows || p->ops->jsonb->unnest_raise_rows))
		return true;
	if (x->row_tests)
		return held;
	for (int d = 0; d < x->ndims; d++)
		held &= !sift_star_preserves_dim(x->dim[d].mode);
	return held;
}

static double
clause_cost(PlannerInfo *root, const RestrictInfo *ri)
{
	QualCost	cost;

	cost_qual_eval_node(&cost, (Node *) ri->clause, root);
	return cost.startup + cost.per_tuple;
}

/* PostgreSQL's own plan of the statement tests every condition of the WHERE that casts nothing before the clause that casts: it costs less, or as much and is written first */
static bool
tested_before(PlannerInfo *root, const List *clauses, const List *casts, const RestrictInfo *cast)
{
	const double limit = clause_cost(root, cast);
	bool		before = true,
				written = false;

	foreach_node(RestrictInfo, ri, clauses)
	{
		written |= ri == cast;
		if (!ri->pseudoconstant && !list_member_ptr(casts, ri))
			before &= clause_cost(root, ri) < limit || (clause_cost(root, ri) == limit && !written);
	}
	return before;
}

/* the column reads a leaf of leaves as another type than type */
static bool
reads_else(const AggPlan *p, const SiftAggCol *c, const Bitmapset *leaves, Oid type)
{
	return col_raising_read(p, c) >= 0 && bms_is_member(col_raising_read(p, c), leaves) && c->typid != type;
}

/* every read of the leaves outside the WHERE converts as the clauses that cast them do (to type): a row raises the one error, whichever read PostgreSQL meets first */
static bool
reads_as(const AggPlan *p, const SiftAggSpec *s, const Bitmapset *leaves, Oid type)
{
	bool		filtered = false,
				guarded = false;
	bool		same = !bms_overlap(filter_leaves(p, s, &filtered, &guarded), leaves);

	for (int i = 0; i < s->nkeys; i++)
		same &= !reads_else(p, &s->key[i], leaves, type);
	for (int a = 0; a < s->naggs; a++)
	{
		same &= !reads_else(p, &s->agg[a].arg, leaves, type) && !reads_else(p, &s->agg[a].arg2, leaves, type);
		for (int c = 0; c < s->agg[a].nxcols; c++)
			same &= !reads_else(p, &s->agg[a].xcol[c], leaves, type);
	}
	for (int d = 0; d < s->nderive; d++)
		same &= !reads_else(p, &s->derive[d].src, leaves, InvalidOid);
	return same;
}

/* the clauses that cast come after the others, and none of them may skip its cast */
static bool
casts_last(const AggPlan *p, const List *clauses, const List *casts)
{
	foreach_node(RestrictInfo, cast, casts)
		if (short_circuits((Node *) sift_agg_guarded_qual(p->root, p->rel, cast), NULL) ||
			!tested_before(p->root, clauses, casts, cast))
			return false;
	return true;
}

/*
 * The errors the reads raise: of a key, its leaf; of members, the conversion (the text cast to float8, the cast of the jsonb to the type), which raises the one error for the members alike, as it
 * does for the rows of one key, whichever of them comes first
 */
static Bitmapset *
conversions(const SiftAggSpec *s, const Bitmapset *reads)
{
	Bitmapset  *out = NULL;
	int			r = -1;

	while ((r = bms_next_member(reads, r)) >= 0)
	{
		const SiftAggCol c = r < SIFT_AGG_JVIRT_SPAN ? (SiftAggCol) {0} : sift_agg_member_col(s, SIFT_AGG_JMEMBER_VATT + r - SIFT_AGG_JVIRT_SPAN);

		out = bms_add_member(out, r < SIFT_AGG_JVIRT_SPAN ? r : SIFT_AGG_JVIRT_SPAN + (c.jsonb_cast ? (int) c.typid : 0));
	}
	return out;
}

/*
 * The scan of the rows raises, for the first row whose casts raise, the error PostgreSQL meets first in it: the cast of the WHERE clause, then a read of the row the clause keeps
 * (sift_f2_agg_raise_kept, SiftJsonbOps.raise_after_quals). A read the clause makes too raises for no row it keeps, so the error is PostgreSQL's when the other reads convert alike; the unnest of a row converts a column at a
 * time, and its reads convert as the clause does
 */
static bool
one_error(const AggPlan *p, const Bitmapset *other, const Bitmapset *cast_reads)
{
	const SiftAggSpec *s = &p->spec;
	const bool	rows_first = p->ops->jsonb->raise_after_quals && (p->xseed == NULL || !p->xseed->unnest);

	return (rows_first && bms_num_members(conversions(s, bms_difference(other, cast_reads))) <= 1) || bms_is_subset(conversions(s, other), conversions(s, cast_reads));
}

/*
 * Every clause that casts is a batch qual, and a row whose cast raises is read from the heap so that PostgreSQL decides which of its quals raise.
 */
static bool
rows_raise(const AggPlan *p, const List *casts)
{
	bool		batch = p->xseed != NULL && p->xseed->unnest && p->ops->jsonb->raise_after_quals;

	foreach_node(RestrictInfo, ri, casts)
		batch &= list_member_ptr(p->batch_quals, ri);
	return batch;
}

/* the clauses of the table and the casts among them: those the scan tests before it casts, the batch quals and the tests of the elements but the casts left out when the rows raise (rows_raise) */
static List *
tested_first(const AggPlan *p, const List *casts, bool raise)
{
	List	   *out = NIL;

	foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
		if (!raise || list_member_ptr(casts, ri) || !(list_member_ptr(p->batch_quals, ri) || sift_agg_unnest_test_ri(p, ri)))
			out = lappend(out, ri);
	return out;
}

/* first comes before ri in clauses */
static bool
written_before(const List *clauses, const RestrictInfo *first, const RestrictInfo *ri)
{
	const RestrictInfo *seen = NULL;

	foreach_node(RestrictInfo, c, clauses)
		if (seen == NULL && (c == first || c == ri))
			seen = c;
	return seen == first;
}

/* PostgreSQL tests clause ri after clause first: it costs more, or as much and is written after */
static bool
tested_after(PlannerInfo *root, const List *clauses, const RestrictInfo *ri, const RestrictInfo *first)
{
	const double cost = clause_cost(root, ri),
				limit = clause_cost(root, first);

	return cost > limit || (cost == limit && written_before(clauses, first, ri));
}

/* PostgreSQL tests the elements after every cast, as a row read from the heap is tested (rows_raise) */
static bool
tests_after_casts(const AggPlan *p, const List *casts)
{
	bool		after = true;

	foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
		foreach_node(RestrictInfo, cast, casts)
			after &= !sift_agg_unnest_test_ri(p, ri) || tested_after(p->root, p->rel->baserestrictinfo, ri, cast);
	return after;
}

static bool
same_other_type(const AggPlan *p, const SiftAggCol *c, const Bitmapset *other, Oid *typid)
{
	const int	r = col_raising_read(p, c);

	if (r < 0 || !bms_is_member(r, other))
		return true;
	if (!OidIsValid(*typid))
		*typid = c->typid;
	return c->typid == *typid;
}

/*
 * A row Top-N (SiftAggSpec.rows) evaluates shredded JSON casts in batch/column order before derived expressions, while PostgreSQL evaluates sort keys, window functions and WHERE quals in its own order.
 * Refuse when more than one raising JSON conversion/type is read or any sort key, window function or batch qual still may raise outside those shredded JSON casts.
 */
static bool
rows_other_safe(AggPlan *p, const Bitmapset *other, const List *casts)
{
	const Query *q = p->root->parse;
	const SiftAggSpec *s = &p->spec;
	Oid			typid = InvalidOid;

	if (bms_num_members(conversions(s, other)) > 1)
		return false;
	for (int i = 0; i < s->nkeys; i++)
		if (!same_other_type(p, &s->key[i], other, &typid))
			return false;
	for (int a = 0; a < s->naggs; a++)
		if (!same_other_type(p, &s->agg[a].arg, other, &typid))
			return false;
	foreach_node(SortGroupClause, sgc, list_copy_head(q->sortClause, s->ntopk))
		if (agg_planned_expr_may_raise(p->root, sift_agg_strip_safe_json_casts(p, (Node *) sift_agg_plan_json_vars(p, (Expr *) get_sortgroupclause_expr(sgc, q->targetList), true))))
			return false;
	foreach_node(TargetEntry, te, q->targetList)
		if (contain_window_function((Node *) te->expr) &&
			agg_planned_expr_may_raise(p->root, sift_agg_strip_safe_json_casts(p, (Node *) sift_agg_plan_json_vars(p, te->expr, true))))
			return false;
	return casts != NIL || s->vqual == NIL || !agg_planned_qual_may_raise(p->root, sift_agg_strip_safe_json_casts(p, (Node *) s->vqual));
}

bool
sift_agg_json_cast_order_ok(AggPlan *p)
{
	const SiftAggSpec *s = &p->spec;
	bool		filtered = false,
				computed = false,
				guarded = false;
	Bitmapset  *other = read_leaves(p, &filtered, &computed, &guarded);
	List	   *casts = NIL,
			   *cast_vars = NIL;
	Bitmapset  *cast_leaves = NULL;
	bool		same_vars = true,
				raise;

	/* clauses that cast the same values to the same type (a range of a key) raise the same error, whichever of them PostgreSQL tests first */
	foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
	{
		Expr	   *e = ri->pseudoconstant ? NULL : sift_agg_plan_json_vars(p, ri->clause, true);
		Bitmapset  *leaves = e != NULL ? expr_leaves(p, s, e) : NULL;
		RaisingVarsCtx vctx = {.p = p,.vars = NIL};

		if (leaves == NULL)
			continue;
		(void) raising_vars((Node *) e, &vctx);
		same_vars &= casts == NIL || (list_difference(vctx.vars, cast_vars) == NIL && list_difference(cast_vars, vctx.vars) == NIL);
		casts = lappend(casts, ri);
		cast_vars = vctx.vars;
		cast_leaves = bms_union(cast_leaves, leaves);
	}
	raise = rows_raise(p, casts);
	if (!same_vars && !raise)
		return false;
	if (other != NULL && p->xseed != NULL && p->xseed->unnest && !p->ops->jsonb->unnest_raise_rows)
		return false;
	if (guarded && bms_num_members(conversions(s, bms_union(other, cast_leaves))) > 1)
		return false;
	if (join_drops_rows(p->xseed) && (casts != NIL || other != NULL) && !raises_in_groups(p, casts, other, raise))
		return false;
	if (s->rows && (other != NULL || casts != NIL) && !rows_other_safe(p, other, casts))
		return false;
	if (casts == NIL)
		return other == NULL || (!filtered && !computed && (s->vqual == NIL || p->ops->jsonb->raise_after_quals));
	return (list_length(s->vqual) == 1 || (p->ops->jsonb->raise_after_quals && others_quiet(p, s))) && !filtered && !computed && p->text == NULL && one_error(p, other, cast_leaves) &&
		(list_length(casts) == 1 || reads_as(p, s, cast_leaves, ((const Var *) linitial(cast_vars))->vartype)) && casts_last(p, tested_first(p, casts, raise), casts) && (!raise || tests_after_casts(p, casts));
}
