/*
 * test/common/rs_shim.h - Internal shared helpers between rs_shim.c and
 * rs_shim_pg.c in SIFT_RS_SHIM_HOST_PG mode.
 */
#ifndef SIFT_TEST_RS_SHIM_H
#define SIFT_TEST_RS_SHIM_H

#include <setjmp.h>

#include "core/span.h"
#include "test/common/pgshim.h"

extern _Thread_local sigjmp_buf *sift_rs_host_jmp;

void		sift_rs_host_error_hook(void);
void		sift_rs_errbuf_set(SiftErrBuf *err, SiftStatus st, const char *msg, const char *detail, const char *hint);
SiftStatus	sift_rs_sqlstate_to_status(int sqlerrcode);

#define RS_SHIM_TRY(err_out, st_var) \
	do { \
		SiftStatus *const _rs_stp = &(st_var); \
		SiftErrBuf *const _rs_ebp = (err_out); \
		void (*const _rs_saved_hook)(void) = pgshim_error_hook; \
		sigjmp_buf *const _rs_saved_jmp = sift_rs_host_jmp; \
		sigjmp_buf *const _rs_saved_pg_exc = PG_exception_stack; \
		ErrorContextCallback *const _rs_saved_errctx = error_context_stack; \
		sigjmp_buf _rs_local_jmp; \
		*_rs_stp = SIFT_STATUS_OK; \
		sift_rs_host_jmp = &_rs_local_jmp; \
		PG_exception_stack = &_rs_local_jmp; \
		pgshim_error_hook = sift_rs_host_error_hook; \
		if (sigsetjmp(_rs_local_jmp, 0) == 0) \
		{

#define RS_SHIM_CATCH() \
		} \
		else \
		{ \
			SiftStatus _rs_st = sift_rs_sqlstate_to_status(pgshim_sqlstate); \
			sift_rs_errbuf_set(_rs_ebp, _rs_st, pgshim_errmsg, NULL, \
							   pgshim_errhint[0] != '\0' ? pgshim_errhint : NULL); \
			if (_rs_ebp != NULL && _rs_st == SIFT_STATUS_ERR_HOST_PROPAGATE) \
				_rs_ebp->arg0 = (uint32_t) pgshim_sqlstate; \
			*_rs_stp = _rs_st; \
		} \
		PG_exception_stack = _rs_saved_pg_exc; \
		error_context_stack = _rs_saved_errctx; \
		pgshim_error_hook = _rs_saved_hook; \
		sift_rs_host_jmp = _rs_saved_jmp; \
	} while (0)

#endif							/* SIFT_TEST_RS_SHIM_H */
