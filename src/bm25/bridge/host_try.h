/*
 * bm25/bridge/host_try.h - Shared zero-longjmp portable host helpers for Round-3 BM25 Rust cutover.
 */
#ifndef SIFT_BM25_R3_HOST_H
#define SIFT_BM25_R3_HOST_H

#include "bm25/bridge/int.h"
#include "bm25/bitmap/bitmap.h"
#include "core/sift.h"

extern void r3_clear_saved_err(void);
extern SiftStatus r3_capture_err(SiftErrBuf *err);
extern void r3_raise_err(SiftStatus st, const SiftErrBuf *err) __attribute__((noreturn));

extern void *r3_host_mcxt_current(void);
extern void *r3_host_mcxt_switch(void *cx);
extern SiftStatus r3_host_mcxt_create(void *parent, const char *name, bool small, void **out, SiftErrBuf *err);
extern void r3_host_mcxt_reset(void *cx);
extern void r3_host_mcxt_delete(void *cx);
extern SiftStatus r3_host_alloc(void *cx, size_t bytes, bool zero, bool huge, void **out, SiftErrBuf *err);
extern SiftStatus r3_host_alloc_aligned(void *cx, size_t bytes, size_t align, bool zero, void **out, SiftErrBuf *err);
extern SiftStatus r3_host_repalloc(void *ptr, size_t bytes, bool huge, void **out, SiftErrBuf *err);
extern void r3_host_pfree(void *ptr);
extern SiftStatus r3_host_check_interrupts(SiftErrBuf *err);
extern SiftStatus r3_host_check_stack(SiftErrBuf *err);
extern void r3_host_mem_sample(void);
extern uint64 r3_host_spool_len(const void *s);
extern SiftStatus r3_host_spool_budget(size_t bytes, void **out, SiftErrBuf *err);
extern SiftStatus r3_host_spool_write(void *s, const void *src, size_t bytes, SiftErrBuf *err);
extern SiftStatus r3_host_spool_read(void *s, void *dst, size_t bytes, SiftErrBuf *err);
extern SiftStatus r3_host_spool_seek(void *s, uint64 off, SiftErrBuf *err);
extern SiftStatus r3_host_spool_rewind(void *s, SiftErrBuf *err);
extern void r3_host_spool_close(void *s);
extern bool r3_host_lz4_supported(void);
extern int r3_host_lz4_bound(int n);
extern int r3_host_lz4_compress(const uint8 *src, uint8 *dst, int src_len, int dst_cap);
extern int r3_host_lz4_decompress(const uint8 *src, uint8 *dst, int comp_len, int raw_len);

extern SiftStatus r3_cur_seek_ext_try(sift_cur *c, uint32_t target, const sift_grp **out, SiftErrBuf *err);
extern SiftStatus r3_cur_locate_try(sift_cur *c, uint32_t start, uint32_t target, uint32_t *out, SiftErrBuf *err);
extern SiftStatus r3_cur_group_read_try(sift_cur *c, uint64_t off, uint32_t len, const uint8_t **out, SiftErrBuf *err);
extern SiftStatus r3_cur_group_peek_try(const sift_cur *c, uint64_t off, uint8_t *out, SiftErrBuf *err);
extern SiftStatus sift_bm25_host_verify_mbstr_try(const char *src, int len, SiftErrBuf *err);
extern SiftStatus r3_pos_sw_write_try(void *sw, const uint8 *d, size_t n, SiftErrBuf *err);
extern SiftStatus r3_pos_sr_read_try(void *sr, uint64 off, uint8 *dst, size_t len, SiftErrBuf *err);

#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)

#define R3_TRY_BEGIN() \
	do { \
		MemoryContext r3_saved_cx_ = CurrentMemoryContext; \
		PG_TRY(); \
		{

#define R3_TRY_END(errbuf, st_var) \
		} \
		PG_CATCH(); \
		{ \
			MemoryContextSwitchTo(r3_saved_cx_); \
			(st_var) = r3_capture_err((errbuf)); \
		} \
		PG_END_TRY(); \
	} while (0)

#define BM25_CALL(expr) \
	do { \
		SiftErrBuf eb = {0}; \
		SiftStatus _bm25_st = (expr); \
		if (_bm25_st != SIFT_STATUS_OK) \
			r3_raise_err(_bm25_st, &eb); \
	} while (0)

#else

typedef struct R3PgFfiFrame
{
	void	   *slots[4];
} R3PgFfiFrame;

extern void r3_pg_frame_push(R3PgFfiFrame *f);
extern void r3_pg_frame_pop(R3PgFfiFrame *f);
extern void r3_pg_raise(R3PgFfiFrame *f, SiftStatus st, const SiftErrBuf *err) __attribute__((noreturn));

#define R3_TRY_BEGIN() \
	do { \
		SIFT_PG_TRY_QUIET(); \
		{

#define R3_TRY_END(errbuf, st_var) \
		} \
		SIFT_PG_CATCH_QUIET(); \
		{ \
			(st_var) = r3_capture_err((errbuf)); \
		} \
		SIFT_PG_END_TRY_QUIET(); \
	} while (0)

#define BM25_CALL(expr) \
	do { \
		R3PgFfiFrame _bm25_frame; \
		SiftErrBuf eb = {0}; \
		SiftStatus _bm25_st; \
		r3_pg_frame_push(&_bm25_frame); \
		_bm25_st = (expr); \
		r3_pg_frame_pop(&_bm25_frame); \
		if (unlikely(_bm25_st != SIFT_STATUS_OK)) \
			r3_pg_raise(&_bm25_frame, _bm25_st, &eb); \
	} while (0)

#endif

#define BM25_TRY_RET(err, ...) \
	do { \
		SiftStatus _bm25_st = SIFT_STATUS_OK; \
		R3_TRY_BEGIN(); \
		__VA_ARGS__; \
		R3_TRY_END((err), _bm25_st); \
		return _bm25_st; \
	} while (0)

#endif /* SIFT_BM25_R3_HOST_H */
