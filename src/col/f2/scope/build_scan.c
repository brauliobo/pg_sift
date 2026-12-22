#include "postgres.h"
#include "core/bounds.h"

#include "miscadmin.h"
#include "storage/fd.h"

#include "col/f2/cube/part_contrib.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/probe.h"
#include "col/f2/scope/sibling_preagg.h"
#include "core/f2/manifest/source.h"
#include "core/f2/gate.h"
#include "core/maint/sched.h"
#include "core/page_io.h"
#include "core/tempfile.h"

static void
input_cleanup(void *arg)
{
	sift_phase_visit(sift_resource_id(scope_build_scan, input_cleanup_visits, count));
	FileSetDeleteAll(arg);
}

static void
input_add(SiftScopeCursor *scan, const SiftPartDesc *d, uint64 part_id)
{
	SiftScopeInput *in = scan->input;
	SiftScopeInputPart part = {*d, part_id, in->granules};

	sift_phase_visit(sift_resource_id(scope_build_scan, input_add_visits, count));
	if (part.d.ngranules == 0)
	{
		MemoryContext old = MemoryContextSwitchTo(scan->cx);

		part.d.ngranules = sift_part_open_desc(scan->rel, d, (uint32) part_id)->hdr.ngranules;
		MemoryContextSwitchTo(old);
		MemoryContextReset(scan->cx);
		if (part.d.ngranules == 0)
			return;
	}
	if (in->nparts == PG_UINT32_MAX || part.d.ngranules > PG_UINT32_MAX - in->granules)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("too many granules for a scope summary"),
						errdetail("A scope summary can address at most %u granules.", PG_UINT32_MAX)));
	if (in->nparts < lengthof(in->local))
		in->local[in->nparts] = part;
	else
	{
		if (scan->file == NULL)
		{
			MemoryContextCallback *cb = palloc_object(MemoryContextCallback);

			FileSetInit(&in->files);
			*cb = (MemoryContextCallback) {.func = input_cleanup,.arg = &in->files};
			MemoryContextRegisterResetCallback(CurrentMemoryContext, cb);
			scan->file = BufFileCreateFileSet(&in->files, "parts");
			BufFileWrite(scan->file, in->local, sizeof(in->local));
			memset(in->local, 0, sizeof(in->local));
		}
		BufFileWrite(scan->file, &part, sizeof(part));
	}
	in->nparts++;
	in->rows += d->nrows;
	in->pages += SIFT_PAYLOAD_PAGES(d->nbytes);
	in->max_gen = Max(in->max_gen, d->part_gen);
	in->granules += part.d.ngranules;
	if (part_id != 0)
	{
		if (in->first_part_id == 0)
			in->first_part_id = part_id;
		else if (in->first_part_id != part_id)
			in->multi_part_ids = true;
		if (part_id != in->last_part_id)
		{
			in->last_part_id = part_id;
			in->ndistinct_parts++;
		}
	}
}

static void
capture_entry(SiftScopeCursor *scan, const SiftPartitionEntry *entry, uint32 flags)
{
	SiftSourceCursor cursor;
	SiftSourcePage page;

	sift_phase_visit(sift_resource_id(scope_build_scan, capture_entry_visits, count));
	sift_source_begin(&cursor, entry);
	while (sift_source_next(scan->rel, entry, &cursor, &page))
	{
#ifdef SIFT_TESTING
		scan->descriptors += page.n;
		scan->max_parts = Max(scan->max_parts, page.n);
#endif
		for (uint32 i = 0; i < page.n; i++)
			if (sift_f2s_part_at_watermark(&page.parts[i], flags))
				input_add(scan, &page.parts[i], entry->part_id);
	}
}

static bool
capture_partition(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, void *arg)
{
	SiftScopeCursor *scan = arg;

	scan->input->has_l0 |= tail->l0_head != InvalidBlockNumber;
	capture_entry(scan, entry, 0);
	return false;
}

static void
seal_input(SiftScopeCursor *scan)
{
	if (scan->file != NULL)
	{
		BufFileExportFileSet(scan->file);
		sift_buffile_close(&scan->file);
	}
}

SiftScopeInput *
sift_f2s_snapshot(Relation rel, uint64 *version)
{
	SiftStructRead read;
	SiftScopeCursor scan = {.rel = rel,.input = palloc0_object(SiftScopeInput),
		.cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope manifest")};

	sift_phase_visit(sift_resource_id(scope_build_scan, f2s_snapshot_visits, count));
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftManifestWalk walk = sift_manifest_walk_open(&read);

		*version = walk.version;
		sift_manifest_walk_partitions(&walk, capture_partition, &scan);
		sift_manifest_walk_close(&walk);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	MemoryContextDelete(scan.cx);
	seal_input(&scan);
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope summary manifest parts=%u max=%u", scan.descriptors, scan.max_parts);
#endif
	return scan.input;
}

void
sift_f2s_capture(SiftScopeCursor *scan, const SiftManifestRead *mr, uint32 flags)
{
	sift_phase_visit(sift_resource_id(scope_build_capture, f2s_capture_visits, count));
	scan->input = palloc0_object(SiftScopeInput);
	for (int i = 0; i < mr->n; i++)
		capture_entry(scan, &mr->entries[i], flags);
	seal_input(scan);
}

static SiftScopeInputPart
input_at(SiftScopeCursor *scan, uint32 i)
{
	SiftScopeInput *in = scan->input;
	SiftScopeInputPart part;

	sift_phase_visit(sift_resource_id(scope_build_scan, input_at_visits, count));
	Assert(i < in->nparts);
	if (in->nparts <= lengthof(in->local))
		return in->local[i];
	if (scan->file == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(MemoryContextGetParent(scan->cx));

		scan->file = BufFileOpenFileSet(&in->files, "parts", O_RDONLY, false);
		scan->next = 0;
		MemoryContextSwitchTo(old);
	}
	if (scan->next != i)
		sift_f2_scope_file_seek(scan->file, (uint64) i * sizeof(part));
	BufFileReadExact(scan->file, &part, sizeof(part));
	scan->next = i + 1;
	return part;
}

static void
write_parts(void *arg, SiftScopeWrite *out)
{
	SiftScopeCursor *scan = arg;

	sift_phase_visit(sift_resource_id(scope_build_scan, write_parts_visits, count));
	for (uint32 i = 0; i < scan->input->nparts; i++)
	{
		const SiftScopeInputPart part = input_at(scan, i);
		const SiftScopePartMapEntry entry = {part.d.part_gen, part.base, part.d.ngranules};

		sift_scope_write(out, &entry, sizeof(entry));
	}
	sift_buffile_close(&scan->file);
}

static void
write_owners(void *arg, SiftScopeWrite *out)
{
	SiftScopeCursor *scan = arg;

	sift_phase_visit(sift_resource_id(scope_refresh_part_local, write_owners_visits, count));
	for (uint32 i = 0; i < scan->input->nparts; i++)
	{
		const uint64 pid = input_at(scan, i).part_id;

		sift_scope_write(out, &pid, sizeof(pid));
	}
	sift_buffile_close(&scan->file);
}

void
sift_f2s_cursor_source(SiftScopeCursor *scan)
{
	const SiftScopeInput *in = scan->input;
	const bool	part_align = sift_part_counts_allow_part_align(in->ndistinct_parts, in->granules);

	scan->source = (SiftScopePartSource) {.nparts = in->nparts,.granules = in->granules,.max_gen = in->max_gen,
		.multi_part_ids = part_align && in->multi_part_ids,.arg = scan,
		.write_owners = part_align ? write_owners : NULL,.write = write_parts};
}

static void
release_part(SiftScopeCursor *scan)
{
	if (scan->part == NULL)
		return;
#ifdef SIFT_TESTING
	sift_f2s_note_window(scan);
#endif
	MemoryContextReset(scan->cx);
	scan->part = NULL;
}

void
sift_f2s_cursor_close(SiftScopeCursor *scan)
{
	release_part(scan);
	sift_buffile_close(&scan->file);
}

SiftF2ScopeParts *
sift_f2s_cursor_part(SiftScopeCursor *scan, uint32 i)
{
	SiftScopeInputPart part;
	MemoryContext old;
	SiftF2ScopeSlot *s;

	if (scan->part != NULL && scan->index == i)
		return scan->part;
	CHECK_FOR_INTERRUPTS();
	release_part(scan);
	part = input_at(scan, i);
	old = MemoryContextSwitchTo(scan->cx);
	scan->index = i;
	scan->part = sift_f2s_parts_new(scan->rel, scan->store, scan->heap, scan->cfg, scan->snap, scan->pm, 1);
	s = sift_f2s_parts_add(scan->part, &part.d, part.part_id, part.base, part.d.ngranules);
	s->scan = scan;
	s->end = s->ng;
	scan->source.active_gen = s->part_gen;
	scan->source.active_part_id = s->part_id;
	scan->opened++;
	s->window = sift_mem_allocset_exact_create(scan->cx, "sift scope metadata window");
	MemoryContextSwitchTo(old);
	return scan->part;
}

uint32
sift_f2s_cursor_find(SiftScopeCursor *scan, uint32 g)
{
	uint32		lo = 0,
				hi = scan->input->nparts;

	sift_phase_visit(sift_resource_id(scope_build_capture, f2s_cursor_find_visits, count));
	while (lo + 1 < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (input_at(scan, mid).base <= g)
			lo = mid;
		else
			hi = mid;
	}
	return lo;
}

void
sift_f2s_cursor_begin_pass(SiftScopeCursor *scan)
{
	sift_f2s_cursor_close(scan);
	scan->opened = scan->windows = scan->max_window = 0;
	scan->directory_bytes = scan->zone_bytes = scan->peak = 0;
}

void
sift_f2s_scan(SiftScopeCursor *scan, SiftScopeBuild *b, int excl_leaf, const SiftScopeDimPlan *dims,
			  uint32 first, uint32 end, SiftMemTracker *mem)
{
	uint32		i;
	SiftF2ScopeSiblingPreagg *volatile sp;

	sift_phase_visit(sift_resource_id(scope_build_scan, f2s_scan_visits, count));
	sift_f2s_cursor_begin_pass(scan);
	i = first == 0 ? 0 : sift_f2s_cursor_find(scan, first);
	sp = sift_f2s_sibling_preagg_open(scan->heap, scan->rel, scan->store, scan->cfg, excl_leaf);
#ifdef SIFT_TESTING
	scan->granule_visits = 0;
	sift_f2s_pair_fold(scan->pm, true);
#endif
	PG_TRY();
	{
		for (uint32 g = first; g < end; i++)
		{
			SiftF2ScopeParts *p = sift_f2s_cursor_part(scan, i);
			SiftF2ScopeSlot *s = p->s;
			const SiftScopeGranSource src = sift_f2s_source(p);
			const uint32 limit = Min(end, s->base + s->ng);

			s->end = limit - s->base;
			p->batch_mem = mem;
			p->build = b;
			p->sibling_preagg = sp;
#ifdef SIFT_TESTING
			elog(DEBUG2, "scope span claim %d " UINT64_FORMAT " %u %u", MyProcPid, s->part_gen, g - s->base, s->end);
#endif
			p->dim_plan = dims;
			p->excl_leaf = excl_leaf;
			if (sp != NULL && g == s->base && limit == s->base + s->ng &&
				!sift_maint_step_lock_waiter() &&
				sift_scope_build_try_preagg_part(b, &src, s->base, s->ng))
			{
				for (uint32 gi = 0; gi < s->ng; gi++)
				{
#ifdef SIFT_TESTING
					scan->granule_visits++;
#endif
					if (sift_scope_build_reports_granule(b, s->base + gi))
						sift_f2s_granule_done(p, s, gi);
				}
				(void) sift_mem_used(mem);
#ifdef SIFT_TESTING
				if (g == first && p->sc->report_progress)
					SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_LOOKUP);
#endif
				g = limit;
				continue;
			}
			for (; g < limit; g++)
			{
				CHECK_FOR_INTERRUPTS();
				if (sift_maint_step_lock_waiter())
					break;
				sift_scope_build_on_granule(b, &src, g);
#ifdef SIFT_TESTING
				scan->granule_visits++;
#endif
				if (sift_scope_build_reports_granule(b, g))
					sift_f2s_granule_done(p, s, g - s->base);
				(void) sift_mem_used(mem);
#ifdef SIFT_TESTING
				if (g == first && p->sc->report_progress)
					SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_LOOKUP);
#endif
			}
			if (sift_maint_step_lock_waiter())
				break;
		}
	}
	PG_FINALLY();
	{
		sift_f2s_sibling_preagg_close(sp);
	}
	PG_END_TRY();
#ifdef SIFT_TESTING
	sift_f2s_pair_fold(scan->pm, false);
#endif
	sift_f2s_cursor_close(scan);
#ifdef SIFT_TESTING
	if (scan->cfg->report_progress)
		elog(DEBUG1, "scope summary fold pid=%d first=%u end=%u spans=%u windows=%u max=%u peak=%zu dir=" UINT64_FORMAT " zones=" UINT64_FORMAT,
			 MyProcPid, first, end, scan->opened, scan->windows, scan->max_window, scan->peak, scan->directory_bytes, scan->zone_bytes);
#endif
}
