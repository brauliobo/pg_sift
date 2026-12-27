#include "postgres.h"
#include "agg/order/ffi.h"
#include "host_pg/agg_plan_pg.h"
static inline uint64
ap_cut_u64(SiftCut c)
{
	return (uint64) (uint32) c.kind | ((uint64) (uint32) c.n << 32);
}

#define AP_V0(expr) ((expr), (uint64) 0)

AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, int x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, int, void *) ) fn_ptr)(x0, x1, x2, x3,
																								  x4, x5)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32_int_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, uint32, int, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_int_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint32, int, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr_bool_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, bool x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, void *, bool, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5,
																							x6))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_ptr_u32_i32_int,
		   (void *fn_ptr, void *x0, int16 x1, void *x2, uint32 x3, int32 x4, int x5, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int16, void *, uint32, int32, int)) fn_ptr)(x0, x1, x2, x3, x4, x5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_u32,
		   (void * fn_ptr, void * x0, int16 x1, uint32 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int16, uint32)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool_bool_ptr,
		   (void * fn_ptr, void * x0, bool x1, bool x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, bool, bool, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int,
		   (void * fn_ptr, void * x0, void * x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_int,
		   (void * fn_ptr, int x0, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (int)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_ptr_bool_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, bool x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int, void *, bool, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_u16_u32_u64,
		   (void *fn_ptr, void *x0, int16 x1, uint16 x2, uint32 x3, uint64 x4, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int16, uint16, uint32, uint64)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_ptr_int,
		   (void * fn_ptr, void * x0, void * x1, int x2, void * x3, int x4, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int, void *, int)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, int x6, void *x7, uint64 *out,
			SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, void *, void *, int,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_u32_ptr_int_ptr_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void *, int, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, int x4, void *x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, int, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_ptr_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, void *x4, int x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, int, void *, void *, int,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_ptr_int_ptr,
		   (void *fn_ptr, uint32 x0, uint32 x1, int x2, void *x3, int x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(uint32, uint32, int, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_bool_u32_int_ptr_int_ptr,
		   (void * fn_ptr, uint32 x0, int x1, void * x2, int x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, int, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, int16 x4, int16 x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, int16, int16, void *, void *,
							 void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_i64_ptr_int,
		   (void *fn_ptr, uint32 x0, uint32 x1, int x2, int64 x3, void *x4, int x5, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(uint32, uint32, int, int64, void *, int)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_ptr_int_i64_int,
		   (void *fn_ptr, uint32 x0, uint32 x1, int x2, void *x3, int x4, int64 x5, int x6, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(uint32, uint32, int, void *, int, int64, int)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_ptr_int_ptr_ptr_ptr,
		   (void *fn_ptr, uint32 x0, uint32 x1, int x2, void *x3, int x4, void *x5, void *x6, void *x7, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(uint32, uint32, int, void *, int, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																								x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, int x6, void *x7, void *x8,
			void *x9, void *x10, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, void *, int, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9, x10)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, int x5, void *x6, void *x7, void *x8,
			void *x9, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, int, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_ptr_u32_ptr_int_u32_ptr_int_ptr_bool_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, uint32 x4, void *x5, int x6, uint32 x7, void *x8,
			int x9, void *x10, bool x11, void *x12, void *x13, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, int, void *, uint32, void *, int, uint32, void *, int, void *,
								   bool, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9, x10, x11,
																  x12, x13)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_int_ptr_ptr_ptr_ptr_int_ptr_int,
		   (void *fn_ptr, void *x0, int x1, void *x2, void *x3, void *x4, void *x5, int x6, void *x7, int x8,
			uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, int, void *, void *, void *, void *, int, void *,
										   int) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool_bool_ptr_ptr,
		   (void * fn_ptr, void * x0, bool x1, bool x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, bool, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_i64_ptr,
		   (void * fn_ptr, void * x0, void * x1, int64 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int64, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u64_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, uint64, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_i16_u32_i16_ptr,
		   (void *fn_ptr, void *x0, void *x1, int16 x2, uint32 x3, int16 x4, void *x5, uint64 *out,
			SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(void *, void *, int16, uint32, int16, void *)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, int x5, void *x6, void *x7, int x8,
			void *x9, void *x10, void *x11, void *x12, void *x13, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, int, void *, void *, int, void *, void *,
								   void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9, x10,
																	x11, x12, x13)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_u64,
		   (void * fn_ptr, void * x0, int x1, uint64 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int, uint64)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_bool,
		   (void * fn_ptr, bool x0, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (bool)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_int_ptr_int_offset_int,
		   (void * fn_ptr, void * x0, int x1, off_t x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, int, off_t, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_size,
		   (void * fn_ptr, void * x0, void * x1, size_t x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, size_t)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_u32_ptr_ptr,
		   (void * fn_ptr, uint32 x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint32, void *, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr_u64_i64_bool,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, void *x4, void *x5, void *x6, uint64 x7, int64 x8,
			bool x9, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, int, void *, void *, void *, void *, uint64, int64,
										   bool) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u64_i64_bool_bool_ptr_ptr,
		   (void *fn_ptr, void *x0, uint64 x1, int64 x2, bool x3, bool x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, uint64, int64, bool, bool, void *,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_u64_i64,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 x2, int64 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint32, uint64, int64)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_int_ptr_ptr_int_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, void *x4, int x5, void *x6, int x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, int, void *, void *, int, void *, int,
							 void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8))
AP_PG_CALL(sift_ap_invoke_int_u32_u64_ptr_int_ptr,
		   (void *fn_ptr, uint32 x0, uint64 x1, void *x2, int x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(uint32, uint64, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_int_i64_ptr,
		   (void * fn_ptr, void * x0, void * x1, int x2, int64 x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, int, int64, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_u32,
		   (void * fn_ptr, void * x0, void * x1, int x2, uint32 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int, uint32)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_u32,
		   (void * fn_ptr, void * x0, int x1, uint32 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int, uint32)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_size,
		   (void * fn_ptr, void * x0, void * x1, void * x2, size_t x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, void *, size_t)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_i64_ptr_ptr,
		   (void * fn_ptr, void * x0, int64 x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, int64, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32_ptr_size_ptr_ptr,
		   (void *fn_ptr, void *x0, uint32 x1, void *x2, size_t x3, void *x4, void *x5, uint64 *out,
			SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, uint32, void *, size_t, void *, void *) ) fn_ptr)(x0, x1, x2, x3,
																									 x4, x5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u64_u64_i64,
		   (void * fn_ptr, void * x0, uint64 x1, uint64 x2, int64 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint64, uint64, int64)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_u64_ptr_ptr_ptr_bool_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, bool x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((uint64 (*)(void *, void *, void *, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, void *x6, void *x7,
			uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, void *, void *, void *,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, int x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, void *, int, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32_int_int_size_int_int_f64_u64,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, int x3, int x4, size_t x5, int x6, int x7, double x8,
			uint64 x9, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, uint32, int, int, size_t, int, int, double,
								   uint64)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9)))
AP_PG_CALL(sift_ap_invoke_ptr_bool_bool_int,
		   (void * fn_ptr, bool x0, bool x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (bool, bool, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_ptr_i16,
		   (void * fn_ptr, void * x0, int16 x1, void * x2, int16 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int16, void *, int16)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_u32_u32_int,
		   (void * fn_ptr, uint32 x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (uint32, int)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_i16_u16_u32_u32_u32_u64,
		   (void *fn_ptr, void *x0, int x1, int16 x2, uint16 x3, uint32 x4, uint32 x5, uint32 x6, uint64 x7,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int, int16, uint16, uint32, uint32, uint32,
								   uint64)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_f64_f64_f64_ptr,
		   (void * fn_ptr, double x0, double x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (double, double, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_size_size_int,
		   (void * fn_ptr, size_t x0, size_t x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (size_t, size_t, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u32_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void *, void *, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_f64_u32_ptr,
		   (void * fn_ptr, uint32 x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (uint32, void *)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_f64_u32_bool_ptr_ptr,
		   (void * fn_ptr, uint32 x0, bool x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (uint32, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i64_i64,
		   (void * fn_ptr, void * x0, int64 x1, int64 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int64, int64)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_i64_ptr_i64,
		   (void * fn_ptr, void * x0, int64 x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) ((int64 (*) (void *, int64)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(void *, void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2,
																									  x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_ptr,
		   (void * fn_ptr, void * x0, int16 x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int16, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_ptr_i16_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, int16 x3, void *x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(void *, void *, void *, int16, void *, void *,
											 void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6))
AP_PG_CALL(sift_ap_invoke_void_int,
		   (void * fn_ptr, int x0, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (int)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_size_int,
		   (void * fn_ptr, void * x0, size_t x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, size_t, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_int_u32_u32_u32_u32,
		   (void * fn_ptr, uint32 x0, uint32 x1, uint32 x2, uint32 x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (uint32, uint32, uint32, uint32)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_int_int_ptr,
		   (void * fn_ptr, int x0, int x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (int, int, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u32_u32_u32_ptr_int,
		   (void * fn_ptr, uint32 x0, uint32 x1, void * x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (uint32, uint32, void *, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_int_bool_u32_u32_u32_u32_ptr_ptr,
		   (void *fn_ptr, void *x0, int x1, int x2, bool x3, uint32 x4, uint32 x5, uint32 x6, uint32 x7, void *x8,
			void *x9, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int, int, bool, uint32, uint32, uint32, uint32, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_u32_u32_u32_u32_ptr,
		   (void *fn_ptr, void *x0, int x1, uint32 x2, uint32 x3, uint32 x4, uint32 x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int, uint32, uint32, uint32, uint32, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																								 x5, x6)))
AP_PG_CALL(sift_ap_invoke_void_u32_ptr,
		   (void * fn_ptr, uint32 x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint32, void *)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_u64_u32_ptr_u32_i32,
		   (void * fn_ptr, uint32 x0, void * x1, uint32 x2, int32 x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (uint32, void *, uint32, int32)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_size_u64_bool_bool_int,
		   (void * fn_ptr, uint64 x0, bool x1, bool x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=((size_t (*) (uint64, bool, bool, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_u64_bool_bool_int_ptr,
		   (void * fn_ptr, uint64 x0, bool x1, bool x2, int x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint64, bool, bool, int, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_u64_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, void *)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_u32_u32_bool_ptr_u32_ptr_ptr,
		   (void *fn_ptr, uint32 x0, bool x1, void *x2, uint32 x3, void *x4, void *x5, uint64 *out,
			SiftErrBuf *err),
		   *out = ((uint32 (*)(uint32, bool, void *, uint32, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_u64_wide_int,
		   (void * fn_ptr, uint64 x0, int64 x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (SiftI128, int)) fn_ptr)((SiftI128){.lo=x0,.hi=x1},x2))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u16,
		   (void * fn_ptr, void * x0, uint16 x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, uint16)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_u32_i32_u64_ptr,
		   (void * fn_ptr, uint32 x0, int32 x1, uint64 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint32, int32, uint64, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_u64_ptr_int_bool_int,
		   (void * fn_ptr, void * x0, int x1, bool x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, int, bool, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_u64_bool_bool_bool_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, uint64 x1, bool x2, bool x3, bool x4, void *x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, uint64, bool, bool, bool, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_int_u32_u32_bool,
		   (void * fn_ptr, uint32 x0, uint32 x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (uint32, uint32, bool)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_bool_int_u64,
		   (void * fn_ptr, int x0, uint64 x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (int, uint64)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_int_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, int, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_int_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, int x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(void *, void *, int, int, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_cut_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=ap_cut_u64(((SiftCut (*) (void *)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u8,
		   (void * fn_ptr, void * x0, uint8 x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint8)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_int,
		   (void * fn_ptr, void * x0, int x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, int, int)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_i16_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int16 (*) (void *, void *)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_f64_f64,
		   (void * fn_ptr, void * x0, double x1, double x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, double, double)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u32,
		   (void * fn_ptr, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void)) fn_ptr)())
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, int, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_i16,
		   (void * fn_ptr, void * x0, int16 x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, int16)) fn_ptr)(x0, x1))
