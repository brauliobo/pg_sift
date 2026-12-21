/*
 * col/f2/cube/build_end_close.c - file cleanup and abort/reset callbacks for
 * SiftScopeBuild. Split from build_end.c.
 */
#include "core/host.h"
#include "storage/fd.h"

#include "col/f2/cube/build_int.h"
#include "col/f2/cube/emit_stream.h"
#include "core/memtrack.h"
#include "core/tempfile.h"

static void
run_close_files(SiftScopeBuild *b, void (*close_file) (BufFile *volatile *), void (*drop_em) (SiftEntityMonthAcc *))
{
	close_file(&b->spills.spill.file);
	close_file(&b->spills.spill.offsets);
	close_file(&b->spills.spill.flags);
	sift_sbld_end_close(&b->end_work, &b->homes.parts, close_file);
	close_file(&b->l0pool.spill.file);
	close_file(&b->entries_pool.spill.file);
	close_file(&b->l1pool.spill.file);
	close_file(&b->raw[0].spill.file);
	close_file(&b->raw[1].spill.file);
	sift_mpost_close_files(&b->mpost, close_file);
	drop_em(b->em);
	b->em = NULL;
}

static void
build_close_files(SiftScopeBuild *b, void (*close_file) (BufFile *volatile *), void (*drop_em) (SiftEntityMonthAcc *))
{
	if (b->closed)
		return;
	b->closed = true;
	run_close_files(b, close_file, drop_em);
	if (b->pool_budget != NULL && b->pool_budget->live_cx == b->mcxt)
		b->pool_budget->live_cx = NULL;
	sift_mem_end(&b->mem);
}

void
sift_scope_build_abort(SiftScopeBuild *b)
{
	if (b == NULL || b->closed)
		return;
	sift_pcw_abort(&b->pcw);
	build_close_files(b, sift_buffile_close_unwind, sift_em_drop_unwind);
}

void
sift_scope_build_reset_cb(void *arg)
{
	build_close_files(arg, sift_buffile_close_unwind, sift_em_drop_unwind);
}

void
sift_scope_build_run_reset_cb(void *arg)
{
	SiftScopeBuild *b = arg;

	if (!b->closed)
		run_close_files(b, sift_buffile_close_unwind, sift_em_drop_unwind);
}
