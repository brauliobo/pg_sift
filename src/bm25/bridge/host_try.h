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

extern SiftStatus r3_host_check_interrupts(SiftErrBuf *err);

extern SiftStatus r3_cur_seek_ext_try(sift_cur *c, uint32_t target, const sift_grp **out, SiftErrBuf *err);
extern SiftStatus r3_cur_locate_try(sift_cur *c, uint32_t start, uint32_t target, uint32_t *out, SiftErrBuf *err);
extern SiftStatus r3_cur_group_read_try(sift_cur *c, uint64_t off, uint32_t len, const uint8_t **out, SiftErrBuf *err);
extern SiftStatus r3_cur_group_peek_try(const sift_cur *c, uint64_t off, uint8_t *out, SiftErrBuf *err);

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

#else

typedef struct R3PgFfiFrame
{
	void	   *slots[4];
} R3PgFfiFrame;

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
