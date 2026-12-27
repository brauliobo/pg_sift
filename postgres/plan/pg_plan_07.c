#include "postgres.h"
#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "postgres/pg_plan.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/timestamp.h"
#include <sched.h>
#include <signal.h>
#include <sys/resource.h>
#include <unistd.h>
#include "access/heapam.h"
#include "access/multixact.h"
#include "catalog/namespace.h"
#include "catalog/pg_database.h"
#include "commands/dbcommands.h"
#include "commands/defrem.h"
#include "commands/extension.h"
#include "commands/vacuum.h"
#include "funcapi.h"
#include "postmaster/autovacuum.h"
#include "postmaster/interrupt.h"
#include "replication/walsender.h"
#include "replication/walsender_private.h"
#include "storage/procarray.h"
#include "tcop/utility.h"
#include "utils/guc_tables.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/f1/page.h"
#include "core/maint/ffi.h"
#include "core/pg.h"
#include "core/span.h"
#include "postgres/ffi.h"

static inline void sift_bytes_init(SiftBytes *b, MemoryContext cx) {
	memset(b, 0, sizeof(*b));
	b->cx = cx;
}

extern void sift_rs_pl_rest_ds_add_var(AggPlan *p, Expr *e);
extern bool sift_rs_pl_rest_ds_has_var(const AggPlan *p, const Expr *e);
static SiftAggInput ap_input(const AggPlan *plan) {
const AggPlan *p = plan;
				SiftAggInput bi = {.indexoid = p->relid, .is_table = p->is_table, .nkeys = p->is_table ? p->sch.natts : 0, .part_att = p->tab_att};

				if (!p->is_table && p->index != NULL)
					sift_agg_input_init_info(&bi, p->index);
 return bi;
}

#define AP_V0(expr) ((expr), (uint64) 0)

AP_PG_CALL(sift_ap_invoke_bool_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool,
		   (void * fn_ptr, void * x0, void * x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, bool)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool_ptr,
		   (void * fn_ptr, void * x0, void * x1, bool x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, bool, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_u32,
		   (void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32,
		   (void * fn_ptr, uint32 x0, uint32 x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, uint32)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_u32_bool,
		   (void * fn_ptr, uint32 x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, bool)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_u32_int,
		   (void * fn_ptr, uint32 x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, int)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint32)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_f64,
		   (void * fn_ptr, void * x0, double x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, double)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_f64,
		   (void * fn_ptr, void * x0, void * x1, double x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, double)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool,
		   (void * fn_ptr, void * x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, bool)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_bool,
		   (void * fn_ptr, uint32 x0, uint32 x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, uint32, bool)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint32, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_ptr_ptr_ptr,
		   (void * fn_ptr, uint32 x0, uint32 x1, void * x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, uint32, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_bool_u32_bool_ptr_int,
		   (void * fn_ptr, uint32 x0, bool x1, void * x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, bool, void *, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint32, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_u32_int_ptr_bool,
		   (void * fn_ptr, uint32 x0, int x1, void * x2, bool x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, int, void *, bool)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_ptr_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_bool,
		   (void * fn_ptr, void * x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, bool)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_bool,
		   (void * fn_ptr, void * x0, void * x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, bool)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_int,
		   (void * fn_ptr, void * x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, int)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_ptr_u32_bool,
		   (void * fn_ptr, uint32 x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (uint32, bool)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_i32_bool,
		   (void * fn_ptr, void * x0, int32 x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, int32, bool)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32_bool_ptr_ptr,
		   (void *fn_ptr, void *x0, uint32 x1, bool x2, void *x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, uint32, bool, void *, void *) ) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_void_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																							x5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint32, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_u32_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, uint32 x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, uint32, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_f64_ptr_ptr,
		   (void * fn_ptr, void * x0, double x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, double, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint32)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_f64_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_f64,
		   (void * fn_ptr, void * x0, double x1, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, double)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_f64,
		   (void * fn_ptr, void * x0, void * x1, double x2, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, double)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_int,
		   (void * fn_ptr, void * x0, void * x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_i16,
		   (void * fn_ptr, void * x0, void * x1, int16 x2, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, int16)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_f64_bool,
		   (void * fn_ptr, void * x0, void * x1, double x2, bool x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, double, bool)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_f64_ptr,
		   (void * fn_ptr, void * x0, void * x1, double x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, double, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_f64_f64_ptr,
		   (void * fn_ptr, void * x0, double x1, double x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, double, double, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_f64_f64,
		   (void * fn_ptr, double x0, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (double)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_f64_u32,
		   (void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (uint32)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_f64_f64_f64_f64,
		   (void * fn_ptr, double x0, double x1, double x2, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (double, double, double)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_u32_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, uint32, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_u32_bool,
		   (void *fn_ptr, void *x0, void *x1, void *x2, uint32 x3, bool x4, uint64 *out, SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(void *, void *, void *, uint32, bool)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_int_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_int_ptr_int,
		   (void * fn_ptr, void * x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, int)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, void *)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_int_u32_u32,
		   (void * fn_ptr, uint32 x0, uint32 x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (uint32, uint32)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_u32_u32,
		   (void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (uint32)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_u32_ptr_int,
		   (void * fn_ptr, void * x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void *, int)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_u64_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_i64_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) ((int64 (*) (void *, void *)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, int, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_u32_ptr_bool_ptr,
		   (void * fn_ptr, void * x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void *, bool, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_ptr_u32,
		   (void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (uint32)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_bool,
		   (void * fn_ptr, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void)) fn_ptr)())
AP_PG_CALL(sift_ap_invoke_ptr,
		   (void * fn_ptr, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void)) fn_ptr)()))
AP_PG_CALL(sift_ap_invoke_void_int_ptr,
		   (void * fn_ptr, int x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (int, void *)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_int_u32_bool,
		   (void * fn_ptr, uint32 x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (uint32, bool)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint32, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_i16_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, int16 x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, int16, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_i16_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, int16 x3, void *x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, int16, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3,
																								   x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_int_ptr,
		   (void * fn_ptr, uint32 x0, uint32 x1, int x2, int x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, uint32, int, int, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_ptr_ptr,
		   (void * fn_ptr, uint32 x0, uint32 x1, int x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, uint32, int, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, uint32, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr_f64,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, double x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint32, void *, double)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr_f64_f64,
		   (void *fn_ptr, void *x0, uint32 x1, void *x2, double x3, double x4, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, uint32, void *, double, double)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_f64_f64,
		   (void * fn_ptr, void * x0, void * x1, double x2, double x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, double, double)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(
	sift_ap_invoke_void_ptr_f64_f64_f64_f64_ptr,
	(void *fn_ptr, void *x0, double x1, double x2, double x3, double x4, void *x5, uint64 *out, SiftErrBuf *err),
	*out = AP_V0(((void (*)(void *, double, double, double, double, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64_f64_ptr_f64_bool,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, void *x6, void *x7, double x8,
			double x9, double x10, void *x11, double x12, bool x13, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, void *, void *, void *, void *, double,
										   double, double, void *, double, bool) ) fn_ptr)(x0, x1, x2, x3, x4, x5,
																						   x6, x7, x8, x9, x10, x11,
																						   x12, x13)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, double x6, double x7,
			uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, void *, void *, double,
										   double) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_u32_ptr_ptr_f64_f64_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, void *x3, void *x4, double x5, double x6, void *x7,
			void *x8, uint64 *out, SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(void *, void *, uint32, void *, void *, double, double, void *,
										  void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_f64_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, double x4, double x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, double, double, void *)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_i64_bool_bool,
		   (void * fn_ptr, void * x0, void * x1, int64 x2, bool x3, bool x4, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int64, bool, bool)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_int_u32_u32_datum_ptr_ptr,
		   (void *fn_ptr, uint32 x0, uint32 x1, Datum x2, void *x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(uint32, uint32, Datum, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_source_open,
		   (uint32 x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(sift_agg_source_open((Oid) x0, x1 != 0, AccessShareLock, NULL)))
AP_PG_CALL(sift_ap_invoke_source_close,
		   (void * x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(sift_agg_source_close(x0, x1 != 0, NoLock)))
AP_PG_CALL(sift_ap_invoke_compile_snapshot,
		   (void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(*(SiftAggCompileSnap *) x1 = sift_agg_compile_snap(x0)))
AP_PG_CALL(sift_ap_invoke_date_shift_key,
		   (void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=sift_agg_place_date_shift_key(x0, x1, x2, sift_rs_pl_rest_ds_has_var, sift_rs_pl_rest_ds_add_var))
AP_PG_CALL(sift_ap_invoke_mutate_expression,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(expression_tree_mutator(x0, (Node *(*) (Node *, void *)) fn_ptr, x1)))
AP_PG_CALL(sift_ap_invoke_clause_stage,
		   (void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   SiftAggInput bi=ap_input(x0); *out=(int64) sift_agg_bq_clause_stage(&bi,x1))
AP_PG_CALL(sift_ap_invoke_plan_stage,
		   (void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   SiftAggInput bi=ap_input(x0); *out=(int64) sift_agg_bq_plan_stage(x2,&bi,x1))
AP_PG_CALL(sift_ap_invoke_stable_vector,
		   (void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   SiftAggInput bi=ap_input(x0); *out=sift_agg_bq_vx_stable(&bi,x1))
AP_PG_CALL(sift_ap_invoke_plan_ok,
		   (void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   SiftAggInput bi=ap_input(x0); *out=sift_agg_pgqual_plan_ok(x2,&bi,x1))
AP_PG_CALL(
	sift_ap_invoke_register_qual, (void *x0, void *x1, ApRegistration *out, SiftErrBuf *err), AggPlan *p = x0;
	SiftClause *cl = palloc(sizeof(SiftClause));
	SiftBytes canon;

	sift_bytes_init(&canon, CurrentMemoryContext);
	if (sift_agg_clause_make_params(CurrentMemoryContext, x1, &p->spec, cl, &canon)) {
		out->ok = 1;
		out->id = (uint64) (int64) sift_freg_add(p->freg, canon.buf, canon.len);
	} else {
		*out = (ApRegistration){0};
	})
AP_PG_CALL(sift_ap_invoke_scope_layout,
		   (void * x0, void * x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((const SiftScopeOps *) x0)->layout(x1, (int) x2, x3))
AP_PG_CALL(sift_ap_invoke_column_resolver,
		   (uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(sift_agg_resolve_column))
AP_PG_CALL(sift_ap_invoke_new_registry,
		   (uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(sift_freg_create(CurrentMemoryContext)))
AP_PG_CALL(sift_ap_invoke_f64_u32_u32_ptr_int_f64_f64_f64_u64,
		   (void *fn_ptr, uint32 x0, uint32 x1, void *x2, int x3, double x4, double x5, double x6, uint64 x7,
			uint64 *out, SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(uint32, uint32, void *, int, double, double, double,
										  uint64)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_u32_int_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, uint32 x3, int x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, uint32, int, void *,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_u32_ptr_int,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, uint32 x4, void *x5, int x6, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, uint32, void *, int)) fn_ptr)(x0, x1, x2, x3, x4, x5,
																						   x6))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_bool_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, int x1, bool x2, void *x3, void *x4, void *x5, void *x6, void *x7, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, int, bool, void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																								 x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																							  x5, x6))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_u32_int_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, int x3, void *x4, void *x5, void *x6, void *x7,
			uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, uint32, int, void *, void *, void *,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_u32_ptr_ptr_ptr_ptr_u32_bool_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, uint32 x4, bool x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = ((uint32 (*)(void *, void *, void *, void *, uint32, bool, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																							  x5, x6))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_f64_f64_f64_ptr_f64_f64,
		   (void *fn_ptr, void *x0, uint32 x1, double x2, double x3, double x4, void *x5, double x6, double x7,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, uint32, double, double, double, void *, double,
								   double)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_f64_f64,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, double x4, double x5, double x6, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, double, double, double)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32_bool_ptr_u32,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, bool x3, void *x4, uint32 x5, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, uint32, bool, void *, uint32)) fn_ptr)(x0, x1, x2, x3, x4, x5)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_bool_ptr_u32,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, bool x3, void *x4, uint32 x5, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, uint32, bool, void *, uint32)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_u64,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint64 x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, uint64)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, void *, void *) ) fn_ptr)(x0, x1, x2, x3,
																									 x4, x5)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32_u64_u64,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 x2, uint64 x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, uint32, uint64, uint64)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_u32_ptr_u16_u64,
		   (void * fn_ptr, uint32 x0, void * x1, uint16 x2, uint64 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint32, void *, uint16, uint64)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_ptr_int_f64,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, int x4, double x5, uint64 *out, SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(void *, void *, void *, void *, int, double)) fn_ptr)(x0, x1, x2, x3, x4,
																								x5)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_bool,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, bool x4, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, bool) ) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_i16_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, int16 x2, void *x3, void *x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(void *, void *, int16, void *, void *, void *,
										  void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32_ptr_f64_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, void *x3, double x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, uint32, void *, double, void *, void *)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_i16_ptr,
		   (void * fn_ptr, void * x0, void * x1, int16 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, int16, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_bool,
		   (void * fn_ptr, void * x0, void * x1, void * x2, bool x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, bool)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_u64_u64_int,
		   (void * fn_ptr, uint64 x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (uint64, int)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_u64_int,
		   (void * fn_ptr, void * x0, uint64 x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint64, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u64_int,
		   (void * fn_ptr, int x0, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (int)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_u64,
		   (void * fn_ptr, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void)) fn_ptr)())
AP_PG_CALL(sift_ap_invoke_u64_u32_u64,
		   (void * fn_ptr, uint32 x0, uint64 x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (uint32, uint64)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_u64_ptr_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_i64,
		   (void * fn_ptr, void * x0, void * x1, int64 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int64)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_bool,
		   (void * fn_ptr, void * x0, void * x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, bool)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_bool,
		   (void * fn_ptr, void * x0, uint32 x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint32, bool)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr_u32_u32,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, uint32 x3, uint32 x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint32, void *, uint32, uint32)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_u32,
		   (void * fn_ptr, uint32 x0, uint32 x1, uint32 x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, uint32, uint32)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_void_ptr_f64,
		   (void * fn_ptr, void * x0, double x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, double)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, double x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, double, void *, void *)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int,
		   (void * fn_ptr, void * x0, void * x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u32_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = ((uint32 (*)(void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_i16_ptr,
		   (void * fn_ptr, void * x0, void * x1, int16 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, int16, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_int_ptr_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, int, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_bool,
		   (void * fn_ptr, void * x0, void * x1, void * x2, bool x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, void *, bool)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, void *, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_u32_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, uint32 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint32, uint32, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_bool_ptr,
		   (void * fn_ptr, void * x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, bool, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, int x1, void *x2, void *x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, bool x2, void *x3, void *x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, bool, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5,
																							x6))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_i16_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int16 (*) (void *)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_i16_u32_bool_ptr,
		   (void * fn_ptr, uint32 x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int16 (*) (uint32, bool, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_i64_ptr_u32_ptr_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) ((int64 (*) (void *, uint32, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, void *x3, int x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, uint32, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_ptr_ptr_ptr_f64_f64_f64,
		   (void *fn_ptr, void *x0, uint32 x1, void *x2, void *x3, void *x4, double x5, double x6, double x7,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, uint32, void *, void *, void *, double, double,
								   double)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_int_int_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, int x4, int x5, void *x6, void *x7, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, int, int, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																								x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_u32_int_ptr_u32_u64_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, int x3, void *x4, uint32 x5, uint64 x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(void *, void *, uint32, int, void *, uint32, uint64, void *,
										  void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_f64_f64_f64_ptr,
		   (void *fn_ptr, void *x0, void *x1, double x2, double x3, double x4, void *x5, uint64 *out,
			SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(void *, void *, double, double, double, void *)) fn_ptr)(x0, x1, x2, x3,
																								   x4, x5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_u16,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint16 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, void *, uint16)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_u64,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint32, uint64)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_u32,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint32 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, void *, uint32)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_int_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, int x1, int x2, void *x3, void *x4, void *x5, void *x6, void *x7, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, int, int, void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																								x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr_u32_ptr_ptr,
		   (void *fn_ptr, void *x0, int x1, void *x2, uint32 x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, int, void *, uint32, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(
	sift_ap_invoke_void_ptr_ptr_ptr_ptr_int_ptr_int,
	(void *fn_ptr, void *x0, void *x1, void *x2, void *x3, int x4, void *x5, int x6, uint64 *out, SiftErrBuf *err),
	*out = AP_V0(((void (*)(void *, void *, void *, void *, int, void *, int)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_u64_ptr,
		   (void * fn_ptr, void * x0, int x1, uint64 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int, uint64, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr_ptr_bool_ptr,
		   (void *fn_ptr, void *x0, int x1, void *x2, void *x3, bool x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, int, void *, void *, bool, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, uint32 x1, bool x2, void *x3, void *x4, void *x5, void *x6, void *x7,
			uint64 *out, SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(void *, uint32, bool, void *, void *, void *, void *,
											 void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_bool,
		   (void * fn_ptr, void * x0, void * x1, void * x2, bool x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, void *, bool)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr_ptr_u32_bool_ptr_ptr,
		   (void *fn_ptr, void *x0, uint32 x1, void *x2, void *x3, uint32 x4, bool x5, void *x6, void *x7,
			uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, uint32, void *, void *, uint32, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_ptr_ptr_bool_bool_bool_ptr,
		   (void *fn_ptr, void *x0, uint32 x1, void *x2, void *x3, bool x4, bool x5, bool x6, void *x7, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, uint32, void *, void *, bool, bool, bool, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																								x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, int, void *, void *, void *) ) fn_ptr)(x0, x1, x2, x3,
																								  x4, x5)))
AP_PG_CALL(sift_ap_invoke_found_column,
		   (void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(*(SiftAggCol *) x1 = sift_agg_found_col((const SiftAggFound *) x0)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u64_ptr,
		   (void * fn_ptr, void * x0, uint64 x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint64, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, void *) ) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_bool_u32_u32_u32,
		   (void *fn_ptr, void *x0, void *x1, void *x2, bool x3, uint32 x4, uint32 x5, uint32 x6, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, bool, uint32, uint32, uint32)) fn_ptr)(x0, x1, x2, x3,
																								  x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_void,
		   (void * fn_ptr, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void)) fn_ptr)()))
AP_PG_CALL(sift_ap_invoke_void_u64,
		   (void * fn_ptr, uint64 x0, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint64)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u64,
		   (void * fn_ptr, void * x0, uint64 x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint64)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u16_u32_int,
		   (void * fn_ptr, void * x0, uint16 x1, uint32 x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, uint16, uint32, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_u64_ptr_u32,
		   (void * fn_ptr, void * x0, uint64 x1, void * x2, uint32 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint64, void *, uint32)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i64,
		   (void * fn_ptr, void * x0, int64 x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int64)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool_ptr,
		   (void * fn_ptr, void * x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, bool, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_i16_u32,
		   (void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int16 (*) (uint32)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_f64_ptr_u32_ptr_i16,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, int16 x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, uint32, void *, int16)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool_bool_i64_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, bool x2, bool x3, int64 x4, void *x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, bool, bool, int64, void *, void *, void *,
							 void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8))
AP_PG_CALL(sift_ap_invoke_int_int_bool_bool,
		   (void * fn_ptr, int x0, bool x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (int, bool, bool)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_f64_int,
		   (void * fn_ptr, int x0, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (int)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_bool_bool,
		   (void * fn_ptr, void * x0, bool x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, bool, bool)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_hybrid_stats_flags,
		   (void * x0, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) ((SiftHybridRun *) x0)->stats.empty | ((uint64) ((SiftHybridRun *) x0)->stats.point << 1))
AP_PG_CALL(sift_ap_invoke_worker_count,
		   (void * x0, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (uint32) ((ParallelContext *) x0)->nworkers)
AP_PG_CALL(sift_ap_invoke_u32_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void *)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_u32,
		   (void * fn_ptr, void * x0, void * x1, uint32 x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, uint32)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, int x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, int, int, void *) ) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_int,
		   (void * fn_ptr, void * x0, void * x1, int x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, int, int)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_u32,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, uint32 x4, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, uint32)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_index_attributes,
		   (void * x0, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) ((Relation) x0)->rd_index->indnatts)
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, uint32, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_int_ptr_u32_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, uint32, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_hybrid_stats,
		   (void * x0, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(&((SiftHybridRun *) x0)->stats))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32,
		   (void * fn_ptr, void * x0, void * x1, uint32 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, uint32)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_u32_int,
		   (void * fn_ptr, uint32 x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint32, int)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_int_ptr_f64_f64_int,
		   (void * fn_ptr, void * x0, double x1, double x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, double, double, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_i32_i32_bool_ptr_ptr,
		   (void *fn_ptr, void *x0, int32 x1, int32 x2, bool x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, int32, int32, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_ptr_u32_u32,
		   (void * fn_ptr, uint32 x0, uint32 x1, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (uint32, uint32)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u32,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, uint32)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_f64,
		   (void * fn_ptr, void * x0, void * x1, void * x2, double x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, void *, double)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_int_bool_ptr,
		   (void * fn_ptr, void * x0, void * x1, int x2, bool x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, int, bool, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_u32_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void *, void *)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_bool_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, bool x4, void *x5, void *x6, void *x7,
			uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, bool, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_u32_int_ptr_ptr_bool_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, uint32 x4, int x5, void *x6, void *x7, bool x8,
			void *x9, void *x10, void *x11, void *x12, void *x13, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, uint32, int, void *, void *, bool, void *, void *,
							 void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9, x10, x11, x12,
															  x13))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_int_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, int x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_bool_bool,
		   (void * fn_ptr, void * x0, void * x1, bool x2, bool x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, bool, bool)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_u32_ptr_i64_ptr,
		   (void * fn_ptr, uint32 x0, void * x1, int64 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint32, void *, int64, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_ptr_u32_bool_int_ptr,
		   (void * fn_ptr, uint32 x0, bool x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (uint32, bool, int, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_bool_int,
		   (void * fn_ptr, void * x0, bool x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, bool, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u64_u32_ptr_ptr_ptr_int_ptr,
		   (void *fn_ptr, uint32 x0, void *x1, void *x2, void *x3, int x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((uint64 (*)(uint32, void *, void *, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_u32_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, uint32, void *)) fn_ptr)(x0, x1, x2, x3)))

extern void sift_rs_maint_vaccleanup_body_cb(void *arg);
extern void sift_rs_maint_online_fallback_body(const SiftMaintOps *ops, Relation index, int elevel);
extern void sift_rs_maint_rel_vac_wait_body(SiftMaintShmem *m, Oid relid);

SiftStatus sift_pg_maint_index_get_relation(int64 i_1, uint64 u_1, uint64 *u_2, uint64 *u_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			heap = IndexGetRelation((Oid) u_1, true);
		LOCKMODE	mode = (LOCKMODE) i_1;
		(*u_2) = 0;
		SIFT_POINT("sift-maint-f2-before-table-lock");
		if (OidIsValid(heap) && !ConditionalLockRelationOid(heap, mode))
			goto done;
		SIFT_POINT("sift-maint-f2-after-table-lock");
		if (ConditionalLockRelationOid((Oid) u_1, mode)) {
			if (IndexGetRelation((Oid) u_1, true) == heap) {
				(*u_2) = 1;
				(*u_3) = heap;
				goto done;
			}
			UnlockRelationOid((Oid) u_1, mode);
		}
		if (OidIsValid(heap))
			UnlockRelationOid(heap, mode);
		done: ;
	); }
SiftStatus sift_pg_maint_maint_rescan_database(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	pg_db = table_open(DatabaseRelationId, AccessShareLock);
		TableScanDesc scan = table_beginscan_catalog(pg_db, 0, NULL);
		HeapTuple	tup;
		while ((tup = heap_getnext(scan, ForwardScanDirection)) != NULL) {
			Form_pg_database d = (Form_pg_database) GETSTRUCT(tup);
			if (d->datallowconn && !d->datistemplate && !database_is_invalid_form(d))
				sift_maint_rescan_database(p_0, d->oid);
		}
		table_endscan(scan);
		table_close(pg_db, AccessShareLock);
	); }
SiftStatus sift_pg_maint_sift_pacer_tier(void *p_0, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((void (*) (SiftPacerTier)) p_0) ((SiftPacerTier) i_1)); }
SiftStatus sift_pg_maint_cast_node(void *p_0, uint64 *u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			Node	   *stmt = ((PlannedStmt *) p_0)->utilityStmt;
			const char *name = NULL;
			(*u_1) = 0;
			(*u_2) = InvalidOid;
			if (IsA(stmt, RenameStmt) && castNode(RenameStmt, stmt)->renameType == OBJECT_SCHEMA) {
				RenameStmt *rn = castNode(RenameStmt, stmt);
				Oid			ext = get_extension_oid("pg_sift", true), nsp = get_namespace_oid(rn->subname, true);
				if (OidIsValid(ext) && OidIsValid(nsp) && get_extension_schema(ext) == nsp)
					ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("cannot rename schema \"%s\": it holds the objects of extension \"pg_sift\"", rn->subname), errdetail("The functions and the library of the extension look their objects up by the name of the schema.")));
			} else if (IsA(stmt, TransactionStmt) && castNode(TransactionStmt, stmt)->kind == TRANS_STMT_COMMIT_PREPARED)
				(*u_1) = 1;
			else if (IsA(stmt, DropStmt)) {
				DropStmt   *ds = castNode(DropStmt, stmt);
				if (ds->removeType == OBJECT_EXTENSION)
					foreach_node(String, sn, ds->objects)
						if (strcmp(strVal(sn), "pg_sift") == 0)
							(*u_2) = MyDatabaseId;
				(*u_1) = 2;
			} else if (IsA(stmt, DropdbStmt)) {
				name = castNode(DropdbStmt, stmt)->dbname;
				(*u_1) = 3;
			} else if (IsA(stmt, CreatedbStmt)) {
				name = "template1";
				foreach_node(DefElem, opt, castNode(CreatedbStmt, stmt)->options)
					if (strcmp(opt->defname, "template") == 0 && opt->arg != NULL)
						name = defGetString(opt);
			} else if (IsA(stmt, RenameStmt) && castNode(RenameStmt, stmt)->renameType == OBJECT_DATABASE)
				name = castNode(RenameStmt, stmt)->subname;
			else if (IsA(stmt, AlterDatabaseStmt))
				foreach_node(DefElem, opt, castNode(AlterDatabaseStmt, stmt)->options)
					if (strcmp(opt->defname, "tablespace") == 0) {
						name = castNode(AlterDatabaseStmt, stmt)->dbname;
						break;
					}
			if (name != NULL)
				(*u_2) = get_database_oid(name, true);
		}
	); }
SiftStatus sift_pg_maint_rs_maint_vaccleanup_body_cb(void *p_0, void *p_1, int64 i_1, int64 i_2, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			PG_TRY();
			{
				if (i_1 == 0)
					sift_rs_maint_vaccleanup_body_cb(p_0);
				else if (i_1 == 1)
					sift_rs_maint_online_fallback_body(p_0, p_1, (int) i_2);
				else
					sift_rs_maint_rel_vac_wait_body(p_0, (Oid) u_1);
			}
			PG_CATCH();
			{
				if (i_1 == 1)
					sift_maint_online_fallback(false);
				else
					sift_maint_rel_vacuum_end((Oid) u_1, false, false);
				PG_RE_THROW();
			}
			PG_END_TRY();
		}
	); }
