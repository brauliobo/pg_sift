/*
 * agg/jsonb_order.c - the FILTER of an aggregate that is the presence of the key it reads (agg/jsonb_order.c): a FILTER of one operator of one operand (a prefix operator) is no such test, and
 * its one operand is all that is read of it.
 */
#include "postgres.h"
#include "nodes/nodeFuncs.h"

#include "agg/expr/pg.h"
#include "postgres/ffi.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

bool
sift_agg_json_check_safe(const AggPlan *p, const SiftAggCol *c)
{
	(void) p;
	(void) c;
	return false;
}

bool
sift_agg_json_check_vatt_safe(const AggPlan *p, int attno)
{
	(void) p;
	(void) attno;
	return false;
}

int32
exprTypmod(const Node *expr)
{
	(void) expr;
	return -1;
}

RegProcedure
get_opcode(Oid opno)
{
	(void) opno;
	return InvalidOid;
}

bool
expression_tree_walker_impl(Node *node, tree_walker_callback walker, void *context)
{
	if (node == NULL)
		return false;
	if (IsA(node, OpExpr))
		return walker((Node *) ((OpExpr *) node)->args, context);
	if (IsA(node, List))
	{
		ListCell   *lc;

		foreach(lc, (List *) node)
		{
			if (walker((Node *) lfirst(lc), context))
				return true;
		}
	}
	return false;
}

/* a list of exactly n cells, so that ASan sees a read past its end */
static List *
list_of(int n, void **items)
{
	List	   *l = malloc(sizeof(List));

	*l = (List) {.type = T_List,.length = n,.max_length = n,.elements = malloc(sizeof(ListCell) * n)};
	for (int i = 0; i < n; i++)
		l->elements[i].ptr_value = items[i];
	return l;
}

static void
list_free_all(List *l)
{
	free(l->elements);
	free(l);
}

List *
lappend(List *list, void *datum)
{
	if (list == NIL)
	{
		list = malloc(sizeof(List));
		*list = (List) {.type = T_List,.length = 0,.max_length = 4,.elements = malloc(sizeof(ListCell) * 4)};
	}
	else if (list->length >= list->max_length)
	{
		list->max_length *= 2;
		list->elements = realloc(list->elements, sizeof(ListCell) * list->max_length);
	}
	list->elements[list->length++].ptr_value = datum;
	return list;
}

void
list_free(List *list)
{
	if (list != NIL)
	{
		free(list->elements);
		free(list);
	}
}

static void
test_prefix_operator_filter(void)
{
	Query		parse = {.type = T_Query};
	PlannerInfo root = {.type = T_PlannerInfo, .parse = &parse};
	RelOptInfo	rel = {.type = T_RelOptInfo};
	Var			v = {.xpr.type = T_Var,.varattno = 1};
	OpExpr		op = {.xpr.type = T_OpExpr,.args = list_of(1, (void *[]) {&v})};
	List	   *quals = list_of(1, (void *[]) {&op});
	SiftAggCall agg = {.fclause = 1,.arg = {.jleaf = 1,.jint = true,.typid = INT4OID}};
	AggPlan		p = {
		.root = &root,
		.rel = &rel,
		.spec = {
			.naggs = 1,
			.agg = &agg,
			.nfilters = 1,
			.filter = list_of(1, (void *[]) {quals})
		}
	};

	SIFT_CHECK(!sift_agg_json_cast_order_ok(&p));
	list_free_all(p.spec.filter);
	list_free_all(quals);
	list_free_all(op.args);
}

int
main(void)
{
	if (unit_wants("jsonb_order_prefix_filter"))
		test_prefix_operator_filter();
	puts("jsonb_order: ok");
	return 0;
}

/* Minimal AST host callback for sift_rs_json_cast_order_ok */
SiftStatus
sift_agg_root_pg_cb(uint32 op, uint64 a, uint64 b, uint64 c, uint64 *out, SiftErrBuf *err)
{
	(void) c;
	(void) err;
	switch (op)
	{
		case 1:
			{
				const Node *n = (const Node *) (uintptr_t) a;

				if (n == NULL)
					out[0] = 0;
				else if (IsA(n, Var))
					out[0] = 1;
				else if (IsA(n, Const))
					out[0] = 2;
				else if (IsA(n, OpExpr))
					out[0] = 3;
				else
					out[0] = 0;
			}
			break;
		case 2:
			out[0] = a;
			break;
		case 10:
			out[0] = (uint64) list_length((const List *) (uintptr_t) a);
			break;
		case 11:
			out[0] = (uint64) (uintptr_t) list_nth((const List *) (uintptr_t) a, (int) b);
			break;
		case 21:
			if (a != 0)
				list_free((List *) (uintptr_t) a);
			break;
		case 30:
			{
				const Var  *v = (const Var *) (uintptr_t) a;

				out[0] = v->varno;
				out[1] = (uint64) (int64) v->varattno;
				out[2] = v->varlevelsup;
				out[3] = v->vartype;
				out[4] = (uint64) (int64) v->vartypmod;
				out[5] = v->varcollid;
			}
			break;
		case 31:
			{
				const OpExpr *oe = (const OpExpr *) (uintptr_t) a;

				out[0] = oe->opfuncid;
				out[1] = oe->opno;
				out[2] = oe->inputcollid;
				out[3] = oe->opretset ? 1 : 0;
				out[4] = (uint64) (uintptr_t) oe->args;
				out[5] = (uint64) list_length(oe->args);
			}
			break;
		default:
			pgshim_unreached("sift_agg_root_pg_cb");
	}
	return SIFT_STATUS_OK;
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
bool agg_planned_expr_may_raise(PlannerInfo *root, Node *n) { pgshim_unreached("agg_planned_expr_may_raise"); }
bool agg_planned_qual_may_raise(PlannerInfo *root, Node *n) { pgshim_unreached("agg_planned_qual_may_raise"); }
Expr * sift_agg_guarded_qual(PlannerInfo *root, const RelOptInfo *rel, const RestrictInfo *ri) { pgshim_unreached("sift_agg_guarded_qual"); }
bool
sift_agg_expr_has_jsonb(Node *n)
{
	(void) n;
	pgshim_unreached("sift_agg_expr_has_jsonb");
}
void sift_agg_pgexpr_item(const SiftAggSpec *s, const SiftAggDerive *d, SiftAggPgItem *out) { pgshim_unreached("sift_agg_pgexpr_item"); }
Expr * sift_agg_plan_json_vars(struct AggPlan *p, const Expr *e, bool values) { pgshim_unreached("sift_agg_plan_json_vars"); }
Node * sift_agg_strip_safe_json_casts(AggPlan *p, Node *node) { pgshim_unreached("sift_agg_strip_safe_json_casts"); }
bool sift_agg_unnest_test_ri(const struct AggPlan *p, const RestrictInfo *ri) { pgshim_unreached("sift_agg_unnest_test_ri"); }
