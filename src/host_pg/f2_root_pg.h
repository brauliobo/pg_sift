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
#include "agg/cost/card.h"
#include "agg/stats.h"
#include "agg/vexpr.h"
#include "col/am/int.h"
#include "col/am/preds.h"
#include "col/am/track.h"
#include "col/cluster.h"
#include "col/f2/cache_int.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/derived/derived.h"
#include "col/f2/journal.h"
#include "col/f2/key_sig.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/point_dir.h"
#include "col/f2/root_rs_ffi.h"
#include "col/f2/scan/ord_stream.h"
#include "col/f2/vacuum/run.h"
#include "col/track_hear.h"
#include "core/catmemo.h"
#include "core/catname.h"
#include "core/extlock.h"
#include "core/f2/gate.h"
#include "core/inspect.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"
#include "core/sql/api.h"
#include "core/steps.h"
#include "core/wal_conflict.h"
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
