/*
 * agg/jsonb_exact_int.h - private declarations shared between jsonb_exact.c and jsonb_exact_safe.c.
 */
#ifndef SIFT_AGG_JSONB_EXACT_INT_H
#define SIFT_AGG_JSONB_EXACT_INT_H

#include "nodes/nodes.h"
#include "nodes/parsenodes.h"
#include "utils/relcache.h"

#include "col/col.h"
#include "core/store/ops.h"

typedef struct ExactQueryCx
{
	Oid			target_relid;
	Relation	ir;
	const SiftStoreOps *ops;
	const SiftColSchema *cs;
	List	   *stack;
	bool		allow_float_arith;
	bool		bad;
} ExactQueryCx;

extern bool sift_exact_schema_covers_path(Relation ir, const SiftStoreOps *ops, const SiftColSchema *cs,
										  AttrNumber heap_att, const List *path, bool is_srf);
extern bool sift_exact_expr_traces_to_rel(const Expr *e, const List *stack, Oid target_relid,
										  AttrNumber *heap_att, List **path);
extern bool sift_exact_expr_walker(Node *n, ExactQueryCx *cx);

#endif							/* SIFT_AGG_JSONB_EXACT_INT_H */
