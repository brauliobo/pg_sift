#ifndef SIFT_CORE_RETRY_H
#define SIFT_CORE_RETRY_H

#include "core/limits.h"
#include "miscadmin.h"

#define SIFT_RETRY_TRIES sift_limit(retry_tries, 64)
#define SIFT_CHAIN_TRIES sift_limit(chain_tries, 1048576)

static __attribute__((cold, noreturn)) inline void
sift_retry_exhausted(void)
{
	ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
					errmsg("sift: retry budget exhausted"),
					errhint("Retry the transaction.")));
	pg_unreachable();
}

#define SIFT_RETRY_EXHAUSTED() sift_retry_exhausted()

static inline int
sift_retry_check(int attempt, int tries)
{
	if (attempt >= tries)
		SIFT_RETRY_EXHAUSTED();
	if (attempt)
		CHECK_FOR_INTERRUPTS();
	return attempt;
}

#define SIFT_RETRY_LOOP(attempt, max_tries) \
	for (int attempt##_tries = (max_tries), attempt = sift_retry_check(0, attempt##_tries); ; \
		 attempt = sift_retry_check(attempt + 1, attempt##_tries))

#endif
