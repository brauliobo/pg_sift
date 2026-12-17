/*
 * col/f2/scope/handoff.c - a shared memory slot, then an LZ4 file of the shared file set for what does not fit it.
 */
#include "postgres.h"

#include "storage/fd.h"

#include "col/f2/scope/handoff.h"
#include "core/f2/gate.h"
#include "core/tempfile.h"

void
sift_handoff_writer_init(SiftHandoffWriter *w, char *shm, uint64 cap, SharedFileSet *fs, const char *name, MemoryContext mcxt)
{
	*w = (SiftHandoffWriter) {.shm = shm,.cap = cap,.fs = fs,.name = name,.mcxt = mcxt};
}

void
sift_handoff_writer_set_budget(SiftHandoffWriter *w, SiftScopePoolBudget *budget)
{
	if (w->budget != NULL && w->budget_held > 0)
	{
		w->budget->used -= Min(w->budget->used, w->budget_held);
		w->budget_held = 0;
	}
	w->budget = budget;
	if (budget != NULL && w->shm_len > 0)
	{
		w->budget_held = w->shm_len;
		budget->used += w->shm_len;
		if (budget->used > budget->peak)
			budget->peak = budget->used;
	}
}

static uint64
handoff_shm_take(SiftHandoffWriter *w, uint64 len)
{
	uint64		avail = w->cap > w->shm_len ? w->cap - w->shm_len : 0;
	uint64		take = Min(len, avail);

	if (take == 0 || w->file != NULL)
		return 0;
	if (w->budget != NULL)
	{
		const uint64 live = w->budget->live_cx != NULL
			? Max(w->budget->used, (uint64) MemoryContextMemAllocated((MemoryContext) w->budget->live_cx, true))
			: w->budget->used;

		if (live >= w->budget->limit)
			return 0;
		take = Min(take, w->budget->limit - live);
		w->budget->used += take;
		w->budget_held += take;
		if (live + take > w->budget->peak)
			w->budget->peak = live + take;
	}
	return take;
}

void
sift_handoff_write(void *arg, const void *bytes, uint64 len)
{
	SiftHandoffWriter *w = arg;
	const uint64 take = handoff_shm_take(w, len);

	if (take > 0)
	{
		memcpy(w->shm + w->shm_len, bytes, take);
		w->shm_len += take;
	}
	w->raw_len += len;
	if (take == len)
		return;
#ifdef SIFT_TESTING
	const bool inline_dir = w->lz4.offsets == NULL;
#endif
	if (w->file == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(w->mcxt);

		w->file = BufFileCreateFileSet(&w->fs->fs, w->name);
		MemoryContextSwitchTo(old);
		sift_lz4w_init(&w->lz4, w->file, w->mcxt);
		if (w->shm_len > 0)
		{
			w->lz4.prefix = w->shm;
			w->lz4.prefix_cap = w->shm_len;
			sift_lz4w_write(&w->lz4, w->shm, w->shm_len);
		}
	}
	sift_lz4w_write(&w->lz4, (const char *) bytes + take, len - take);
#ifdef SIFT_TESTING
	if (inline_dir && w->lz4.offsets != NULL)
		SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_HANDOFF);
#endif
}

SiftHandoffLen
sift_handoff_finish(SiftHandoffWriter *w)
{
	SiftHandoffLen out = {.shm_len = w->shm_len,.raw_len = w->raw_len};

	if (w->file != NULL)
	{
#ifdef SIFT_TESTING
		elog(DEBUG1, "scope handoff write %s block %u blocks %u capacity %zu", w->name, w->lz4.blk,
			 w->lz4.nblks + (w->lz4.wlen != 0), lengthof(w->lz4.blk_off) - 1);
#endif
		out.disk_len = sift_lz4w_finish(&w->lz4);
		SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_HANDOFF_END);
	}
	if (w->budget != NULL && w->budget_held > 0)
	{
		w->budget->used -= Min(w->budget->used, w->budget_held);
		w->budget_held = 0;
	}
	sift_buffile_close(&w->file);
	return out;
}

void
sift_handoff_reader_open(SiftHandoffReader *r, char *shm, SiftHandoffLen len, SharedFileSet *fs, const char *name)
{
	*r = (SiftHandoffReader) {.shm = shm};
	if (len.disk_len == 0)
		return;
	r->file = BufFileOpenFileSet(&fs->fs, name, O_RDONLY, false);
	sift_lz4r_open(&r->lz4, r->file, len.disk_len);
	r->lz4.prefix = shm;
	r->lz4.prefix_cap = len.shm_len;
#ifdef SIFT_TESTING
	strlcpy(r->name, name, sizeof(r->name));
	elog(DEBUG1, "scope handoff read %s block %u blocks %u capacity %zu", name, r->lz4.blk, r->lz4.nblks, lengthof(r->lz4.blk_off) - 1);
#endif
	SIFT_INVARIANT(r->lz4.raw_len == len.raw_len, "scope handoff: %s holds %llu bytes including the %llu of its slot, not %llu",
				   name, (unsigned long long) r->lz4.raw_len, (unsigned long long) len.shm_len, (unsigned long long) len.raw_len);
}

void
sift_handoff_read(void *arg, uint64 off, uint64 len, void *dst)
{
	SiftHandoffReader *r = arg;
	if (r->file == NULL)
		memcpy(dst, r->shm + off, len);
	else
		sift_lz4r_read(&r->lz4, off, len, dst);
}

void
sift_handoff_reader_close(SiftHandoffReader *r)
{
#ifdef SIFT_TESTING
	if (r->file != NULL)
		elog(DEBUG1, "scope handoff consumed %s " UINT64_FORMAT " blocks, " UINT64_FORMAT " refills",
			 r->name, r->lz4.blks_decompressed, r->lz4.refills);
#endif
	sift_lz4r_close(&r->lz4);
	sift_buffile_close(&r->file);
}
