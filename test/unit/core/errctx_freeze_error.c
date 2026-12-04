/*
 * test/unit/core/errctx_freeze_error.c - the line of a scope frozen around an extension of a relation (core/extlock.c, core/errctx.c) is kept in the scope, not in a context the
 * freeze ran in, and the extension thaws it whether it returns or raises: no scope is left frozen after an error, and a scope frozen again names its relation.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#include "core/errctx.c"
#include "core/extlock.c"

#define RELID 4242

static bool extend_fails;
static bool frozen_inside;

bool
IsTransactionState(void)
{
	return false;
}

Buffer
ExtendBufferedRelTo(BufferManagerRelation bmr, ForkNumber fork, BufferAccessStrategy strategy, uint32 flags, BlockNumber extend_to, ReadBufferMode mode)
{
	frozen_inside = sift_errctx_frozen_name(RELID) != NULL;
	if (extend_fails)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("could not extend")));
	return 1;
}

static void
extend(void *arg)
{
	(void) sift_extend_zeroed_to_bas(arg, 8, NULL);
}

int
main(void)
{
	RelationData rel = {0};
	SiftErrCtx	ctx;

	pgshim_error_hook = pgtry_throw;
	sift_errctx_push(&ctx, RELID);
	SIFT_CHECK(pgshim_try(extend, &rel));
	SIFT_CHECKF(frozen_inside && sift_errctx_frozen_name(RELID) == NULL, "an extension freezes the scope and thaws it once done");
	extend_fails = true;
	frozen_inside = false;
	SIFT_CHECKF(!pgshim_try(extend, &rel) && pgshim_sqlstate == ERRCODE_DISK_FULL, "the extension raises");
	SIFT_CHECKF(frozen_inside && sift_errctx_frozen_name(RELID) == NULL, "an extension that raises leaves no scope frozen");
	sift_errctx_freeze(&ctx);
	SIFT_CHECKF(sift_errctx_frozen_name(RELID) != NULL && strcmp(sift_errctx_frozen_name(RELID), "OID 4242") == 0, "a scope frozen again names its relation (%s)",
				sift_errctx_frozen_name(RELID));
	sift_errctx_thaw(&ctx);
	sift_errctx_pop(&ctx);
	pgshim_error_hook = NULL;
	return sift_check_summary();
}
