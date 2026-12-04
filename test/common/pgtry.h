/*
 * pgtry.h - PG_TRY in the code a test includes (after pgshim.h and the source): an ereport(ERROR) jumps to the innermost PG_TRY with InterruptHoldoffCount zeroed, as errfinish() does
 * in a backend, and from outside every PG_TRY to pgshim_try. A test sets pgshim_error_hook = pgtry_throw before the code under test raises.
 */
#ifndef SIFT_TEST_PGTRY_H
#define SIFT_TEST_PGTRY_H

#include "miscadmin.h"
#include "test/common/pgshim.h"

static void
pgtry_throw(void)
{
	if (PG_exception_stack == NULL)
		return;
	InterruptHoldoffCount = 0;
	siglongjmp(*PG_exception_stack, 1);
}

void
pg_re_throw(void)
{
	pgtry_throw();
	errfinish(__FILE__, __LINE__, __func__);
	pg_unreachable();
}

void
FlushErrorState(void)
{
}

ErrorData *
CopyErrorData(void)
{
	ErrorData  *e = palloc0(sizeof(ErrorData));

	e->sqlerrcode = pgshim_sqlstate;
	e->message = pstrdup(pgshim_errmsg);
	return e;
}

void
FreeErrorData(ErrorData *e)
{
	pfree(e->message);
	pfree(e);
}

#endif
