/*
 * col/f2/agg/format.c - the registration of the SiftStoreOps of f2_store_ops.c with the others (core/store/ops.h). The relation is told from its oid: the attributes of a table are its columns, those of an index its columns.
 */
#include "postgres.h"

#include "nodes/extensible.h"

#include "col/f2/store/ops_int.h"
#include "col/f2/agg/format.h"
#include "col/f2/agg/scope/int.h"

void
sift_f2_v6_format_init(void)
{
	sift_store_ops_register(&sift_f2_store_ops);
	RegisterCustomScanMethods(&sift_agg_v6_scope_plan_methods);
}
