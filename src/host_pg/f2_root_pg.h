#ifndef SIFT_F2_ROOT_PG_H
#define SIFT_F2_ROOT_PG_H
#include "postgres.h"
#include "storage/lock.h"
#include "utils/timestamp.h"
#include "access/heapam.h"
#include "common/percentrepl.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "storage/bulk_write.h"
#include "utils/fmgroids.h"
#include "utils/selfuncs.h"
#include "agg/cost/ffi.h"
#include "agg/ffi.h"
#include "agg/ext.h"
#include "col/am/ffi.h"
#include "col/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/derived/derived.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/part/ffi.h"
#include "col/f2/scan/int.h"
#include "col/f2/vacuum/ffi.h"
#include "core/scan_types.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/quarantine/ffi.h"
#include "core/sql/inspect_ops.h"
#include "core/steps.h"
#include "host_pg/ffi_pg.h"

static inline bool
ord_is_time(Oid t)
{
	return t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID;
}
static inline bool
ord_key_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID || ord_is_time(t);
}
static inline int64
ord_value(Oid t, Datum d)
{
	if (t == INT2OID)
		return DatumGetInt16(d);
	if (t == INT4OID || t == DATEOID)
		return DatumGetInt32(d);
	return DatumGetInt64(d);
}

#endif
