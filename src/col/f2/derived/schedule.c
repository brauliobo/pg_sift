#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/xact.h"
#include "commands/defrem.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "storage/sharedfileset.h"
#include "utils/snapmgr.h"
#include "utils/wait_event.h"

#include "agg/order/bsort.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/derived/dirty_plan.h"
#include "col/f2/derived/span.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/journal.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/index_range.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/source.h"
#include "core/f2/progress.h"
#include "core/memtrack.h"
#include "core/parbuild.h"
#include "core/spool.h"

#define CLAIM_BYTES (256 * 1024)
#define LEDGER_BYTES (104 * 1024)

typedef struct Claim
{
	SiftDerivedSourcePart source;
	uint32		first;
	uint32		end;
	uint64		rows;
	uint64		reads;
	int			next;
	SiftSpoolRef records;
} Claim;

typedef struct ClaimWindow
{
	SiftParCommon common;
	Oid			base;
	Oid			refresh_heap;
	SiftParBarrier barrier;
	SharedFileSet files;
	Size		budget;
	uint8		link_mode;
	int			n;
	Claim		claims[16];
	int			head[FLEXIBLE_ARRAY_MEMBER];
} ClaimWindow;

typedef struct Participant
{
	Relation	heap;
	Relation	index;
	const SiftDerivedBase *base;
	const SiftPreaggIndexSpec *spec;
	ClaimWindow *window;
	SiftSpoolArena *arena;
	SiftParMember phase;
	SiftMemTracker mem;
	MemoryContext cx;
	uint64		granules;
	int			who;
} Participant;

typedef struct Schedule
{
	Participant leader;
	SiftDerivedBuild *build;
	SiftBlockSort *whole;
	MemoryContext scratch;
	Size		peak;
	uint64		pages;
	uint64		reads;
	uint32		window;
	uint64		limit;
	uint64		consumed;
	uint64		split;
	uint64		rows;
	uint64		last;
	uint64		visits;
	uint64		claimed;
	uint64		completed;
	uint64		*loads;
	uint64		cap;
	int			*tail;
	int			nparts;
	int			participants;
	uint64		total;
	bool		progress;
	bool		unordered;
	bool		dispatch;
} Schedule;

PGDLLEXPORT void sift_preagg_span_worker(dsm_segment *seg, shm_toc *toc);

static void
participant_begin(Participant *p)
{
	p->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived source part");
	sift_mem_init_sub(&p->mem, "preagg_par_build", p->cx, false, p->window->budget);
#ifdef SIFT_TESTING
	sift_test_granule_dir_loads = 0;
#endif
}

static void
participant_end(Participant *p)
{
#ifdef SIFT_TESTING
	elog(DEBUG1, "sift preagg build: participant granules = " UINT64_FORMAT ", directory loads = " UINT64_FORMAT ", peak bytes = %zu, budget = %zu",
		 p->granules, sift_test_granule_dir_loads, p->mem.peak_bytes, p->mem.budget);
#endif
	sift_mem_end(&p->mem);
	MemoryContextDelete(p->cx);
}

static void
execute_claims(Participant *p)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, execute_claims_visits, count));
	ClaimWindow *w = p->window;

	for (int i = w->head[p->who]; i >= 0; i = w->claims[i].next)
	{
		Claim *claim = &w->claims[i];
		const SiftDerivedSourcePart *src = &claim->source;
		MemoryContext old = MemoryContextSwitchTo(p->cx);
		SiftDerivedOutput out = {0};
		SiftDerivedBuild b = {.budget = w->budget,.mem = &p->mem,.guard.cx = p->cx,
			.ledger.header.link_mode = w->link_mode,.ledger.output = &out};

		out.records = sift_spool_shared(p->arena, &w->files.fs, psprintf("claim-%d", i));
		if (claim->first == 0 && claim->end == src->part.ngranules)
			sift_preagg_index_part(p->heap, p->index, p->base, p->spec, src, &b);
		else
			sift_preagg_build_range(p->heap, p->index, p->base, src, p->spec, claim->first, claim->end, &b, NULL);
		claim->rows = b.base_rows_rescanned;
		claim->reads = b.granules_read;
		claim->records = sift_spool_export(out.records);
		p->granules += claim->end - claim->first;
		(void) sift_mem_used(&p->mem);
		MemoryContextSwitchTo(old);
		MemoryContextReset(p->cx);
	}
}

void
sift_preagg_span_worker(dsm_segment *seg, shm_toc *toc)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, preagg_span_worker_visits, count));
	SiftParWorker worker;
	Participant *p = palloc0_object(Participant);
	MemoryContext old = CurrentMemoryContext;

	sift_par_worker_begin(&worker, toc);
	ClaimWindow *w = worker.shared;

	if (OidIsValid(w->refresh_heap))
	{
		worker.heaplock = AccessShareLock;
		worker.heap = table_open(w->refresh_heap, AccessShareLock);
	}
	Relation rel = w->base == RelationGetRelid(worker.heap) ? worker.heap : index_open(w->base, AccessShareLock);
	const SiftDerivedBase base = sift_derived_base_of(worker.heap, worker.index, rel, sift_f2_store_open(rel));

	SharedFileSetAttach(&w->files, seg);
	*p = (Participant) {.heap = worker.heap,.index = worker.index,.base = &base,.window = w,.arena = worker.parts,
		.who = ParallelWorkerNumber + 1};
	if (worker.restored)
		PushActiveSnapshot(worker.snapshot);
	PG_TRY();
	{
		sift_par_barrier_join(&p->phase, &w->barrier, NULL);
		p->spec = sift_derived_ops(worker.index)->prepare(worker.heap, worker.index, &base, false);
		SIFT_INVARIANT(p->spec != NULL, "open the validated preaggregate specification");
		while (sift_par_barrier_arrive(&p->phase, PG_WAIT_EXTENSION))
		{
			if (w->n == 0)
			{
				sift_par_barrier_finish(&p->phase);
				break;
			}
			if (p->cx == NULL)
				participant_begin(p);
			execute_claims(p);
			if (!sift_par_barrier_arrive(&p->phase, PG_WAIT_EXTENSION))
				break;
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		sift_par_barrier_leave(&p->phase);
		if (worker.restored)
			PopActiveSnapshot();
		if (p->cx != NULL)
			participant_end(p);
	}
	PG_END_TRY();
	if (rel != worker.heap)
		index_close(rel, AccessShareLock);
	sift_par_worker_end(&worker);
}

static void
part_done(Schedule *s, uint64 rows)
{
	s->completed++;
	if (s->progress)
		sift_f2_progress_part_done(s->leader.index, rows);
	else
		sift_progress_build_rows(rows);
}

static void
flush_claims(Schedule *s)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, flush_claims_visits, count));
	Participant *p = &s->leader;
	ClaimWindow *w = p->window;

	if (p->phase.joined)
		sift_par_barrier_lead(&p->phase, PG_WAIT_EXTENSION);
	execute_claims(p);
	if (p->phase.joined)
		sift_par_barrier_lead(&p->phase, PG_WAIT_EXTENSION);
	for (int i = 0; i < w->n; i++)
	{
		Claim *c = &w->claims[i];
		char name[32];
		SiftSpool *records;
		uint32 next = c->first;

		snprintf(name, sizeof(name), "claim-%d", i);
		records = sift_spool_open(p->arena, &w->files.fs, name, c->records);
		for (uint64 off = 0; off < c->records.len; off += sizeof(SiftDerivedRecord))
		{
			SiftDerivedRecord r;

			sift_spool_read(records, &r, sizeof(r));
			SIFT_INVARIANT(r.link.src_gen == c->source.part.part_gen && r.granule == next, "cover each source granule once");
			next += sift_derived_granule_span(&r);
			sift_derived_append(s->build, &r);
		}
		s->build->base_rows_rescanned += c->rows;
		s->build->granules_read += c->reads;
		SIFT_INVARIANT(next == c->end, "finish the assigned granules");
		sift_spool_close(records);
		sift_spool_delete(p->arena, &w->files.fs, name, c->records);
#ifdef SIFT_TESTING
		if (c->records.len > c->records.mem)
			sift_f2_build_add_derived_temp(c->records.len - c->records.mem);
#endif
		if (c->end == c->source.part.ngranules)
			part_done(s, c->source.part.nrows);
	}
	if (s->progress && s->completed == lengthof(w->claims) && !InterruptHoldoffCount)
		SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);
	w->n = 0;
	for (int i = 0; i < s->participants; i++)
		w->head[i] = -1;
}

static void
assign(Schedule *s, const SiftDerivedSourcePart *src, int owner, uint32 first, uint32 end)
{
	ClaimWindow *w = s->leader.window;

	if (s->participants == 1)
	{
		Participant *p = &s->leader;
		MemoryContext old = MemoryContextSwitchTo(p->cx);

		s->build->mem = &p->mem;
		sift_preagg_index_part(p->heap, p->index, p->base, p->spec, src, s->build);
		s->build->mem = NULL;
		s->claimed += end;
		p->granules += end;
		MemoryContextSwitchTo(old);
		MemoryContextReset(p->cx);
		part_done(s, src->part.nrows);
		return;
	}
	const int i = w->n++;

	w->claims[i] = (Claim) {.source = *src,.first = first,.end = end,.next = -1};
	if (w->head[owner] < 0)
		w->head[owner] = i;
	else
		w->claims[s->tail[owner]].next = i;
	s->tail[owner] = i;
	s->claimed += end - first;
	if (w->n == lengthof(w->claims))
		flush_claims(s);
}

static int
record_order(const uint8 *a, uint32 alen, uint64 ak, const uint8 *b, uint32 blen, uint64 bk, void *arg)
{
	uint32 x, y;

	if (ak != bk)
		return pg_cmp_u64(ak, bk);
	memcpy(&x, a + offsetof(SiftDerivedRecord, granule), sizeof(x));
	memcpy(&y, b + offsetof(SiftDerivedRecord, granule), sizeof(y));
	return pg_cmp_u32(x, y);
}

static int
least_loaded(const Schedule *s)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, least_loaded_visits, count));
	int at = 0;

	for (int i = 1; i < s->participants; i++)
		if (s->loads[i] < s->loads[at])
			at = i;
	return at;
}

static void
assign_split(Schedule *s, const SiftDerivedSourcePart *src)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, assign_split_visits, count));
	const uint32 ng = src->part.ngranules;
	const int owner = least_loaded(s);

	if (s->loads[owner] + ng <= s->cap)
	{
		assign(s, src, owner, 0, ng);
		s->loads[owner] += ng;
	}
	else
	{
		uint32 first = 0;
		uint64 remaining = s->split;

		for (int i = 0; i < s->participants && first < ng; i++)
		{
			const SiftBuildSpan span = sift_build_span_level(remaining, s->loads + i, 0, s->participants - i);
			const uint32 n = Min(ng - first, span.end);

			if (n > 0)
			{
				assign(s, src, i, first, first + n);
				s->loads[i] += n;
				first += n;
			}
			remaining -= span.end;
		}
		SIFT_INVARIANT(first == ng, "assign every granule of a divided part");
	}
	s->split -= ng;
}

static bool
visit_parts(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, void *arg)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, visit_parts_visits, count));
	Schedule *s = arg;
	SiftSourceCursor cursor;
	SiftSourcePage page;

	sift_source_begin(&cursor, entry);
	while (sift_source_next(rel, entry, &cursor, &page))
	{
		s->peak = Max(s->peak, cursor.peak + sizeof(cursor) + sizeof(page));
		s->pages++;
		s->window = Max(s->window, page.n);
		for (uint32 i = 0; i < page.n; i++)
		{
			const SiftPartDesc *d = &page.parts[i];
			if (d->level == 0 && !(d->nrows >= SIFT_GRANULE_ROWS &&
								   !(d->flags & SIFT_PART_FLAG_UNFROZEN)))
				continue;
			if (s->consumed >= s->limit)
			{
				s->reads += cursor.reads;
				sift_source_close(&cursor);
				return true;
			}
			SiftDerivedSourcePart src = {*d, (uint32) entry->part_id, false};

			if (d->ngranules == 0)
			{
				MemoryContext header = sift_mem_allocset_exact_create(s->scratch, "sift preagg part header");
				MemoryContext old = MemoryContextSwitchTo(header);

				src.part.ngranules = sift_part_open_desc(rel, d, src.part_id)->hdr.ngranules;
				MemoryContextSwitchTo(old);
				MemoryContextDelete(header);
			}
			const uint32 ng = src.part.ngranules;
			const bool split = ng > 0 && d->dv_blk == InvalidBlockNumber;

			s->consumed += d->nbytes;
			s->visits++;
			if (!s->dispatch)
			{
				s->nparts++;
				s->rows += d->nrows;
				s->total += Max(ng, 1);
				s->unordered |= d->part_gen <= s->last;
				s->last = d->part_gen;
				if (split)
					s->split += ng;
				else
				{
					if (s->whole == NULL)
						s->whole = sift_bsort_begin_raw(CurrentMemoryContext, SIFT_MEM_MIN_SORT_KB * 1024, -1, false, false, sift_bsort_bytes_cmp, NULL);
					sift_bsort_put_raw(s->whole, ((uint64) (UINT32_MAX - ng) << 32) | (uint32) s->nparts, &src, sizeof(src));
				}
			}
			else if (split)
			{
				sift_derived_epoch_add(&s->build->ledger, src.part_id, &src.part);
				assign_split(s, &src);
			}
		}
	}
	s->reads += cursor.reads;
	return false;
}

static void
dispatch(Schedule *s, const SiftManifestWalk *walk)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, dispatch_visits, count));
	Participant *p = &s->leader;
	const int n = s->participants;
	SiftDerivedOutput *out = palloc0_object(SiftDerivedOutput);

	SiftDerivedLedger *ledger = &s->build->ledger;

	ledger->epochs = palloc_array(SiftDerivedEpoch, s->nparts);
	ledger->validated.version = walk->version;
	out->pending = sift_spool_budget(8192);
	s->build->ledger.output = out;
	s->loads = MemoryContextAllocZero(s->scratch, n * sizeof(uint64));
	const uint64 share = (s->total + n - 1) / n;

	s->cap = n == 1 ? s->total : Min((s->total + 1) / 2, share + share / 2);
	s->tail = MemoryContextAlloc(s->scratch, n * sizeof(int));
	for (int i = 0; i < n; i++)
		p->window->head[i] = -1;
	if (s->unordered || s->whole != NULL)
		out->sort = sift_bsort_begin_raw(CurrentMemoryContext, SIFT_MEM_MIN_SORT_KB * 1024, -1, false, false, record_order, NULL);
	else
	{
		SiftSpoolArena *arena = palloc(sift_spool_arena_size(LEDGER_BYTES));

		sift_spool_arena_init(arena, LEDGER_BYTES);
		out->records = sift_spool_shared(arena, NULL, NULL);
	}
	if (s->whole != NULL)
	{
		const uint8 *data;
		uint32 len;

		sift_bsort_finish(s->whole);
		while (sift_bsort_next_raw(s->whole, &data, &len))
		{
			SiftDerivedSourcePart src;
			const int at = least_loaded(s);

			memcpy(&src, data, sizeof(src));
			(void) sift_dv_refresh_desc(walk->rel, &src.part);
			sift_derived_epoch_add(ledger, src.part_id, &src.part);
			s->loads[at] += Max(src.part.ngranules, 1);
			assign(s, &src, at, 0, src.part.ngranules);
		}
#ifdef SIFT_TESTING
		if (sift_bsort_spilled(s->whole))
			sift_f2_build_add_derived_temp(sift_bsort_spilled_bytes(s->whole));
#endif
		sift_bsort_end(s->whole);
		s->whole = NULL;
	}
	s->dispatch = true;
	s->consumed = 0;
	if (s->split > 0)
	{
		MemoryContext old = MemoryContextSwitchTo(s->scratch);

		(void) sift_manifest_walk_partitions(walk, visit_parts, s);
		MemoryContextSwitchTo(old);
	}
	if (p->window->n > 0)
		flush_claims(s);
	if (p->phase.joined)
	{
		sift_par_barrier_lead(&p->phase, PG_WAIT_EXTENSION);
		sift_par_barrier_finish(&p->phase);
	}
	sift_progress_build_phase("summaries", s->nparts);
	if (out->sort != NULL)
		sift_bsort_finish(out->sort);
	else
		sift_spool_rewind(out->records);
	sift_progress_build_count(s->completed, s->nparts);
	qsort(ledger->epochs, ledger->validated.count, sizeof(*ledger->epochs), sift_derived_epoch_cmp);
	SIFT_INVARIANT(s->completed == s->nparts, "complete each source part once");
	SIFT_INVARIANT(s->build->base_rows_rescanned == s->rows, "scan each preaggregate source row once");
}

static void
run_schedule(Schedule *s, const SiftManifestWalk *walk, const IndexInfo *info, int planned)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, run_schedule_visits, count));
	Participant *p = &s->leader;
	const int useful = Max(s->nparts - 1, (int) Min(s->split, INT_MAX) - 1);
	const bool locked = BufferIsValid(sift_struct_read_meta(walk->rel));
	const bool concurrent = info != NULL && info->ii_Concurrent;
	const Oid heap = RelationGetRelid(p->heap);
	const Oid index = RelationGetRelid(p->index);
	const int workers = locked || IsInParallelMode() ? 0 : Min(planned, useful);
	const Size bytes = offsetof(ClaimWindow, head) + (workers + 1) * sizeof(int);
	const Size arena = sift_spool_arena_size(CLAIM_BYTES);
	SiftParLeader *volatile ldr = NULL;

	if (s->progress)
		sift_f2_progress_parts(p->index, s->rows, s->nparts);
	else
		sift_progress_build_phase("scan", s->rows);
	PG_TRY();
	{
		if (workers > 0)
		{
			Snapshot snapshot = info != NULL ? NULL : ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();

			sift_f2_journal_flush();
			ldr = sift_par_enter(concurrent);
			if (sift_par_setup(ldr, "sift_preagg_span_worker", workers, bytes, arena, snapshot))
			{
				ClaimWindow *w = ldr->shared;
				SiftParLeader *launch = ldr;

				w->common = (SiftParCommon) {info != NULL ? heap : InvalidOid, index, concurrent};
				w->refresh_heap = info != NULL ? InvalidOid : heap;
				w->base = RelationGetRelid(walk->rel);
				SharedFileSetInit(&w->files, ldr->pcxt->seg);
				sift_par_barrier_init(&w->barrier);
				sift_par_barrier_join(&p->phase, &w->barrier, ldr->pcxt);
				ldr = NULL;
				if (sift_par_launch(launch, "sift_preagg", p->index, workers, &p->phase))
					ldr = launch;
			}
			else
				ldr = NULL;
		}
		s->participants = ldr != NULL ? ldr->pcxt->nworkers_launched + 1 : 1;
		if (ldr != NULL)
			sift_par_barrier_await(&p->phase, s->participants, PG_WAIT_EXTENSION);
		p->window = ldr != NULL ? ldr->shared : MemoryContextAllocZero(s->scratch, bytes);
		p->window->n = 0;
		p->window->link_mode = s->build->ledger.header.link_mode;
		p->window->budget = sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, s->participants, 1);
		if (ldr != NULL)
		{
			p->arena = ldr->parts;
			sift_spool_arena_init(p->arena, CLAIM_BYTES);
		}
		participant_begin(p);
		dispatch(s, walk);
		if (ldr != NULL)
			sift_par_wait(ldr);
#ifdef SIFT_TESTING
		const SiftDerivedOutput *out = s->build->ledger.output;
		const uint64 spill = out->sort != NULL ? sift_bsort_spilled_bytes(out->sort) : sift_spool_temp_bytes(out->records);

		if (spill > 0)
			sift_f2_build_add_derived_temp(spill);
		if (sift_spool_spilled(out->pending))
			sift_f2_build_add_derived_temp(sift_spool_temp_bytes(out->pending));
		sift_f2_build_set_derived_workers(s->participants - 1);
		elog(DEBUG1, "sift preagg source: windows=" UINT64_FORMAT " lists=" UINT64_FORMAT " descriptors=%u scratch=%zu",
			 s->pages, s->reads, s->window, s->peak);
		sift_f2_build_set_derived_parts(s->nparts, out->written);
		elog(DEBUG1, "sift preagg schedule: planned=%d launched=%d parts=%d visits=" UINT64_FORMAT " claims=" UINT64_FORMAT
			 " reads=" UINT64_FORMAT " records=%d dsm=%zu sorted=%d", workers, s->participants - 1, s->nparts, s->visits, s->claimed, s->build->granules_read,
			 s->build->ledger.n, ldr ? bytes + arena : 0, out->sort != NULL);
#endif
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(s->build->guard.cx);
		s->build->mem = NULL;
		sift_fsm_note_orphans(&p->index->rd_locator);
		sift_par_barrier_leave(&p->phase);
		if (ldr != NULL)
			sift_par_end(ldr);
		if (p->cx != NULL)
			participant_end(p);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (ldr != NULL)
		sift_par_end(ldr);
	participant_end(p);
}

bool
sift_derived_schedule(Relation heap, Relation index, const SiftDerivedBase *base, const IndexInfo *info, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, derived_schedule_visits, count));
	const SiftPreaggIndexSpec *spec = sift_derived_ops(index)->prepare(heap, index, base, false);
	SiftStructRead read;
	MemoryContext old = CurrentMemoryContext;
	Schedule *s;
	bool scheduled;
	MemoryContext scratch;

	if (spec == NULL || spec->lookup.decl != NULL || spec->dict_leaves != NULL)
		return false;
	scratch = sift_mem_allocset_exact_create(old, "sift preagg schedule");

	MemoryContextSwitchTo(scratch);
	s = palloc0_object(Schedule);
	s->scratch = scratch;
	s->leader = (Participant) {.heap = heap,.index = index,.base = base,.spec = spec};
	s->build = build;
	s->progress = info != NULL;
	s->limit = info != NULL ? UINT64_MAX : build->budget;
	sift_struct_read_begin(base->rel, &read);
	PG_TRY();
	{
		SiftManifestWalk walk = sift_manifest_walk_open(&read);
		const bool more = sift_manifest_walk_partitions(&walk, visit_parts, s);

		MemoryContextSwitchTo(old);
		const int planned = info != NULL ? info->ii_ParallelWorkers :
			plan_create_index_workers(RelationGetRelid(heap), RelationGetRelid(index));
		const bool parallel_range = s->nparts == 1 && s->split > 1 && planned > 0;

		scheduled = more || (s->nparts > 0 && !parallel_range);
		if (scheduled)
		{
			build->ledger.header.derived_state = more ? SIFT_DERIVED_BUILDING : SIFT_DERIVED_READY;
			build->ledger.header.synced_base_manifest_version = more ? 0 : walk.version;
			run_schedule(s, &walk, info, planned);
		}
		else if (s->whole != NULL)
		{
			sift_bsort_end(s->whole);
			s->whole = NULL;
		}
		sift_manifest_walk_close(&walk);
	}
	PG_FINALLY();
	{
		if (s->whole != NULL)
		{
			sift_bsort_end(s->whole);
			s->whole = NULL;
		}
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	MemoryContextDelete(scratch);
	return scheduled;
}

void
sift_derived_plan_from_sorted(Relation heap, Relation index, const SiftDerivedBase *base,
							  const SiftDerivedOps *ops, const void *spec,
							  const SiftDerivedLedger *previous, const SiftPlanSnapshot *plan,
							  struct SiftDerivedListBuildView *lookup_view, struct SiftJournalVerdict *verdict,
							  SiftBlockSort *sorted, SiftDerivedResumeCursor cursor,
							  uint64 scan_cap, SiftDerivedDirtyPlan *out)
{
	SiftDerivedSourcePart *raw = NULL;
	const uint8 *data;
	uint32		len;
	int			n = 0,
				cap = 0;

	while (sift_bsort_next_raw(sorted, &data, &len))
	{
		if (n == cap)
		{
			const int	max_cap = (int) (MaxAllocSize / sizeof(SiftDerivedSourcePart));

			cap = Min(Max(cap * 2, 16), max_cap);
			raw = raw ? repalloc_array(raw, SiftDerivedSourcePart, cap) :
				palloc_array(SiftDerivedSourcePart, cap);
		}
		memcpy(&raw[n], data, sizeof(SiftDerivedSourcePart));
		n++;
	}
	sift_bsort_end(sorted);
	sift_derived_dirty_plan_build(heap, index, base, ops, spec, previous, plan,
								  lookup_view, verdict, raw, n,
								  previous != NULL, false, true, cursor, scan_cap, out);
	if (raw != NULL)
		pfree(raw);
}

void
sift_derived_report_telemetry(const SiftDerivedDirtyPlan *dplan, const SiftDerivedBuild *build,
							  uint16 defer_reasons)
{
	const SiftRefreshTelemetry telemetry = {
		.candidate_granules = dplan != NULL ? (uint32) Min(dplan->candidate_granules, PG_UINT32_MAX) : 0,
		.decoded_granules = build != NULL ? (uint32) Min(build->granules_read, PG_UINT32_MAX) : 0,
		.candidate_rows = dplan != NULL ? dplan->candidate_rows : 0,
		.candidate_bytes = dplan != NULL ? dplan->candidate_bytes : 0,
		.decoded_bytes = build != NULL ? build->scanned_bytes : 0,
		.unique_written_bytes = build != NULL ? build->written_bytes : 0,
		.rebuild_reasons = dplan != NULL ? dplan->rebuild_reasons : 0,
		.defer_reasons = (uint16) ((dplan != NULL ? dplan->defer_reasons : 0) | defer_reasons)
	};

	sift_progress_build_refresh(&telemetry);
}

void
sift_derived_dirty_plan_free(SiftDerivedDirtyPlan *plan)
{
	if (plan != NULL && plan->cx != NULL)
	{
		MemoryContextDelete(plan->cx);
		memset(plan, 0, sizeof(*plan));
	}
}
