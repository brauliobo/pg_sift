/*
 * host_pg/col_f1_pg.h - Shared PG headers and thin FFI macros for host_pg/{col,f1}_*.c.
 */
#ifndef SIFT_HOST_PG_COL_F1_PG_H
#define SIFT_HOST_PG_COL_F1_PG_H

#include "postgres.h"
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "fmgr.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "access/heapam.h"
#include "access/skey.h"
#include "access/transam.h"
#include "catalog/namespace.h"
#include "catalog/pg_class.h"
#include "catalog/pg_type.h"
#include "commands/defrem.h"
#include "executor/tuptable.h"
#include "optimizer/optimizer.h"
#include "utils/jsonb.h"
#include "utils/tuplestore.h"

#include "col/am.h"
#include "col/f1/am.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/point.h"
#include "col/f1/seg/seg.h"
#include "col/pg.h"
#include "col/scope/scope.h"
#include "col/shred/pg.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/errctx.h"
#include "core/f1/tomb/tomb.h"
#include "core/float4.h"
#include "core/inspect.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "core/ops.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"
#include "core/sift.h"
#include "core/sql/sql.h"
#include "core/visibility/visibility.h"
#include "host_pg/ffi_pg.h"

#define CF_TRY(err, ...) \
	do { \
		SiftStatus _cf_st = SIFT_STATUS_OK; \
		SIFT_HOST_TRY((err), _cf_st) { __VA_ARGS__; } \
		SIFT_HOST_CATCH(); \
		return _cf_st; \
	} while (0)

#define CF_TRY_VOID(...) \
	do { \
		SiftStatus _cf_st; \
		SIFT_HOST_TRY(NULL, _cf_st) { __VA_ARGS__; } \
		SIFT_HOST_CATCH(); \
		(void) _cf_st; \
	} while (0)

#define CF_TRY_VAL(ty, init, ...) \
	do { \
		ty volatile _cf_v = init; \
		SiftStatus _cf_st; \
		SIFT_HOST_TRY(NULL, _cf_st) { _cf_v = (__VA_ARGS__); } \
		SIFT_HOST_CATCH(); \
		(void) _cf_st; \
		return _cf_v; \
	} while (0)

typedef struct CpgCall
{
	void	   *p[6];
	int64		i[6];
	uint64		u[6];
	double		d[2];
	bool		b[4];
} CpgCall;

#define CF_CALL(rel, expr) SIFT_RS_CALL((rel), (expr))

#define CF_RET(rel, ty, init, expr) \
	do { \
		ty _cf_o = init; \
		SIFT_RS_CALL((rel), (expr)); \
		return _cf_o; \
	} while (0)

#endif /* SIFT_HOST_PG_COL_F1_PG_H */
