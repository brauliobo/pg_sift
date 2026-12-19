/*
 * col/f2/scope/budget.c - unified refresh-wide memory budget and multi-quantum
 * part-prefix slicing for sift_scope builds and refreshes.
 */
#include "postgres.h"

#include "access/parallel.h"
#include "storage/fd.h"
#include "utils/snapmgr.h"

#include "col/f2/scope/budget.h"
#include "col/f2/scope/scope.h"
#include "col/f2/vacuum/run.h"
#include "col/scope/scope.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/sched.h"
#include "core/page_io.h"
#include "core/tempfile.h"

void
sift_f2s_refresh_budget_prepare(SiftScopeRefreshBudget *rb, MemoryContext root_cx, uint64 total_budget)
{
	const uint64 soft_total = temp_file_limit == 0 ? total_budget :
		(total_budget * SIFT_MEM_SOFT_PCT) / 100;
	const uint64 resident = (uint64) MemoryContextMemAllocated(root_cx, true);
	const uint64 remaining = total_budget > resident ? total_budget - resident : 0;
	const uint64 min_work = Min(total_budget, Max(total_budget / 8, (uint64) BLCKSZ * 16));
	const uint64 work = remaining > min_work ? remaining : min_work;
	const uint64 obj_cap = sift_f2s_obj_limit();
	const uint64 share = temp_file_limit == 0 ? work : Max(work / 8, (uint64) BLCKSZ * 2);

	*rb = (SiftScopeRefreshBudget) {
		.root_cx = root_cx,
		.total_budget = total_budget,
		.resident_bytes = resident,
		.remaining_bytes = remaining,
		.pool_limit = Min(obj_cap, share),
		.pool_budget = {.limit = soft_total, .live_cx = root_cx}
	};
}

void
sift_f2s_refresh_budget_bind(SiftScopeRefreshBudget *rb, SiftScopeBuildSpec *spec)
{
	const uint64 total_budget = rb->total_budget;
	const uint64 cx_live = (uint64) MemoryContextMemAllocated(rb->root_cx, true);
	const uint64 resident = Max(rb->pool_budget.used, cx_live);
	const uint64 remaining = total_budget > resident ? total_budget - resident : 0;
	const uint64 min_work = Min(total_budget, Max(total_budget / 8, (uint64) BLCKSZ * 16));
	const uint64 work = remaining > min_work ? remaining : min_work;
	const uint64 obj_cap = sift_f2s_obj_limit();
	const uint64 share = temp_file_limit == 0 ? work : Max(work / 8, (uint64) BLCKSZ * 2);

	rb->resident_bytes = resident;
	rb->remaining_bytes = remaining;
	rb->pool_limit = Min(obj_cap, share);
	spec->mem_budget = work;
	spec->pool_budget = &rb->pool_budget;
	spec->pool_limit = rb->pool_limit;
#ifdef SIFT_TESTING
	if (client_min_messages <= DEBUG1)
		elog(DEBUG1, "scope refresh budget total=" UINT64_FORMAT " resident=" UINT64_FORMAT
			 " work=" UINT64_FORMAT " pool_limit=" UINT64_FORMAT,
			 total_budget, resident, work, rb->pool_limit);
#endif
}

void
sift_f2s_refresh_budget_init(SiftScopeRefreshBudget *rb, MemoryContext root_cx,
							 uint64 total_budget, SiftScopeBuildSpec *spec)
{
	sift_f2s_refresh_budget_prepare(rb, root_cx, total_budget);
	sift_f2s_refresh_budget_bind(rb, spec);
}

uint32
sift_f2s_refresh_member_cap(const SiftScopeRefreshBudget *rb)
{
	const uint64 base_cap = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 64), MaxAllocSize / 64);
	uint64		avail;

	if (rb == NULL || rb->root_cx == NULL || rb->total_budget == 0)
		return (uint32) sift_limit_or(scope_refresh_members, base_cap);
	avail = Max(rb->pool_budget.used, (uint64) MemoryContextMemAllocated(rb->root_cx, true));
	avail = rb->total_budget > avail ? rb->total_budget - avail : 0;
	return (uint32) sift_limit_or(scope_refresh_members, Min(base_cap, Max(avail / 64, (uint64) 64)));
}

uint64
sift_f2s_refresh_pair_cap(const SiftScopeRefreshBudget *rb)
{
	const uint64 base_cap = Max((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 32), (uint64) 256);
	uint64		live;
	uint64		avail;

	if (rb == NULL || rb->root_cx == NULL || rb->total_budget == 0)
		return base_cap;
	live = Max(rb->pool_budget.used, (uint64) MemoryContextMemAllocated(rb->root_cx, true));
	avail = rb->total_budget > live ? rb->total_budget - live : 0;
	return Min(base_cap, Max(avail / 64, (uint64) 256));
}

void
sift_f2s_refresh_budget_attach(SiftScopeRefreshBudget *rb, ScopeObjectOutput *obj)
{
	sift_f2s_obj_init(obj, rb->pool_limit);
	sift_scpool_attach_budget(&obj->pool, &rb->pool_budget);
}

bool
sift_f2s_refresh_cap_diff(SiftF2PartDiff *diff, uint64 cap)
{
	uint32		take = 0;
	uint64		bytes = 0;

	const uint32 min_take = Max(diff->min_added, 1U);

	if (cap == 0 || diff->nadded <= min_take || diff->added_bytes == NULL)
		return false;
	for (uint32 i = 0; i < diff->nadded; i++)
	{
		const uint64 pb = Max(diff->added_bytes[i], (uint64) BLCKSZ);

		if (take >= min_take && bytes + pb > cap)
			break;
		bytes += pb;
		take++;
	}
	if (take >= diff->nadded)
		return false;
	diff->nadded = take;
	diff->nbridged = 0;
	diff->bridged_rows = 0;
	diff->partial = true;
#ifdef SIFT_TESTING
	if (client_min_messages <= DEBUG1)
		elog(DEBUG1, "scope refresh quantum slice take=%u bytes=" UINT64_FORMAT " cap=" UINT64_FORMAT,
			 take, bytes, cap);
#endif
	return true;
}

/* The parts added past the frontier of a staged build wait for the refresh of the summary it publishes; true when one waits */
bool
sift_f2s_refresh_hold_after(SiftF2PartDiff *diff, uint64 frontier)
{
	uint32		kept = 0;

	if (frontier == 0 || diff->nretired > 0)
		return false;
	for (uint32 i = 0; i < diff->nadded; i++)
		if (diff->added[i].part_gen <= frontier)
		{
			diff->added_bytes[kept] = diff->added_bytes[i];
			diff->added[kept++] = diff->added[i];
		}
	if (kept == diff->nadded)
		return false;
	diff->nadded = kept;
	return true;
}

static void
slice_cleanup(void *arg)
{
	FileSetDeleteAll(arg);
}

static SiftScopeInputPart
read_input_part(const SiftScopeInput *in, BufFile **file, uint32 i)
{
	SiftScopeInputPart part;

	if (in->nparts <= lengthof(in->local))
		return in->local[i];
	if (*file == NULL)
		*file = BufFileOpenFileSet((FileSet *) &in->files, "parts", O_RDONLY, false);
	BufFileReadExact(*file, &part, sizeof(part));
	return part;
}

static void
slice_append_part(SiftScopeInput *out, BufFile **file, const SiftScopeInputPart *part)
{
	if (out->nparts < lengthof(out->local))
		out->local[out->nparts] = *part;
	else
	{
		if (*file == NULL)
		{
			MemoryContextCallback *cb = palloc_object(MemoryContextCallback);

			FileSetInit(&out->files);
			*cb = (MemoryContextCallback) {.func = slice_cleanup, .arg = &out->files};
			MemoryContextRegisterResetCallback(CurrentMemoryContext, cb);
			*file = BufFileCreateFileSet(&out->files, "parts");
			BufFileWrite(*file, out->local, sizeof(out->local));
			memset(out->local, 0, sizeof(out->local));
		}
		BufFileWrite(*file, part, sizeof(*part));
	}
	out->nparts++;
	out->rows += part->d.nrows;
	out->pages += SIFT_PAYLOAD_PAGES(part->d.nbytes);
	out->max_gen = Max(out->max_gen, part->d.part_gen);
	out->granules += part->d.ngranules;
	if (part->part_id != 0)
	{
		if (out->first_part_id == 0)
			out->first_part_id = part->part_id;
		else if (out->first_part_id != part->part_id)
			out->multi_part_ids = true;
		if (part->part_id != out->last_part_id)
		{
			out->last_part_id = part->part_id;
			out->ndistinct_parts++;
		}
	}
}

SiftScopeInput *
sift_f2s_input_slice_budget(Relation rel, const SiftScopeInput *full,
							const SiftManifestRead *mr, uint64 cap, bool *partial_out, uint32 *total_out)
{
	SiftScopeCursor tmp = {0};
	const SiftScopeInput *src = full;
	BufFile    *in_file = NULL;
	BufFile    *out_file = NULL;
	SiftScopeInput *out = NULL;
	uint32		take = 0;
	uint64		bytes = 0;

	*partial_out = false;
	if (total_out != NULL)
		*total_out = 0;
	if (cap == 0)
		return NULL;
	if (src == NULL)
	{
		if (mr == NULL || mr->n == 0)
			return NULL;
		tmp.rel = rel;
		tmp.cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope slice capture");
		sift_f2s_capture(&tmp, mr, 0);
		MemoryContextDelete(tmp.cx);
		src = tmp.input;
	}
	if (total_out != NULL)
		*total_out = src->nparts;
	if (src->nparts <= 1)
		return NULL;
	for (uint32 i = 0; i < src->nparts; i++)
	{
		const SiftScopeInputPart part = read_input_part(src, &in_file, i);
		const uint64 pb = Max(part.d.nbytes, (uint64) BLCKSZ);

		if (take > 0 && bytes + pb > cap)
			break;
		bytes += pb;
		take++;
	}
	sift_buffile_close(&in_file);
	if (take >= src->nparts)
		return NULL;
	out = palloc0_object(SiftScopeInput);
	out->has_l0 = src->has_l0;
	out->frontier = src;
	for (uint32 i = 0; i < take; i++)
	{
		SiftScopeInputPart part = read_input_part(src, &in_file, i);

		part.base = out->granules;
		slice_append_part(out, &out_file, &part);
	}
	sift_buffile_close(&in_file);
	if (out_file != NULL)
	{
		BufFileExportFileSet(out_file);
		sift_buffile_close(&out_file);
	}
	*partial_out = true;
#ifdef SIFT_TESTING
	if (client_min_messages <= DEBUG1)
		elog(DEBUG1, "scope build quantum slice take=%u total=%u bytes=" UINT64_FORMAT " cap=" UINT64_FORMAT,
			 take, src->nparts, bytes, cap);
#endif
	return out;
}

/* The members whose pairs changed since the summary was written, past what a read patches when the journals cannot tell */
static uint32
pair_edits(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap)
{
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS] = {0};
	SiftConnKeys changed = {0};

	for (int j = 0; j < sift_scope_njournals(sift_scope_specs(rel)->s[ord]); j++)
		memcpy(&stamp[j], m->hdr.stamps[j].raw, sizeof(SiftConnStamp));
	if (sift_scope_vouch(rel, ord, stamp, snap) != SIFT_CONN_OK ||
		sift_scope_changed(rel, ord, stamp, snap, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, NULL, 0, NULL, &changed) != SIFT_CONN_OK)
		return UINT32_MAX;
	return changed.n;
}

bool
sift_f2_scope_request_refresh(Relation rel)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const int	nscope = sift_f2s_nscopes(store);
	MemoryContext cx, old;
	Snapshot	snap = NULL;
	volatile SiftScopeDue due = SIFT_SCOPE_FRESH;
	bool		ok = true;

	if (nscope == 0)
		return true;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope refresh due");
	old = MemoryContextSwitchTo(cx);
	snap = IsInParallelMode() ? (ActiveSnapshotSet() ? RegisterSnapshot(GetActiveSnapshot()) : NULL) : RegisterSnapshot(GetLatestSnapshot());
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
		for (int s = 0; s < nscope && due != SIFT_SCOPE_URGENT; s++)
		{
			SiftScopeMeta m; SiftF2PartDiff d;
			if (!sift_f2s_supported(rel, store, s)) continue;
			if (!sift_f2s_object(rel, s, &m, SIFT_SMETA_OPEN_LAZY_TOPK)) { due = SIFT_SCOPE_URGENT; continue; }
			sift_f2s_diff_parts(rel, &m, &mr, &d);
			due = Max(due, sift_f2s_due(&d, snap != NULL ? pair_edits(rel, s, &m, snap) : 0));
			sift_scope_meta_close(&m);
		}
	}
	PG_FINALLY();
	{
		if (snap != NULL) UnregisterSnapshot(snap);
		sift_horizon_vacuum_read_end(rel);
		MemoryContextSwitchTo(old); MemoryContextDelete(cx);
	}
	PG_END_TRY();
	if (due != SIFT_SCOPE_FRESH)
		ok = sift_f2_maint_request_tier(rel, SIFT_MK_SCOPE_REFRESH, due == SIFT_SCOPE_URGENT ? SIFT_TIER_P1 : SIFT_TIER_P2, 0, NULL);
	return ok;
}
