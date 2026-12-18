#include "postgres.h"

#include "agg/unnest/path.h"
#include "col/f2/agg/unnest/int.h"

List *
sift_f2_unnest_path_bounds(const SiftAggExt *x)
{
	return sift_agg_unnest_path_bounds(x);
}

void
sift_f2_unnest_path_recheck(UnRun *u, const SiftF2ExtBatch *b)
{
	foreach_ptr(SiftAggPathBound, bound, u->path_bounds)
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
		if (pc >= 0 && stream->child_type[pc] == SVEC_F64)
			sift_agg_unnest_path_recheck_rows(u->held, b->n, stream->child_data[pc], stream->child_valid[pc], stream->layout.offsets, bound->value);
	}
}
