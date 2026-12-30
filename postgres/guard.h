#ifndef SIFT_GUARD_H
#define SIFT_GUARD_H
#include "postgres.h"
#include "core/sift.h"

/* A PostgreSQL error that Rust owns. The strings belong to data; without memory for a copy, data and cx are NULL. */
typedef struct SiftCaught
{
	MemoryContext cx;
	ErrorData  *data;
	const char *message;
	const char *detail;
	const char *hint;
	const char *context;
	int			sqlerrcode;
	int			cursorpos;
	int			internalpos;
} SiftCaught;

typedef enum SiftErrorField
{
	SIFT_ERROR_DETAIL, SIFT_ERROR_HINT, SIFT_ERROR_CONTEXT
} SiftErrorField;

extern bool sift_guard(void (*body) (void *), void *arg, SiftCaught *out);
extern void __attribute__((noreturn)) sift_rethrow(const SiftCaught *caught);
/* Raises the error as the innermost entry would and catches it. */
extern void sift_status_to_caught(SiftStatus st, const SiftErrBuf *err, SiftCaught *out);
/* Replaces the detail or the hint, or adds a line of context. Without memory the error stays as it is. */
extern void sift_caught_set(SiftCaught *caught, SiftErrorField field, const char *text, size_t len);
/* Hands the error to the innermost SiftFfiFrame, which raises it again when the status reaches it. */
extern SiftStatus sift_caught_to_status(const SiftCaught *caught, SiftErrBuf *err);
#endif
