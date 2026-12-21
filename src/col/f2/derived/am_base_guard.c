#include "postgres.h"

#include "access/parallel.h"
#include "col/f2/derived/derived.h"
#include "core/damage.h"
#include "core/quarantine/quarantine.h"
#include "core/subxact.h"
#include "utils/rel.h"

bool
sift_derived_quarantine_guard(Relation index, SiftSubxactFn fn, void *arg,
							  MemoryContext run_cx, const char *what)
{
	ErrorData  *e;

	if (sift_index_quarantined(index))
	{
		sift_quarantine_planned(index);
		return false;
	}
	if (sift_on_corruption != SIFT_ON_CORRUPTION_QUARANTINE || IsInParallelMode())
	{
		MemoryContext old = run_cx != NULL ? MemoryContextSwitchTo(run_cx) : NULL;

		fn(arg);
		if (old != NULL)
			MemoryContextSwitchTo(old);
		return true;
	}
	e = sift_run_in_subxact(fn, arg, run_cx, CurrentMemoryContext, 0);
	if (e != NULL)
	{
		SiftAmKind	am = sift_derived_kind(index->rd_rel->relam);
		const char *kind = am == SIFT_AM_PROJ ? "sift_proj index" :
			am == SIFT_AM_SCOPE ? "sift_scope index" : "sift_preagg index";

		if (!sift_damage_caught(e) || !sift_index_known_out(index))
			sift_subxact_rethrow(e);
		sift_subxact_warn_free(e, "%s \"%s\" %s; skipping candidate", kind, RelationGetRelationName(index), what);
		return false;
	}
	return true;
}
