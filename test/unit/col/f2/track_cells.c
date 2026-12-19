/* An aborted allocation must leave no usable trigger state for the next command. */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"
#include "test/common/pgshim.h"

MemoryContext TopTransactionContext = (MemoryContext) 1;

#include "col/f2/track.c"

sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;

static FormData_pg_index index_form = {.indisready = true};
static RelationData index_rel = {.rd_index = &index_form};
static SiftF2Rel wide = {.ncols = PG_INT32_MAX};

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

bool
sift_col_track_index_live(Oid index)
{
	return true;
}

Relation
index_open(Oid relationId, LOCKMODE lockmode)
{
	return &index_rel;
}

bool
sift_quarantine_skips(Relation index, SiftQuarSkip kind)
{
	return false;
}

const SiftColFormatOps *
sift_col_ops(Relation index)
{
	static const SiftColFormatOps f2 = {.tracks_addresses = true};

	return &f2;
}

SiftF2Rel *
sift_f2_rel(Relation index)
{
	return &wide;
}

SiftTxnStage *
sift_stage_get(Relation rel, const SiftPartSpec *spec)
{
	return NULL;
}

bool
sift_f2_journal_on(Relation index)
{
	return false;
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

int
main(void)
{
	SiftColTrackEntry entry = {.trigger = 7,.index = 42,.generation = 1,.cx = TopTransactionContext};
	TriggerData td = {0};
	TrackCtx   *ctx = ctx_get(&entry);
	volatile bool failed = false;

	pgshim_error_hook = pg_re_throw;
	PG_TRY();
	{
		ctx_make(ctx, &entry, &td);
	}
	PG_CATCH();
	{
		failed = true;
	}
	PG_END_TRY();
	SIFT_CHECKF(failed, "the cells of %d columns were allocated", wide.ncols);
	SIFT_CHECKF(ctx->generation == 0 && ctx->own.cells == NULL, "a failed allocation published an incomplete trigger state");
	entry.generation++;
	ctx = ctx_get(&entry);
	SIFT_CHECKF(ctx == entry.state && ctx->generation == 0 && !ctx->live, "the next command reused an incomplete trigger state");
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
const SiftCatalog * sift_catalog(void) { pgshim_unreached("sift_catalog"); }
bool sift_col_meta_copies_trigger(Relation rel, Oid trigger) { pgshim_unreached("sift_col_meta_copies_trigger"); }
SiftColRel * sift_col_rel(Relation index) { pgshim_unreached("sift_col_rel"); }
void sift_col_track_orphan_fired(void) { pgshim_unreached("sift_col_track_orphan_fired"); }
uint64 sift_stage_epoch(void) { pgshim_unreached("sift_stage_epoch"); }
