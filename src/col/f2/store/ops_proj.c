#include "postgres.h"

#include "col/f2/agg/proj/sort_plan.h"
#include "core/store/ops.h"

bool
sift_agg_proj_sort_offered(const RelOptInfo *rel)
{
	bool		offered = false;

	foreach_ptr(Path, path, rel->pathlist)
		offered |= IsA(path, CustomPath) && ((const CustomPath *) path)->methods == &sift_agg_proj_sort_path_methods;
	return offered;
}
