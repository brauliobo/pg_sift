#include "postgres.h"

#include "nodes/nodeFuncs.h"

#include "col/f2/agg/unnest/int.h"

typedef struct PathBound
{
	int			stream;
	int			slot;
	double		value;
} PathBound;

typedef struct BoundWalk
{
	List	   *bounds;
	int			stream;
} BoundWalk;

static bool
collect_bound(Node *expr, BoundWalk *walk)
{
	const OpExpr *op = expr != NULL && IsA(expr, OpExpr) && list_length(((const OpExpr *) expr)->args) == 2 ? (const OpExpr *) expr : NULL;
	const Var  *v = op != NULL ? linitial(op->args) : NULL;
	const Const *c = op != NULL ? lsecond(op->args) : NULL;

	if (op != NULL && IsA(v, Var) && v->vartype == FLOAT8OID && v->varattno >= SIFT_AGG_ELEM_VATT &&
		IsA(c, Const) && c->consttype == FLOAT8OID && !c->constisnull)
	{
		PathBound  *bound = palloc(sizeof(PathBound));

		*bound = (PathBound) {.stream = walk->stream,.slot = v->varattno - SIFT_AGG_ELEM_VATT,.value = DatumGetFloat8(c->constvalue)};
		walk->bounds = lappend(walk->bounds, bound);
	}
	return expression_tree_walker(expr, collect_bound, walk);
}

List *
sift_f2_unnest_path_bounds(const SiftAggExt *x)
{
	BoundWalk	walk = {0};

	foreach_ptr(List, test, x->test_quals)
		if (lsecond(test) != NIL)
		{
			walk.stream = x->test[foreach_current_index(test)].stream;
			(void) collect_bound(linitial(test), &walk);
		}
	return walk.bounds;
}

void
sift_f2_unnest_path_recheck(UnRun *u, const SiftF2ExtBatch *b)
{
	foreach_ptr(PathBound, bound, u->path_bounds)
	{
		const SiftF2ElemStream *stream = &b->elem[bound->stream];
		const UnStream *st = &u->st[bound->stream];
		int			pc = -1;

		for (int c = 0; c < st->nchild; c++)
			if (st->child_slot[c] == bound->slot)
			{
				pc = c;
				break;
			}
		if (pc < 0 || stream->child_type[pc] != SVEC_F64)
			continue;
		{
			const double *values = stream->child_data[pc];
			const uint64 *valid = stream->child_valid[pc];
			const uint32 *offsets = stream->layout.offsets;

			for (int w = 0; w < (b->n + 63) / 64; w++)
				for (uint64 bits = u->held[w]; bits != 0; bits &= bits - 1)
				{
					const uint32 row = w * 64 + __builtin_ctzll(bits);

					for (uint32 e = offsets[row]; e < offsets[row + 1]; e++)
						if (((valid[e >> 6] >> (e & 63)) & 1) && values[e] == bound->value)
						{
							u->held[w] &= ~(UINT64CONST(1) << (row & 63));
							break;
						}
				}
		}
	}
}
