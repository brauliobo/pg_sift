#include "postgres.h"

#include "fmgr.h"

#include "col/f2/derived/derived.h"

PG_FUNCTION_INFO_V1(sift_preagg_handler);
PG_FUNCTION_INFO_V1(sift_scope_handler);

static IndexBuildResult *
unavailable(Relation table, Relation index, IndexInfo *info)
{
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("this derived access method is not available yet"),
					errhint("Install a release that implements this access method.")));
	return NULL;
}

Datum
sift_preagg_handler(PG_FUNCTION_ARGS)
{
	PG_RETURN_POINTER(sift_derived_routine(unavailable, NULL));
}

Datum
sift_scope_handler(PG_FUNCTION_ARGS)
{
	PG_RETURN_POINTER(sift_derived_routine(unavailable, NULL));
}
