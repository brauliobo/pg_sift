/*
 * col/f2/scope/build_par.c - the summary of a scope built by the participants of a parallel index build (max_parallel_maintenance_workers).
 *
 * Each participant claims bounded spans of granules in global order; the leader merges their objects. Map discovery counts whole parts
 * so that part-wide dictionaries contribute once. Both phases use the same workers and split the serial build's memory: a participant's builder
 * takes its share less what the participant holds when it begins. What the participants hand over goes through the shared memory of the build,
 * the bytes the serial build keeps its object in, and only what does not fit to a temporary file (handoff.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/parallel.h"
#include "access/table.h"
#include "executor/instrument.h"
#include "storage/dsm.h"
#include "utils/memutils.h"
#include "miscadmin.h"
#include "storage/barrier.h"
#include "storage/buffile.h"
#include "storage/condition_variable.h"
#include "storage/fd.h"
#include "storage/ipc.h"
#include "storage/sharedfileset.h"
#include "utils/rel.h"
#include "utils/wait_event.h"

#include "col/f2/cube/merge_par.h"
#include "col/f2/cube/probe.h"
#include "col/f2/derived/span.h"
#include "col/f2/scope/scope.h"
#include "core/errctx.h"
#include "core/f2/gate.h"
#include "core/shm/budget.h"
#include "core/memtrack.h"
#include "core/maint/sched.h"
#include "core/parbuild.h"

#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/handoff.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"
#include "core/tempfile.h"

#define MODE_MAPS	1
#define MODE_BUILD	2
#define BUILDER_PART 2			/* a participant's builder takes 1/BUILDER_PART of what its share leaves (build_budget) */

typedef struct ParPart
{
	SiftPartDesc d;
	uint64		part_id;
	uint32		base;
	uint32		ng;
} ParPart;

typedef struct ParShared
{
	SiftParCommon common;
	Oid			base_oid;
	int			mode;
	int			ord;
	int			nrings;
	int			ring_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int64		ring_unit[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int			excl_leaf;
	SiftScopeMapMeasures maps;
	SiftScopeListMeasures lists;
	SiftScopeBuildSpec spec;
	uint32		nparts;
	uint32		pm_nkeys;
	uint32		pm_nmembers;
	uint64		pm_npairs;
	uint32		dict_n;
	bool		pm_from_btree;
	bool		pm_probed;
	bool		pm_repeat;
	bool		pm_has_multi;
	uint32		pm_nsingle;
	int64		pm_first_multi;
	Size		keys_off;
	Size		members_off;
	Size		offsets_off;
	Size		ords_off;
	Size		dict_lens_off;
	Size		dict_data_off;
	Size		handoff_off;
	uint64		handoff_slot;
	pg_atomic_uint64 next;
	uint32		em_dropped;		/* atomic flag: any participant dropped sparse entity_month */
	int			nparticipants;
	bool		report_progress;
	bool		merge_active;
	SiftParBarrier phase;
	SiftScopeParMergePlan merge_plan;
	SharedFileSet fileset;
} ParShared;

typedef struct ParPool
{
	SiftParLeader *leader;
	SiftParMember phase;
} ParPool;

struct SiftF2ScopePar
{
	Relation	heap;
	SiftScopeStorage storage;
	Snapshot	snap;
	const SiftScopePairMap *pm;
	ParPart    *parts;
	uint32		nparts;
	int			nworkers;
	uint64		handoff_bytes;
	ParPool    *pool;
};

#define PARTS_OF(sh)	((ParPart *) ((char *) (sh) + MAXALIGN(sizeof(ParShared))))
#define AT(sh, off)		((void *) ((char *) (sh) + (off)))

SiftF2ScopePar *
sift_f2s_par_begin(const SiftScopeStorage *storage, Relation heap, const SiftF2ScopeCfg *cfg, const SiftScopePairMap *pm, const SiftF2ScopeParts *p, Snapshot snap)
{
	SiftF2ScopePar *par;
	int			np;
	uint64		ng,
				share;

	if (p->n == 0 || cfg->run == NULL || pm->base != NULL ||
		RelationUsesLocalBuffers(storage->base) || IsInParallelMode() || temp_file_limit == 0)
		return NULL;
	ng = (uint64) p->s[p->n - 1].base + p->s[p->n - 1].ng;
	/* a span reaches every key of a scope its key order does not cluster, so a participant may keep the state of all of them */
	share = Max((uint64) sift_limit(scope_build_mem_min, SIFT_SCOPE_BUILD_MEM_MIN),
				(uint64) BUILDER_PART * pm->nkeys * sift_scope_build_key_bytes(cfg->shape, cfg->time_leaf >= 0));
	np = Min((int) Min((uint64) cfg->run->workers + 1, ng), (int) Min(sift_f2s_build_mem(cfg) / share, INT_MAX));
	if (np < 2)
		return NULL;
	par = palloc0(sizeof(*par));
	*par = (SiftF2ScopePar) {.heap = heap,.storage = *storage,.snap = snap,.pm = pm,.nparts = p->n,.nworkers = np - 1,.handoff_bytes = sift_f2s_obj_limit()};
	par->parts = palloc(sizeof(ParPart) * p->n);
	for (int i = 0; i < p->n; i++)
		par->parts[i] = (ParPart) {p->s[i].d, p->s[i].part_id, p->s[i].base, p->s[i].ng};
	return par;
}

/* The pairs of the leader, read where it laid them out */
static SiftScopePairMap
pm_view(ParShared *sh)
{
	return (SiftScopePairMap) {.nmembers = sh->pm_nmembers,.npairs = sh->pm_npairs,.nkeys = sh->pm_nkeys,.member_ids = sh->pm_probed ? NULL : AT(sh, sh->members_off),
	.offsets = sh->pm_probed ? NULL : AT(sh, sh->offsets_off),.key_ordinals = sh->pm_probed ? NULL : AT(sh, sh->ords_off),.scope_keys = AT(sh, sh->keys_off),.from_btree = sh->pm_from_btree};
}

static void
map_sink(void *arg, const SiftScopeMapMeasure *m, uint64 count)
{
	sift_handoff_write(arg, m, sizeof(*m));
	sift_handoff_write(arg, &count, sizeof(count));
}

typedef struct ParScan
{
	MemoryContext cx;
	Relation	rel;
	Relation	heap;
	SiftF2Store *store;
	const SiftF2ScopeCfg *cfg;
	Snapshot	snap;
	SiftScopePairMap *pm;
	const SiftScopeDimPlan *dim_plan;
	const ParPart *part;
	SiftF2ScopeParts *p;
} ParScan;

/* Claims advance in manifest order. Keep the directory and dictionaries across spans of one part only. */
static void
scan_part(ParScan *scan, const ParPart *part, int excl_leaf)
{
	MemoryContext old;

	MemoryContextReset(scan->cx);
	old = MemoryContextSwitchTo(scan->cx);
	scan->part = part;
	scan->p = sift_f2s_parts_new(scan->rel, scan->store, scan->heap, scan->cfg, scan->snap, scan->pm, 1);
	scan->p->excl_leaf = excl_leaf;
	scan->p->dim_plan = scan->dim_plan;
	sift_f2s_parts_add(scan->p, &part->d, part->part_id, part->base, part->ng);
	MemoryContextSwitchTo(old);
}

static void
count_maps(ParScan *scan, ParShared *sh, SiftHandoffWriter *w, SiftMemTracker *mem)
{
	for (;;)
	{
		const uint64 i = pg_atomic_fetch_add_u64(&sh->next, 1);

		if (i >= sh->nparts)
			break;
		scan_part(scan, &PARTS_OF(sh)[i], sh->excl_leaf);
		MemoryContext old = MemoryContextSwitchTo(scan->cx);

#ifdef SIFT_TESTING
		elog(DEBUG2, "scope span discover %d " UINT64_FORMAT, MyProcPid, scan->part->d.part_gen);
#endif
		sift_f2s_maps_count(scan->p, scan->p->s, map_sink, w);
		MemoryContextSwitchTo(old);
		(void) sift_mem_used(mem);
	}
}

static SiftBuildSpan
claim(ParScan *scan, ParShared *sh, uint64 remaining, uint64 budget)
{
	uint64		next = pg_atomic_read_u64(&sh->next);
	const ParPart *part = scan->part != NULL ? scan->part : PARTS_OF(sh);

	for (;;)
	{
		while (next >= (uint64) part->base + part->ng)
		{
			part++;
			Assert(part < PARTS_OF(sh) + sh->nparts);
		}
		if (scan->part != part)
			scan_part(scan, part, sh->excl_leaf);
		const uint32 first = next - part->base;
		const uint32 limit = first + Min(part->ng - first, remaining);
		const SiftGranuleDesc *dir = sift_f2s_slot_gdir(scan->p, scan->p->s);
		const uint64 end = (uint64) part->base + sift_build_span_end(dir, first, limit, budget);

		if (pg_atomic_compare_exchange_u64(&sh->next, &next, end))
			return (SiftBuildSpan) {next, end};
	}
}

/* The accumulators of a participant's builder take half of what its share leaves after what the participant holds: its pools, its entity months and its blocks the rest */
static void
build_budget(SiftScopeBuildSpec *spec, SiftMemTracker *mem)
{
	const Size	held = sift_mem_used(mem);

	spec->mem_budget = (mem->budget - Min(held, mem->budget / 2)) / BUILDER_PART;
	spec->pool_limit = sift_scope_inline_pool_cap(Max(spec->mem_budget / 8, (uint64) BLCKSZ));
}

static void
build_claimed(ParScan *scan, ParShared *sh, SiftHandoffWriter *w, SiftMemTracker *mem, int who)
{
	SiftScopeBuildSpec spec = sh->spec;
	SiftScopeMapMeasures maps = sh->maps;
	SiftScopeListMeasures lists = sh->lists;
	SiftScopeWrite out = {.append = sift_handoff_write,.arg = w};
	const ParPart *parts = PARTS_OF(sh);
	SiftScopeBuild *volatile b = NULL;
	MemoryContext cx = CurrentMemoryContext;
	const ParPart *last = &parts[sh->nparts - 1];
	const uint64 total = (uint64) last->base + last->ng;
	const SiftBuildSpan quota = sift_build_span(total, who, sh->nparticipants);

	build_budget(&spec, mem);
	spec.map_meas = &maps;
	spec.list_meas = &lists;
	spec.output = &out;
	spec.em_dropped = &sh->em_dropped;
	PG_TRY();
	{
		b = sift_scope_build_begin(&spec, scan->pm);
		sift_f2s_dims_seed(b, scan->dim_plan);
		for (uint32 i = 0; i < sh->nparts; i++)
			(void) sift_scope_build_add_part(b, parts[i].d.part_gen, parts[i].ng);

		const uint64 limit = quota.end - quota.first;
		uint64		done = 0;

		while (done < limit)
		{
			const SiftBuildSpan span = claim(scan, sh, limit - done, spec.mem_budget);
			const SiftScopeGranSource src = sift_f2s_source(scan->p);

			scan->p->claim_end = span.end - scan->part->base;
			scan->p->batch_mem = mem;
#ifdef SIFT_TESTING
			elog(DEBUG2, "scope span claim %d " UINT64_FORMAT " %u %u", MyProcPid, scan->part->d.part_gen, (uint32) (span.first - scan->part->base), scan->p->claim_end);
#endif
			for (uint64 g = span.first; g < span.end; g++)
			{
				sift_scope_build_on_granule(b, &src, (uint32) g);
				sift_f2s_granule_done(scan->p, scan->p->s, (uint32) g - scan->part->base);
				(void) sift_mem_used(mem);
				if (done == 0 && g == span.first)
					SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_LOOKUP);
			}
			done += span.end - span.first;
		}
		MemoryContextReset(scan->cx);
		sift_scope_build_end(b, NULL, NULL);
		(void) sift_mem_used(mem);
#ifdef SIFT_TESTING
		elog(DEBUG1, "sift scope build: participant granules = " UINT64_FORMAT ", directory loads = " UINT64_FORMAT ", peak bytes = %zu, budget = %zu",
			 done, sift_test_granule_dir_loads, mem->peak_bytes, mem->budget);
#endif
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_scope_build_abort(b);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
}

static void
file_name(char *name, int mode, int who)
{
	snprintf(name, MAXPGPATH, "%s.%d", mode == MODE_MAPS ? "maps" : "scope", who);
}

typedef struct ParMergeReaders ParMergeReaders;
static void close_merge_readers(ParMergeReaders *mr);

typedef struct ParWorkerCleanup
{
	MemoryContext parent;
	MemoryContext cx;
	SiftHandoffWriter *out;
	ParMergeReaders *mr;
} ParWorkerCleanup;

static ParWorkerCleanup *par_worker_active = NULL;
static bool par_worker_exit_reg = false;

static void
par_worker_exit_cb(int code, Datum arg)
{
	ParWorkerCleanup *wc = par_worker_active;

	(void) code;
	(void) arg;
	if (wc == NULL)
		return;
	par_worker_active = NULL;
	ConditionVariableCancelSleep();
	if (wc->mr != NULL)
	{
		ParMergeReaders *mr = wc->mr;

		wc->mr = NULL;
		close_merge_readers(mr);
	}
	if (wc->out != NULL)
		sift_buffile_close(&wc->out->file);
	wc->out = NULL;
	if (wc->cx != NULL)
	{
		MemoryContext cx = wc->cx;

		wc->cx = NULL;
		if (wc->parent != NULL)
			MemoryContextSwitchTo(wc->parent);
		MemoryContextDelete(cx);
	}
}

static void
participant_end(ParWorkerCleanup *wc)
{
	if (wc != NULL)
	{
		wc->out = NULL;
		wc->cx = NULL;
	}
}

static char *
handoff_slot(ParShared *sh, int who)
{
	return (char *) AT(sh, sh->handoff_off) + sh->handoff_slot * who;
}

static void
handoff_open(ParShared *sh, int who, int mode, SiftHandoffLen len, SiftHandoffReader *r, char *name)
{
	file_name(name, mode, who);
	sift_handoff_reader_open(r, handoff_slot(sh, who), len, &sh->fileset, name);
}

/* One participant (who: 0 the leader, the workers after it): its claims counted or summarized into its slot of the handoff */
static void
participate(const SiftScopeStorage *storage, Relation heap, Snapshot snap, ParShared *sh, SiftHandoffLen *out_len, int who, ParWorkerCleanup *wc)
{
	MemoryContext old = CurrentMemoryContext;
	MemoryContext cx = sift_mem_allocset_create(old, "sift scope parallel build");
	SiftF2Store *store;
	SiftScopePairMap pm;
	SiftF2ScopeCfg cfg;
	char		name[MAXPGPATH];
	SiftScopeDimPlan dim_plan = {0};

	if (wc != NULL)
	{
		wc->parent = old;
		wc->cx = cx;
	}
	MemoryContextSwitchTo(cx);
	SiftHandoffWriter *const out = palloc0_object(SiftHandoffWriter);
	SiftMemTracker *const mem = palloc0_object(SiftMemTracker);

	sift_mem_init_sub(mem, "scope_par_build", cx, false, sh->spec.mem_budget);
#ifdef SIFT_TESTING
	const BufferUsage start = pgBufferUsage;
	const uint64 wal = pgWalUsage.wal_bytes;

	sift_test_granule_dir_loads = 0;
#endif
	store = sift_f2_store_open(storage->base);
	pm = pm_view(sh);

	sift_f2s_storage_cfg(storage, store, sh->ord, &cfg);
	if (sh->mode == MODE_BUILD)
	{
		Relation owner = sift_scope_am_owner(storage);

		cfg.mem = sift_f2s_mem_open(heap, owner, store, &cfg, false);
		if (sh->pm_probed)
		{
			pm.probe = sift_f2s_open_pair_probe(heap, owner, &cfg, snap);
			pm.probe->nsingle = sh->pm_nsingle;
			pm.probe->repeat = sh->pm_repeat;
			pm.probe->has_multi = sh->pm_has_multi;
			pm.probe->first_multi = sh->pm_first_multi;
		}
		SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);
		cfg.report_progress = sh->report_progress;
		cfg.nrings = sh->nrings;
		memcpy(cfg.ring_leaf, sh->ring_leaf, sizeof(cfg.ring_leaf));
		memcpy(cfg.ring_unit, sh->ring_unit, sizeof(cfg.ring_unit));
		SIFT_INVARIANT(sift_f2s_bind_maps(&cfg, store, &sh->maps), "scope parallel build: the map measures of the leader do not bind");
		SIFT_INVARIANT(sift_f2s_bind_lists(&cfg, store, &sh->lists), "scope parallel build: the list measures of the leader do not bind");
		cfg.shape.ndims = sh->spec.shape.ndims;
		cfg.shape.nrollups = sh->spec.shape.nrollups;
		cfg.shape.dim_bins = sh->spec.shape.dim_bins;
		memcpy(cfg.shape.rollup, sh->spec.shape.rollup, sizeof(cfg.shape.rollup));
		for (uint16 d = 0; d < cfg.shape.ndims; d++)
		{
			cfg.dim_desc[d] = sh->spec.dim_desc[d];
			cfg.dim_leaf[d] = sh->spec.dim_desc[d].leaf;
		}
		if (sh->dict_n > 0)
		{
			const uint32 *lens = AT(sh, sh->dict_lens_off);
			char	   *data = AT(sh, sh->dict_data_off);
			Size		off = 0;

			dim_plan.ndict = sh->dict_n;
			dim_plan.dict_str = palloc(sh->dict_n * sizeof(char *));
			dim_plan.dict_len = palloc(sh->dict_n * sizeof(uint32));
			for (uint32 k = 0; k < sh->dict_n; k++)
			{
				dim_plan.dict_len[k] = lens[k];
				dim_plan.dict_str[k] = data + off;
				off += lens[k];
			}
		}
	}
	ParScan		scan = {.cx = sift_mem_allocset_create(cx, "sift scope scan part"),.rel = storage->base,.heap = heap,
		.store = store,.cfg = &cfg,.snap = snap,.pm = &pm,.dim_plan = &dim_plan};

	file_name(name, sh->mode, who);
	sift_handoff_writer_init(out, handoff_slot(sh, who), sh->handoff_slot, &sh->fileset, name, cx);
	if (wc != NULL)
		wc->out = out;
	PG_TRY();
	{
		if (sh->mode == MODE_MAPS)
			count_maps(&scan, sh, out, mem);
		else
			build_claimed(&scan, sh, out, mem, who);
		out_len[who] = sift_handoff_finish(out);
#ifdef SIFT_TESTING
		elog(DEBUG2, "scope span usage %d %s %zu %zu " INT64_FORMAT " " INT64_FORMAT " " INT64_FORMAT " " INT64_FORMAT " " INT64_FORMAT " " INT64_FORMAT " " UINT64_FORMAT,
			 MyProcPid, sh->mode == MODE_MAPS ? "maps" : "fold", mem->peak_bytes, mem->budget,
			 pgBufferUsage.shared_blks_hit - start.shared_blks_hit, pgBufferUsage.shared_blks_read - start.shared_blks_read,
			 pgBufferUsage.shared_blks_dirtied - start.shared_blks_dirtied, pgBufferUsage.shared_blks_written - start.shared_blks_written,
			 pgBufferUsage.temp_blks_read - start.temp_blks_read, pgBufferUsage.temp_blks_written - start.temp_blks_written,
			 pgWalUsage.wal_bytes - wal);
#endif
		participant_end(wc);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(old);

		participant_end(wc);
		sift_buffile_close_unwind(&out->file);
		sift_mem_end(mem);
		MemoryContextDelete(cx);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	sift_mem_end(mem);
	if (pm.probe != NULL)
		pm.probe->close(pm.probe->arg);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

static uint32
par_barrier_event(void)
{
	static uint32 ev = 0;
	uint32		e = __atomic_load_n(&ev, __ATOMIC_RELAXED);

	if (e == 0)
	{
		e = WaitEventExtensionNew("SiftScopeParBarrier");
		__atomic_store_n(&ev, e, __ATOMIC_RELAXED);
	}
	return e;
}

struct ParMergeReaders
{
	int			np;
	SiftHandoffReader *readers;
	SiftScopeMeta *metas;
	SiftScopeMergeSrc *src;
	SiftScopePartMapEntry *parts;
};

static void
open_merge_readers(ParShared *sh, const SiftHandoffLen *out_len, int np, ParMergeReaders *mr)
{
	const ParPart *pp = PARTS_OF(sh);

	mr->np = np;
	mr->readers = palloc0(sizeof(SiftHandoffReader) * np);
	mr->metas = palloc0(sizeof(SiftScopeMeta) * np);
	mr->src = palloc0(sizeof(SiftScopeMergeSrc) * np);
	mr->parts = palloc(sizeof(SiftScopePartMapEntry) * Max(sh->nparts, 1));
	for (uint32 i = 0; i < sh->nparts; i++)
		mr->parts[i] = (SiftScopePartMapEntry) {pp[i].d.part_gen, pp[i].base, pp[i].ng};
	for (int who = 0; who < np; who++)
	{
		char		name[MAXPGPATH];
		SiftScopeSection sec;

		handoff_open(sh, who, MODE_BUILD, out_len[who], &mr->readers[who], name);
		sec = (SiftScopeSection) {.len = out_len[who].raw_len,.read = sift_handoff_read,.arg = &mr->readers[who]};
		SIFT_INVARIANT(sift_scope_meta_open_range(&mr->metas[who], &sec, 0),
					   "scope parallel build: the object of participant %d does not open", who);
		mr->src[who] = (SiftScopeMergeSrc) {&mr->metas[who], 0};
	}
}

static void
close_merge_readers(ParMergeReaders *mr)
{
	if (mr->readers == NULL)
		return;
	for (int who = 0; who < mr->np; who++)
	{
		if (mr->metas != NULL && mr->metas[who].len > 0)
			sift_scope_meta_close(&mr->metas[who]);
		sift_handoff_reader_close(&mr->readers[who]);
	}
	if (mr->parts != NULL)
		pfree(mr->parts);
	if (mr->src != NULL)
		pfree(mr->src);
	if (mr->metas != NULL)
		pfree(mr->metas);
	pfree(mr->readers);
	memset(mr, 0, sizeof(*mr));
}

static void
merge_worker_phase2(ParShared *sh, const SiftHandoffLen *out_len, ParWorkerCleanup *wc)
{
	MemoryContext old = CurrentMemoryContext;
	MemoryContext mcx = sift_mem_allocset_create(old, "sift scope parallel merge worker");
	SiftScopePairMap pm = pm_view(sh);
	ParMergeReaders mr = {0};
	SiftScopeMergeJob job;

	wc->parent = old;
	wc->cx = mcx;
	wc->mr = &mr;
	MemoryContextSwitchTo(mcx);
	PG_TRY();
	{
		open_merge_readers(sh, out_len, sh->nparticipants, &mr);
		job = (SiftScopeMergeJob) {
			.spec = &sh->spec,.pm = &pm,.parts = mr.parts,.nparts = sh->nparts,
			.src = mr.src,.nsrc = (uint32) sh->nparticipants
		};
		sift_scope_par_merge_worker(&job, &sh->merge_plan, &sh->fileset, "mshard");
	}
	PG_FINALLY();
	{
		wc->mr = NULL;
		close_merge_readers(&mr);
		wc->cx = NULL;
		MemoryContextSwitchTo(old);
		MemoryContextDelete(mcx);
	}
	PG_END_TRY();
}

PGDLLEXPORT void sift_f2_scope_par_worker(dsm_segment *seg, shm_toc *toc);

void
sift_f2_scope_par_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	ParShared  *sh;
	ParWorkerCleanup wc = {0};
	SiftParMember phase = {0};

	sift_par_worker_begin(&w, toc);
	sh = w.shared;
	SharedFileSetAttach(&sh->fileset, seg);
	if (!par_worker_exit_reg)
	{
		sift_shm_register_before_exit(par_worker_exit_cb, 0);
		par_worker_exit_reg = true;
	}
	par_worker_active = &wc;
	PG_TRY();
	{
		sift_par_barrier_join(&phase, &sh->phase, NULL);
		Relation	base = sh->base_oid == RelationGetRelid(w.index) ? w.index :
			sh->base_oid == RelationGetRelid(w.heap) ? w.heap : index_open(sh->base_oid, AccessShareLock);
		const SiftScopeStorage storage = {base, w.index};

		const uint32 event = par_barrier_event();
		bool		ready = true;

		if (sh->mode == MODE_MAPS)
		{
			participate(&storage, w.heap, w.snapshot, sh, w.parts, ParallelWorkerNumber + 1, &wc);
			ready = sift_par_barrier_arrive(&phase, event) && sift_par_barrier_arrive(&phase, event);
		}
		else
			ready = sift_par_barrier_arrive(&phase, event);
		if (ready)
			participate(&storage, w.heap, w.snapshot, sh, w.parts, ParallelWorkerNumber + 1, &wc);
		if (base != w.index && base != w.heap)
			index_close(base, AccessShareLock);
		if (ready && sift_par_barrier_arrive(&phase, event) && sift_par_barrier_arrive(&phase, event))
		{
			sift_par_barrier_finish(&phase);
			if (sh->merge_active)
				merge_worker_phase2(sh, w.parts, &wc);
		}
	}
	PG_FINALLY();
	{
		par_worker_active = NULL;
		ConditionVariableCancelSleep();
		sift_par_barrier_leave(&phase);
	}
	PG_END_TRY();
	sift_par_worker_end(&w);
}

/* The shared memory of a launch: the header, the parts and the pairs */
static Size
layout(const SiftF2ScopePar *par, ParShared *sh)
{
	Size		at = add_size(MAXALIGN(sizeof(ParShared)), MAXALIGN(mul_size(sizeof(ParPart), par->nparts)));

	sh->keys_off = at;
	at = add_size(at, MAXALIGN(mul_size(sizeof(int64), par->pm->nkeys)));
	if (par->pm->probe == NULL)
	{
		sh->members_off = at;
		at = add_size(at, MAXALIGN(mul_size(sizeof(int64), par->pm->nmembers)));
		sh->offsets_off = at;
		at = add_size(at, MAXALIGN(mul_size(sizeof(uint64), (Size) par->pm->nmembers + 1)));
		sh->ords_off = at;
		at = add_size(at, MAXALIGN(mul_size(sizeof(uint32), par->pm->npairs)));
	}
	sh->dict_lens_off = at;
	at = add_size(at, MAXALIGN(sizeof(uint32) * SIFT_F2S_DIM_DICT_BUDGET));
	sh->dict_data_off = at;
	at = add_size(at, MAXALIGN(SIFT_F2S_DIM_DICT_BUDGET * SIFT_F2S_DIM_STR_MAX));
	sh->handoff_off = at;
	sh->handoff_slot = TYPEALIGN_DOWN(MAXIMUM_ALIGNOF, par->handoff_bytes / (par->nworkers + 1));
	return add_size(at, mul_size(sh->handoff_slot, par->nworkers + 1));
}

static void
fill(const SiftF2ScopePar *par, ParShared *sh, const ParShared *hdr)
{
	const SiftScopePairMap *pm = par->pm;

	*sh = *hdr;
	sh->nparts = par->nparts;
	sh->pm_nkeys = pm->nkeys;
	sh->pm_nmembers = pm->nmembers;
	sh->pm_npairs = pm->npairs;
	sh->pm_from_btree = pm->from_btree;
	pg_atomic_init_u64(&sh->next, 0);
	sh->em_dropped = 0;
	sh->nparticipants = 0;
	sh->merge_active = false;
	sift_par_barrier_init(&sh->phase);
	memcpy(PARTS_OF(sh), par->parts, sizeof(ParPart) * par->nparts);
	memcpy(AT(sh, sh->keys_off), pm->scope_keys, sizeof(int64) * pm->nkeys);
	sh->pm_probed = pm->probe != NULL;
	if (sh->pm_probed)
	{
		sh->pm_nsingle = pm->probe->nsingle;
		sh->pm_repeat = pm->probe->repeat;
		sh->pm_has_multi = pm->probe->has_multi;
		sh->pm_first_multi = pm->probe->first_multi;
	}
	else
	{
		memcpy(AT(sh, sh->members_off), pm->member_ids, sizeof(int64) * pm->nmembers);
		memcpy(AT(sh, sh->offsets_off), pm->offsets, sizeof(uint64) * ((Size) pm->nmembers + 1));
		memcpy(AT(sh, sh->ords_off), pm->key_ordinals, sizeof(uint32) * pm->npairs);
	}
}

static void
pool_detach(dsm_segment *seg, Datum arg)
{
	ParPool    *pool = (ParPool *) DatumGetPointer(arg);

	sift_par_barrier_leave(&pool->phase);
	sift_maint_aux_workers(-pool->leader->aux_workers);
	pfree(pool->leader);
	pfree(pool);
}

static bool
launch(SiftF2ScopePar *par, const ParShared *hdr)
{
	MemoryContext old = MemoryContextSwitchTo(TopTransactionContext);
	SiftParLeader *ldr = sift_par_enter(false);
	ParShared	header = *hdr;
	const Size	size = layout(par, &header);
	ParShared  *sh;
	ParPool    *pool;

	MemoryContextSwitchTo(old);
	ldr->snapshot = RegisterSnapshot(par->snap);
	if (!sift_par_setup(ldr, "sift_f2_scope_par_worker", par->nworkers, size, sizeof(SiftHandoffLen) * (par->nworkers + 1), ldr->snapshot))
	{
		pfree(ldr);
		return false;
	}
	sh = ldr->shared;
	fill(par, sh, &header);
	memset(ldr->parts, 0, sizeof(SiftHandoffLen) * (par->nworkers + 1));
	SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);
	pool = MemoryContextAllocZero(TopTransactionContext, sizeof(ParPool));
	pool->leader = ldr;
	on_dsm_detach(ldr->pcxt->seg, pool_detach, PointerGetDatum(pool));
	sift_par_barrier_join(&pool->phase, &sh->phase, ldr->pcxt);
	if (!sift_par_launch(ldr, par->storage.base == par->storage.summaries ? "sift_col scope" : "sift_scope",
						 par->storage.summaries, par->nworkers, &pool->phase))
		return false;
	par->pool = pool;
	sh->nparticipants = ldr->pcxt->nworkers_launched + 1;
	sift_par_barrier_await(&par->pool->phase, sh->nparticipants, par_barrier_event());
	return true;
}

static void
pool_end(SiftF2ScopePar *par)
{
	ParPool    *pool = par->pool;
	SiftParLeader *ldr = pool->leader;

	cancel_on_dsm_detach(ldr->pcxt->seg, pool_detach, PointerGetDatum(pool));
	sift_par_barrier_leave(&pool->phase);
	sift_par_end(ldr);
	pfree(ldr);
	pfree(pool);
	par->pool = NULL;
}

static ParShared
header(const SiftF2ScopePar *par, const SiftF2ScopeCfg *cfg, int mode)
{
	return (ParShared) {
		.common = {RelationGetRelid(par->heap), RelationGetRelid(par->storage.summaries), cfg->run->concurrent},
		.base_oid = RelationGetRelid(par->storage.base),.mode = mode,.ord = cfg->ord,.excl_leaf = -1,.report_progress = cfg->report_progress
	};
}

static void
collect_maps(Tuplesortstate *sort, ParShared *sh, const SiftHandoffLen *out_len)
{
	for (int who = 0; who < sh->nparticipants; who++)
	{
		char		name[MAXPGPATH];
		SiftHandoffReader r;
		SiftScopeMapMeasure m;
		uint64		count;

		handoff_open(sh, who, MODE_MAPS, out_len[who], &r, name);
		PG_TRY();
		{
			for (uint64 off = 0; off < out_len[who].raw_len; off += sizeof(m) + sizeof(count))
			{
				sift_handoff_read(&r, off, sizeof(m), &m);
				sift_handoff_read(&r, off + sizeof(m), sizeof(count), &count);
				sift_f2s_maps_sort_put(sort, &m, count);
			}
		}
		PG_FINALLY();
		{
			sift_handoff_reader_close(&r);
		}
		PG_END_TRY();
	}
}

bool
sift_f2s_par_maps(SiftF2ScopePar *par, const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	ParShared	hdr = header(par, cfg, MODE_MAPS);

	hdr.spec.mem_budget = sift_f2s_build_mem(cfg) / (par->nworkers + 1);
	if (!launch(par, &hdr))
	{
		par->nworkers = 0;
		return false;
	}
	PG_TRY();
	{
		Tuplesortstate *sort = sift_f2s_maps_sort();
		SiftParLeader *ldr = par->pool->leader;

		participate(&par->storage, par->heap, par->snap, ldr->shared, ldr->parts, 0, NULL);
		sift_par_barrier_lead(&par->pool->phase, par_barrier_event());
		collect_maps(sort, ldr->shared, ldr->parts);
		sift_f2s_maps_pick(sort, store, cfg, maps);
	}
	PG_CATCH();
	{
		pool_end(par);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return true;
}

typedef struct BuildOut
{
	SiftF2ScopePar *par;
	const SiftScopeBuildSpec *spec;
	StringInfo	out;
} BuildOut;

static void
flat_write_cb(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo((StringInfo) arg, bytes, (int) n);
}

static void
collect_objects(const BuildOut *bo, SiftParLeader *ldr, SiftParMember *phase, ParShared *sh, const SiftHandoffLen *out_len, int np)
{
	uint32		ev = par_barrier_event();
	MemoryContext mcx;
	MemoryContext old;
	ParMergeReaders mr = {0};
	SiftScopeBuildSpec lspec;
	SiftScopeWrite flat_wr;
	SiftScopeMergeJob job;
	uint64		peak = 0;

	sift_par_barrier_lead(phase, ev);

	mcx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope parallel merge");
	old = MemoryContextSwitchTo(mcx);
	PG_TRY();
	{
		open_merge_readers(sh, out_len, np, &mr);

		lspec = *bo->spec;
		if (lspec.output == NULL && bo->out != NULL)
		{
			flat_wr = (SiftScopeWrite) {.append = flat_write_cb,.arg = bo->out,.len = (uint64) bo->out->len};
			lspec.output = &flat_wr;
		}
		job = (SiftScopeMergeJob) {
			.spec = &lspec,.pm = bo->par->pm,.parts = mr.parts,.nparts = bo->par->nparts,
			.src = mr.src,.nsrc = (uint32) np,.peak_bytes = &peak
		};

		sh->merge_active = sift_scope_par_merge_plan(&job, np, &sh->merge_plan);
		sift_par_barrier_lead(phase, ev);
		sift_par_barrier_finish(phase);

		if (sh->merge_active)
		{
			sift_scope_par_merge_worker(&job, &sh->merge_plan, &sh->fileset, "mshard");
			MemoryContextSwitchTo(old);
			sift_par_wait(ldr);
			MemoryContextSwitchTo(mcx);
			sift_scope_par_merge_finish(&job, &sh->merge_plan, &sh->fileset, "mshard");
		}
		else
		{
			MemoryContextSwitchTo(old);
			sift_par_wait(ldr);
			MemoryContextSwitchTo(mcx);
			sift_scope_merge(&job, lspec.output == NULL ? bo->out : NULL);
		}
		peak = Max(peak, (uint64) MemoryContextMemAllocated(mcx, true));
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(old);

		close_merge_readers(&mr);
		MemoryContextDelete(mcx);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	close_merge_readers(&mr);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(mcx);
	sift_f2_scope_refreshes.merge_peak_bytes = (int64) peak;
}

static void
fill_build(ParShared *sh, const SiftF2ScopeCfg *cfg, int excl_leaf, const SiftScopeBuildSpec *spec, const SiftScopeDimPlan *dim_plan)
{
	sh->nrings = cfg->nrings;
	memcpy(sh->ring_leaf, cfg->ring_leaf, sizeof(sh->ring_leaf));
	memcpy(sh->ring_unit, cfg->ring_unit, sizeof(sh->ring_unit));
	sh->excl_leaf = excl_leaf;
	if (cfg->map_meas != NULL)
		sh->maps = *cfg->map_meas;
	if (cfg->list_meas != NULL)
		sh->lists = *cfg->list_meas;
	sh->spec = *spec;
	sh->spec.map_meas = NULL;
	sh->spec.list_meas = NULL;
	sh->spec.output = sh->spec.scratch = NULL;
	sh->spec.em_dropped = NULL;
	sh->spec.end_peak_bytes = NULL;
	sh->spec.mem_budget = spec->mem_budget / sh->nparticipants;
	sh->spec.pool_limit = sift_scope_inline_pool_cap(Max(sh->spec.mem_budget / 8, (uint64) BLCKSZ));
	if (dim_plan != NULL)
	{
		uint32	   *lens = AT(sh, sh->dict_lens_off);
		char	   *data = AT(sh, sh->dict_data_off);

		sh->dict_n = dim_plan->ndict;
		Assert(sh->dict_n <= SIFT_F2S_DIM_DICT_BUDGET);
		for (uint32 k = 0; k < sh->dict_n; k++)
		{
			lens[k] = dim_plan->dict_len[k];
			memcpy(data, dim_plan->dict_str[k], lens[k]);
			data += lens[k];
		}
	}
	pg_atomic_write_u64(&sh->next, 0);
	sh->mode = MODE_BUILD;
}

bool
sift_f2s_par_build(SiftF2ScopePar *par, const SiftF2ScopeCfg *cfg, int excl_leaf, const SiftScopeBuildSpec *spec, const SiftScopeDimPlan *dim_plan, StringInfo out)
{
	ParShared	hdr = header(par, cfg, MODE_BUILD);
	BuildOut	bo = {par, spec, out};

	if (par->nworkers == 0 || (par->pool == NULL && !launch(par, &hdr)))
		return false;
	PG_TRY();
	{
		ParPool    *pool = par->pool;
		SiftParLeader *ldr = pool->leader;
		ParShared  *sh = ldr->shared;

		fill_build(sh, cfg, excl_leaf, spec, dim_plan);
		sift_par_barrier_lead(&pool->phase, par_barrier_event());
		participate(&par->storage, par->heap, par->snap, sh, ldr->parts, 0, NULL);
		collect_objects(&bo, ldr, &pool->phase, sh, ldr->parts, sh->nparticipants);
		sift_f2_scope_refreshes.par_workers = sh->nparticipants - 1;
	}
	PG_FINALLY();
	{
		pool_end(par);
	}
	PG_END_TRY();
	sift_f2_scope_refreshes.par_built++;
	return true;
}
