/*
 * agg/par/pipe_stubs.c - the server calls of agg/pipe.c in a unit test of the join pipe: the base type of a type is the type (the tests use no domain), and the calls the pipe the tests build never makes
 * (expression keys, residual quals, the unmatched rows of a lookup join) end the test; the pipe has no residual quals.
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "agg/two/ffi.h"
#include "core/scan_types.h"

#define SERVER_CALL() (fprintf(stderr, "unit: %s is a server call\n", __func__), abort())

Oid
exprType(const Node *expr)
{
	SERVER_CALL();
}

Oid
getBaseType(Oid typid)
{
	return typid;
}

void
get_typlenbyval(Oid typid, int16 *typlen, bool *typbyval)
{
	SERVER_CALL();
}

bool
sift_agg_type_native(Oid typid)
{
	return sift_agg_class(typid) != SAGG_C_NONE && typid != NUMERICOID;
}

void
sift_vx_out_init(SiftVxOut *o, MemoryContext cx)
{
	SERVER_CALL();
}

void
sift_agg_lookup_mark(const SiftStarDim *d, const uint32 *dim_row, uint32 n)
{
	SERVER_CALL();
}

uint32
sift_agg_lookup_unmatched(const SiftStarDim *d, uint32 *next, uint32 *dim_row, uint32 cap)
{
	SERVER_CALL();
}

SiftAggResid *
sift_agg_resid_new(MemoryContext cx, const SiftAggExt *x)
{
	return NULL;
}

void
sift_agg_resid_free(SiftAggResid *r)
{
	Assert(r == NULL);
}

bool
sift_agg_resid_has(const SiftAggResid *r, int dim)
{
	return false;
}

void
sift_agg_resid_filter(SiftAggResid *r, int dim, const SiftVec *const *cols, SiftBatchSel *bs)
{
	SERVER_CALL();
}

SiftAggPgExpr *
sift_agg_pgexpr_open(MemoryContext cx, PlanState *ps, Expr *e, int nin, const SiftAggPgIn *in)
{
	SERVER_CALL();
}

void
sift_agg_pgexpr_derive(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs, SiftVxOut *out)
{
	SERVER_CALL();
}

bool
sift_agg_pgexpr_vars(const Expr *e, Index relid, Index elem_relid, List **vars)
{
	SERVER_CALL();
}

Expr *
sift_agg_pgexpr_renumber(const Expr *e, Index relid, Index elem_relid, const List *vars)
{
	SERVER_CALL();
}

void
sift_agg_rows_update(SiftAggRows *r, const SiftBatchSel *bs, SiftVec *const *keyvec, const uint64 *tid)
{
	SERVER_CALL();
}

bool
initplan_ok(PlannerInfo *root, Param *prm)
{
	SERVER_CALL();
}

bool
lut_subplan_ok(PlannerInfo *root, SubPlan *sp)
{
	SERVER_CALL();
}

#undef agg_node_may_raise
bool
agg_node_may_raise(Node *n)
{
	SERVER_CALL();
}

#undef agg_node_quiet
bool
agg_node_quiet(Node *n)
{
	SERVER_CALL();
}

#undef agg_query_has_extern_param
bool
agg_query_has_extern_param(const Node *node)
{
	SERVER_CALL();
}

#undef agg_type_equal_image
bool
agg_type_equal_image(Oid typid, Oid coll)
{
	SERVER_CALL();
}

bool
sift_pin_win_feed(SiftPinWin *w, uint32 item, uint32 job)
{
	SERVER_CALL();
}

void
sift_pin_win_release(SiftPinWin *w, uint32 item)
{
	SERVER_CALL();
}
