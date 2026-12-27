#include "postgres.h"
#include "host_pg/agg_plan_pg.h"
#include "agg/ext.h"
#include "agg/hybrid/hybrid.h"
static uint64 ap_hybrid_plan(void *fn_ptr, void *x0, void *x1, int x2, void *x3) {
#if PG_VERSION_NUM >= 190000
			return SIFT_U64_PTR(fn_ptr != NULL ? ((void *(*) (void *, void *, int, void *)) fn_ptr)(x0, x1, (int) x2, x3) : (void *) sift_hybrid_plan_base((Query *) x0, (const char *) x1, (int) x2, (ParamListInfo) x3, NULL));
#else
			return SIFT_U64_PTR(fn_ptr != NULL ? ((void *(*) (void *, void *, int, void *)) fn_ptr)(x0, x1, (int) x2, x3) : (void *) sift_hybrid_plan_base((Query *) x0, (const char *) x1, (int) x2, (ParamListInfo) x3));
#endif
}

#define AP_V0(expr) ((expr), (uint64) 0)

AP_PG_CALL(sift_ap_invoke_bool_u32_bool_ptr,
		   (void * fn_ptr, uint32 x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, bool, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_bool_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, bool x3, void *x4, void *x5, void *x6, void *x7, void *x8,
			void *x9, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, bool, void *, void *, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9)))
AP_PG_CALL(sift_ap_invoke_int_u32_int_ptr,
		   (void * fn_ptr, uint32 x0, int x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (uint32, int, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_int_u32_bool_int_ptr,
		   (void * fn_ptr, uint32 x0, bool x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (uint32, bool, int, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_u32_i32_ptr,
		   (void * fn_ptr, uint32 x0, int32 x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, int32, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_i64_ptr_bool,
		   (void * fn_ptr, void * x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) ((int64 (*) (void *, bool)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_f64_f64_f64_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, double x2, double x3, double x4, void *x5, void *x6, void *x7,
			uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, double, double, double, void *, void *,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(
	sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_f64,
	(void *fn_ptr, void *x0, void *x1, void *x2, void *x3, double x4, double x5, uint64 *out, SiftErrBuf *err),
	*out = AP_V0(((void (*)(void *, void *, void *, void *, double, double)) fn_ptr)(x0, x1, x2, x3, x4, x5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_f64_f64_f64_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, double x2, double x3, double x4, void *x5, void *x6, void *x7,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, double, double, double, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_f64_f64_f64_int_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, double x2, double x3, double x4, int x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, double, double, double, int, void *, void *,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, int x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, int, void *) ) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_hybrid_plan,
		   (void * fn_ptr, void * x0, void * x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_hybrid_plan(fn_ptr,x0,x1,x2,x3))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u64,
		   (void * fn_ptr, void * x0, uint64 x1, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, uint64)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_bool_u64,
		   (void * fn_ptr, uint64 x0, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint64)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, uint32)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_u64_ptr_bool,
		   (void * fn_ptr, void * x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, bool)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool_ptr_ptr,
		   (void * fn_ptr, void * x0, bool x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_bool_ptr,
		   (void * fn_ptr, void * x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, bool, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_bool_int_ptr_ptr_ptr,
		   (void * fn_ptr, int x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (int, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_f64_f64_ptr_ptr_f64,
		   (void * fn_ptr, double x0, void * x1, void * x2, double x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (double, void *, void *, double)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr_int_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, int x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, int, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_u32_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, void *, uint32, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_int_u32_int,
		   (void * fn_ptr, uint32 x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (uint32, int)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_bool,
		   (void * fn_ptr, void * x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, bool)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, int, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int,
		   (void * fn_ptr, void * x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, int)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_ptr,
		   (void * fn_ptr, void * x0, void * x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, void *, int, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_size_size,
		   (void * fn_ptr, void * x0, size_t x1, size_t x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, size_t, size_t)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u32_u32_bool,
		   (void * fn_ptr, uint32 x0, bool x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (uint32, bool)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u32_u64,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 x2, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, uint32, uint64)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u32_u64_u64,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 x2, uint64 x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, uint32, uint64, uint64)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_i16_ptr_ptr_u32_i16,
		   (void * fn_ptr, void * x0, void * x1, uint32 x2, int16 x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int16 (*) (void *, void *, uint32, int16)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_i16_i16,
		   (void * fn_ptr, void * x0, void * x1, int16 x2, int16 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int16, int16)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_ptr_f64,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, double x4, uint64 *out, SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(void *, void *, void *, void *, double)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_int_ptr_int_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, int, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_f64_ptr_u32,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (void *, uint32)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_bool_u32_bool_int_int,
		   (void * fn_ptr, uint32 x0, bool x1, int x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, bool, int, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_u32_bool_int_ptr,
		   (void * fn_ptr, uint32 x0, bool x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, bool, int, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_ptr_u32_i16_bool,
		   (void * fn_ptr, uint32 x0, int16 x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (uint32, int16, bool)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_char_u32,
		   (void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (uint8) ((char (*) (uint32)) fn_ptr)(x0))
AP_PG_CALL(sift_ap_invoke_u32_u32_u32,
		   (void * fn_ptr, uint32 x0, uint32 x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (uint32, uint32)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_int,
		   (void * fn_ptr, void * x0, void * x1, int x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int, int)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, bool x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_ptr_bool_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, void *x3, bool x4, void *x5, void *x6, void *x7,
			uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, uint32, void *, bool, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, void *x3, void *x4, void *x5, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, uint32, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
