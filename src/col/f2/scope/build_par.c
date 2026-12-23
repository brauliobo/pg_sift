/*
 * col/f2/scope/build_par.c - the summary of a scope built by the participants of a parallel index build (max_parallel_maintenance_workers).
 *
 * Participants split the granules into disjoint spans (evicting and merging runs under budget; key-sharding only when runs are disallowed). The leader merges their objects.
 * Map discovery counts whole parts so that part-wide dictionaries contribute once. Both phases split the serial build's memory; handoff uses shared memory and spills to temp files.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/parallel.h"
#include "access/table.h"
#include "commands/progress.h"
#include "executor/instrument.h"
#include "pgstat.h"
#include "core/f2/progress.h"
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
#include "col/f2/scope/probe.h"
#include "col/f2/derived/derived.h"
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
#include "col/f2/scope/list_cube.h"
#include "col/f2/scope/map_meas.h"
#include "core/tempfile.h"

#define MODE_MAPS	1
#define MODE_BUILD	2
#define BUILDER_PART 2			/* a participant's builder takes 1/BUILDER_PART of what its share leaves (build_budget) */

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
	SiftScopeInput input;
	SiftPairRef pairs;
	uint32		dict_n;
	Size		dict_bytes;
	Size		pairs_off;
	Size		dict_lens_off;
	Size		dict_data_off;
	Size		handoff_off;
	uint64		handoff_slot;
	Size		merge_handoff_off;
	uint64		merge_handoff_bytes;
	Size		merge_share;
	pg_atomic_uint64 next_map_part;
	pg_atomic_uint64 granule_visits;
	uint8		em_hll[EM_HLL_M];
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
	SiftScopeInput *input;
	int			nworkers;
	uint64		handoff_bytes;
	uint64		merge_handoff_bytes;
	Size		share;
	Size		merge_share;
	ParPool    *pool;
};

#define AT(sh, off)		((void *) ((char *) (sh) + (off)))

static Size layout(const SiftF2ScopePar *par, ParShared *sh);

static uint64 key_budget(SiftScopeShape shape, bool timed, uint32 nkeys) { return (uint64) BUILDER_PART * nkeys * sift_scope_build_key_bytes(shape, timed); }

SiftF2ScopePar *
sift_f2s_par_begin(const SiftScopeStorage *storage, Relation heap, const SiftF2ScopeCfg *cfg, const SiftScopePairMap *pm, SiftScopeInput *input, Snapshot snap, Size sort_bytes)
{
	const Size budget = sift_f2s_build_mem(cfg);
	const Size manifest = storage->build != NULL && storage->build->mem != NULL ? sift_mem_used(storage->build->mem) : 0;
	const Size held = MemoryContextMemAllocated(CurrentMemoryContext, true) + manifest;
	const Size shared_cap = budget / 12;
	const Size fold = budget - budget / 8;
	const Size slice_min = sift_limit(scope_build_mem_min, SIFT_SCOPE_BUILD_MEM_MIN);
	SiftF2ScopePar par = {.heap = heap,.storage = *storage,.snap = snap,.pm = pm,.input = input};
	sift_phase_visit(sift_resource_id(scope_build_merge, f2s_par_begin_visits, count));
	if (input->nparts == 0 || input->granules == 0 || cfg->run == NULL || pm->base != NULL ||
		RelationUsesLocalBuffers(storage->base) || IsInParallelMode() || temp_file_limit == 0)
		return NULL;
	for (int np = Min((uint32) cfg->run->workers + 1, input->granules); np >= 2; np--)
	{
		const uint32 shard_keys = (pm->nkeys + (uint32) np - 1) / (uint32) np;
		const Size	key_min = Max((uint64) 2 * SIFT_SCOPE_SPILL_BLK, key_budget(cfg->shape, cfg->time_leaf >= 0, shard_keys));
		ParShared header = {0};
		SiftF2ScopePar *result;
		Size		shared;
		if (budget / np < slice_min)
			continue;
		par.nworkers = np - 1;
		par.handoff_bytes = 0;
		par.merge_handoff_bytes = 0;
		shared = layout(&par, &header) + MAXALIGN(np * sizeof(SiftHandoffLen));
		if (shared > shared_cap || held + Max(key_min, sort_bytes) > budget / np)
			continue;
		par.handoff_bytes = Min(sift_f2s_obj_limit(), shared_cap - shared);
		shared += par.handoff_bytes;
		par.share = Min(fold / np, Min((budget - shared - held) / np, budget / np - held));
		if (par.share < key_min)
			continue;
		const Size need = add_size(add_size(shared, held), mul_size(key_min, np));
		const Size avail = budget > need ? budget - need : 0;
		par.merge_handoff_bytes = Min(sift_f2s_obj_limit(), Min(budget / 8, avail));
		par.merge_share = Min(fold / np, Min((budget - add_size(shared, par.merge_handoff_bytes) - held) / np, budget / np - held));
		result = palloc_object(SiftF2ScopePar);
		*result = par;
		return result;
	}
	return NULL;
}

static void
map_sink(void *arg, const SiftScopeMapMeasure *m, uint64 count)
{
	sift_handoff_write(arg, m, sizeof(*m));
	sift_handoff_write(arg, &count, sizeof(count));
}

static bool
claim(ParShared *sh, uint32 *part)
{
	if (sift_maint_step_lock_waiter()) return (pg_atomic_write_u64(&sh->next_map_part, sh->input.nparts), false);
	const uint64 next = pg_atomic_fetch_add_u64(&sh->next_map_part, 1);
	if (next >= sh->input.nparts) return false;
	*part = (uint32) next;
	return true;
}

static void
count_maps(SiftScopeCursor *scan, ParShared *sh, SiftHandoffWriter *w, SiftMemTracker *mem)
{
	uint32		i;
	while (claim(sh, &i))
	{
		SiftF2ScopeParts *p = sift_f2s_cursor_part(scan, i);
		MemoryContext old = MemoryContextSwitchTo(scan->cx);
#ifdef SIFT_TESTING
		elog(DEBUG2, "scope span discover %d " UINT64_FORMAT, MyProcPid, p->s->part_gen);
#endif
		sift_f2s_maps_count(p, p->s, map_sink, w);
		MemoryContextSwitchTo(old);
		(void) sift_mem_used(mem);
	}
}

static void
build_budget(SiftScopeBuildSpec *spec, SiftMemTracker *mem)
{
	const Size	held = sift_mem_used(mem) + Max(mem->budget / 4, 2 * SIFT_SCOPE_SPILL_BLK);
	spec->mem_budget = (mem->budget - Min(held, mem->budget / 2)) / BUILDER_PART;
	spec->pool_limit = Min(sift_f2s_obj_limit(), spec->mem_budget / 8);
}

typedef struct ParOutput
{
	SiftHandoffWriter *writer;
	SiftMemTracker *mem;
} ParOutput;

static void
write_object(void *arg, const void *bytes, uint64 len)
{
	ParOutput  *out = arg;
	const uint64 before = out->writer->raw_len;
	sift_phase_visit(sift_resource_id(scope_build_merge, write_object_visits, count));
	sift_handoff_write(out->writer, bytes, len);
	if (before / BLCKSZ != out->writer->raw_len / BLCKSZ)
		(void) sift_mem_used(out->mem);
}

static void
build_claimed(SiftScopeCursor *scan, ParShared *sh, SiftHandoffWriter *w, SiftMemTracker *mem, int who, const SiftScopeDimPlan *dim_plan)
{
	SiftScopeBuildSpec spec = sh->spec;
	SiftScopeMapMeasures maps = sh->maps;
	SiftScopeListMeasures lists = sh->lists;
	ParOutput sink = {w, mem};
	SiftScopeWrite out = {.append = write_object,.arg = &sink};
	SiftScopeBuild *volatile b = NULL;
	MemoryContext cx = CurrentMemoryContext;
	SiftBuildSpan quota = {0, sh->input.granules};
	sift_f2s_cursor_source(scan);
	spec.source = &scan->source;
	build_budget(&spec, mem);
	spec.envelope = mem;
	spec.map_meas = &maps;
	spec.list_meas = &lists;
	spec.output = &out;
	spec.em_dropped = &sh->em_dropped;
	spec.em_hll = sh->em_hll;
	spec.partial = true;
	if (sh->spec.key_shard_n > 1)
		spec.key_shard_id = (uint32) who;
	else
		quota = sift_build_span(sh->input.granules, who, sh->nparticipants);
	PG_TRY();
	{
		spec.no_opt_streams = true;
		b = sift_scope_build_begin(&spec, scan->pm);
		sift_f2s_dims_seed(b, dim_plan);
		sift_f2s_scan(scan, b, sh->excl_leaf, dim_plan, quota.first, quota.end, mem);
		StringInfoData lc_buf = {0};
		sift_f2s_list_cube_attach(scan, b, spec.legacy_f2, sh->excl_leaf, quota.first, quota.end, spec.key_shard_id, spec.key_shard_n, &lc_buf);
#ifdef SIFT_TESTING
		SiftScopeBuildStats stats;
		pg_atomic_fetch_add_u64(&sh->granule_visits, scan->granule_visits);
		sift_scope_build_end(b, NULL, &stats);
		elog(DEBUG1, "sift scope participant=%d pre_evict=" UINT64_FORMAT " runs=" UINT64_FORMAT " spills=" UINT64_FORMAT,
			 who, stats.before_evict, stats.runs, stats.l2_spills);
#else
		sift_scope_build_end(b, NULL, NULL);
#endif
		if (lc_buf.data != NULL) pfree(lc_buf.data);
		(void) sift_mem_used(mem);
#ifdef SIFT_TESTING
		elog(DEBUG1, "id=%d pid=%d sift scope build: participant granules = " UINT64_FORMAT ", directory loads = " UINT64_FORMAT ", peak bytes = %zu, budget = %zu",
			 who, MyProcPid, quota.end - quota.first, sift_test_granule_dir_loads, mem->peak_bytes, mem->budget);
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

static void file_name(char *name, int mode, int who) { snprintf(name, MAXPGPATH, "%s.%d", mode == MODE_MAPS ? "maps" : "scope", who); }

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
	(void) code; (void) arg;
	if (wc == NULL) return;
	par_worker_active = NULL;
	ConditionVariableCancelSleep();
	if (wc->mr != NULL) { ParMergeReaders *mr = wc->mr; wc->mr = NULL; close_merge_readers(mr); }
	if (wc->out != NULL) sift_buffile_close_unwind(&wc->out->file);
	wc->out = NULL;
	if (wc->cx != NULL)
	{
		MemoryContext cx = wc->cx;
		wc->cx = NULL;
		if (wc->parent != NULL) MemoryContextSwitchTo(wc->parent);
		sift_mem_delete_release(cx);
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

static char *handoff_slot(ParShared *sh, int who) { return (char *) AT(sh, sh->handoff_off) + sh->handoff_slot * who; }
static char *merge_handoff_shm(ParShared *sh) { return sh->merge_handoff_bytes > 0 ? (char *) AT(sh, sh->merge_handoff_off) : NULL; }
static Size par_merge_budget(const ParShared *sh, Size fb) { return sh->merge_share > 0 ? sh->merge_share : fb; }

static void
par_merge_set_budget(SiftScopeBuildSpec *spec, Size budget, SiftScopePoolBudget *pb)
{
	spec->mem_budget = budget;
	spec->pool_limit = Min(sift_f2s_obj_limit(), budget / 8);
	spec->pool_budget = pb;
}

static void
handoff_open(ParShared *sh, int who, int mode, SiftHandoffLen len, SiftHandoffReader *r, char *name)
{
	file_name(name, mode, who);
	sift_handoff_reader_open(r, handoff_slot(sh, who), len, &sh->fileset, name);
	if (r->file != NULL)
	{
		const Size	budget = mode == MODE_BUILD ? par_merge_budget(sh, sh->spec.mem_budget) : sh->spec.mem_budget;
		const Size	slots = budget / 4 / sh->nparticipants / r->lz4.blk;

		r->lz4.nslots = Min(r->lz4.nslots, Max(slots, 1));
	}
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
	pm = sift_f2s_pair_attach(&sh->pairs, AT(sh, sh->pairs_off));
	sift_f2s_storage_cfg(storage, store, sh->ord, &cfg);
	if (sh->mode == MODE_BUILD)
	{
		Relation owner = sift_scope_am_owner(storage);
		cfg.mem = sift_f2s_mem_open(heap, owner, store, &cfg, false);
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
			if (sh->dict_lens_off != 0)
				sift_f2s_dim_plan_unpack(sh->dict_n, AT(sh, sh->dict_lens_off), AT(sh, sh->dict_data_off), &dim_plan);
			else
				sift_f2s_dim_plan_read_fs(&sh->fileset.fs, "pdict", sh->dict_n, sh->dict_bytes, &dim_plan);
		}
	}
	SiftScopeCursor scan = {.cx = sift_mem_allocset_create(cx, "sift scope scan part"),.rel = storage->base,.heap = heap,
		.store = store,.cfg = &cfg,.snap = snap,.pm = &pm,.input = &sh->input};
	SiftScopePoolBudget hpb = {.limit = mem->budget, .live_cx = cx};
	file_name(name, sh->mode, who);
	sift_handoff_writer_init(out, handoff_slot(sh, who), sh->handoff_slot, &sh->fileset, name, cx);
	sift_handoff_writer_set_budget(out, &hpb);
	if (wc != NULL) wc->out = out;
	PG_TRY();
	{
		if (sh->mode == MODE_MAPS) { count_maps(&scan, sh, out, mem); sift_f2s_cursor_close(&scan); }
		else build_claimed(&scan, sh, out, mem, who, &dim_plan);
		out_len[who] = sift_handoff_finish(out);
#ifdef SIFT_TESTING
		if (sh->mode == MODE_BUILD)
			elog(DEBUG1, "scope handoff id=%d spill=" UINT64_FORMAT, who, out_len[who].disk_len);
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
};

static void
open_merge_readers(ParShared *sh, const SiftHandoffLen *out_len, int np, ParMergeReaders *mr)
{
	sift_phase_visit(sift_resource_id(scope_build_merge, open_merge_readers_visits, count));
	mr->np = np;
	mr->readers = palloc0(sizeof(SiftHandoffReader) * np);
	mr->metas = palloc0(sizeof(SiftScopeMeta) * np);
	mr->src = palloc0(sizeof(SiftScopeMergeSrc) * np);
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
	if (mr->readers == NULL) return;
	for (int who = 0; who < mr->np; who++)
	{
		if (mr->metas != NULL && mr->metas[who].len > 0) sift_scope_meta_close(&mr->metas[who]);
		sift_handoff_reader_close(&mr->readers[who]);
	}
	if (mr->src != NULL) pfree(mr->src);
	if (mr->metas != NULL) pfree(mr->metas);
	pfree(mr->readers);
	memset(mr, 0, sizeof(*mr));
}

static bool range_done_pgstat = false;

static void
range_done(void)
{
	sift_phase_visit(sift_resource_id(scope_build_merge, range_done_visits, count));
	sift_progress_build_unit();
	if (sift_progress_in_build())
		sift_progress_checkpoint();
	if (range_done_pgstat)
		pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, 1);
}

static void
merge_worker_phase2(ParShared *sh, const SiftHandoffLen *out_len, ParWorkerCleanup *wc)
{
	const Size	merge_budget = par_merge_budget(sh, sh->spec.mem_budget);
	MemoryContext old = CurrentMemoryContext;
	MemoryContext mcx = sift_mem_allocset_exact_create(old, "sift scope parallel merge worker");
	SiftMemTracker mem;
	SiftScopePoolBudget pb = {.limit = merge_budget, .live_cx = mcx};
	SiftScopeBuildSpec wspec = sh->spec;
	SiftScopePairMap pm;
	ParMergeReaders mr = {0};
	SiftScopeMergeJob job;
	sift_mem_init_sub(&mem, "scope_par_merge", mcx, false, merge_budget);
	par_merge_set_budget(&wspec, merge_budget, &pb);
	wc->parent = old;
	wc->cx = mcx;
	wc->mr = &mr;
	MemoryContextSwitchTo(mcx);
	PG_TRY();
	{
		pm = sift_f2s_pair_attach(&sh->pairs, AT(sh, sh->pairs_off));
		open_merge_readers(sh, out_len, sh->nparticipants, &mr);
		range_done_pgstat = sh->merge_plan.report_ranges;
		job = (SiftScopeMergeJob) {
			.spec = &wspec,.pm = &pm,.range_done = range_done,
			.src = mr.src,.nsrc = (uint32) sh->nparticipants
		};
		sift_scope_par_merge_worker(&job, &sh->merge_plan, &sh->fileset, "mshard", merge_handoff_shm(sh));
		(void) sift_mem_used(&mem);
		pm.probe->close(pm.probe->arg);
	}
	PG_FINALLY();
	{
		wc->mr = NULL;
		close_merge_readers(&mr);
		wc->cx = NULL;
		sift_mem_end(&mem);
		MemoryContextSwitchTo(old);
		sift_mem_delete_release(mcx);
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
	Size		at = MAXALIGN(sizeof(ParShared));

	sh->pairs_off = at;
	at = add_size(at, MAXALIGN(sift_f2s_pair_bytes(par->pm)));
	sh->dict_lens_off = sh->dict_n > 0 ? at : 0;
	sh->dict_data_off = at;
	if (sh->dict_n > 0)
	{
		at = add_size(at, MAXALIGN(sizeof(uint32) * sh->dict_n));
		sh->dict_data_off = at;
		at = add_size(at, MAXALIGN(sh->dict_bytes));
	}
	sh->handoff_off = at;
	sh->handoff_slot = TYPEALIGN_DOWN(MAXIMUM_ALIGNOF, par->handoff_bytes / (par->nworkers + 1));
	at = add_size(at, mul_size(sh->handoff_slot, par->nworkers + 1));
	sh->merge_handoff_off = at;
	sh->merge_handoff_bytes = TYPEALIGN_DOWN(MAXIMUM_ALIGNOF, par->merge_handoff_bytes);
	return add_size(at, sh->merge_handoff_bytes);
}

static void
fill(const SiftF2ScopePar *par, ParShared *sh, const ParShared *hdr)
{
	*sh = *hdr;
	sh->input = *par->input;
	sh->merge_share = par->merge_share;
	sh->em_dropped = 0;
	pg_atomic_init_u64(&sh->next_map_part, 0);
	sh->nparticipants = 0;
	sh->merge_active = false;
	sift_par_barrier_init(&sh->phase);
	sh->pairs = sift_f2s_pair_share(par->pm, AT(sh, sh->pairs_off));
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
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope launch layout=%zu lengths=%zu dsm=%zu", size, sizeof(SiftHandoffLen) * (par->nworkers + 1),
		 dsm_segment_map_length(ldr->pcxt->seg));
#endif
	sh = ldr->shared;
	fill(par, sh, &header);
	memset(ldr->parts, 0, sizeof(SiftHandoffLen) * (par->nworkers + 1));
	SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);

#ifdef SIFT_TESTING
	elog(DEBUG1, "scope pair shared: descriptor=%zu payload=%zu layout=%zu", sizeof(sh->pairs), sh->handoff_off - sh->pairs_off,
		 size + sizeof(SiftHandoffLen) * (par->nworkers + 1));
#endif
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

void
sift_f2s_par_end(SiftF2ScopePar *par)
{
	if (par != NULL && par->pool != NULL)
		pool_end(par);
}

static ParShared
header(const SiftF2ScopePar *par, const SiftF2ScopeCfg *cfg, int mode)
{
	const LOCKMODE maint_lock = cfg->run->maintenance ? AccessShareLock : NoLock;

	return (ParShared) {
		.common = {
			.heaprelid = RelationGetRelid(par->heap),
			.indexrelid = RelationGetRelid(par->storage.summaries),
			.isconcurrent = cfg->run->concurrent,
			.heaplock = maint_lock,
			.indexlock = maint_lock
		},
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

	hdr.spec.mem_budget = par->share;
	if (!launch(par, &hdr))
	{
		par->nworkers = 0;
		return false;
	}
	PG_TRY();
	{
		Tuplesortstate *sort;
		SiftParLeader *ldr = par->pool->leader;

		participate(&par->storage, par->heap, par->snap, ldr->shared, ldr->parts, 0, NULL);
		sift_par_barrier_lead(&par->pool->phase, par_barrier_event());
		sort = sift_f2s_maps_sort(cfg);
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
finish_ranges(const SiftScopeMergeJob *job, void *arg)
{
	SiftParLeader *ldr = arg;
	ParShared  *sh = ldr->shared;

	sift_phase_visit(sift_resource_id(scope_build_merge, finish_ranges_visits, count));
	sift_scope_par_merge_worker(job, &sh->merge_plan, &sh->fileset, "mshard", merge_handoff_shm(sh));
	sift_par_wait(ldr);
	sift_progress_build_phase("summaries", sh->merge_plan.active_items);
}

static void
collect_objects(const BuildOut *bo, SiftParLeader *ldr, SiftParMember *phase, ParShared *sh, const SiftHandoffLen *out_len, int np)
{
	uint32		ev = par_barrier_event();
	MemoryContext mcx, old;
	ParMergeReaders mr = {0};
	SiftScopeBuildSpec lspec;
	SiftScopeWrite flat_wr;
	SiftScopeMergeJob job;
	SiftMemTracker mem;
	SiftScopePoolBudget pb;
	uint64		peak = 0;

	sift_phase_visit(sift_resource_id(scope_build_merge, collect_objects_visits, count));
	sift_par_barrier_lead(phase, ev);
	if (sh->report_progress)
		sift_f2_progress_phase(SIFT_F2_PHASE_SCOPE);

	const Size	merge_budget = bo->par->merge_share > 0 ? bo->par->merge_share : bo->par->share;

	mcx = sift_mem_allocset_exact_create(CurrentMemoryContext, "sift scope parallel merge");
	sift_mem_init_sub(&mem, "scope_par_merge", mcx, false, merge_budget);
	pb = (SiftScopePoolBudget) {.limit = merge_budget, .live_cx = mcx};
	old = MemoryContextSwitchTo(mcx);
	PG_TRY();
	{
		open_merge_readers(sh, out_len, np, &mr);

		lspec = *bo->spec;
		par_merge_set_budget(&lspec, merge_budget, &pb);
		if (lspec.output == NULL && bo->out != NULL)
		{
			flat_wr = (SiftScopeWrite) {.append = sift_scope_write_flat,.arg = bo->out,.len = (uint64) bo->out->len};
			lspec.output = &flat_wr;
		}
		job = (SiftScopeMergeJob) {
			.spec = &lspec,.pm = bo->par->pm,
			.src = mr.src,.nsrc = (uint32) np,.peak_bytes = &peak
		};

		sh->merge_active = sift_scope_par_merge_plan(&job, np, &sh->merge_plan);
		if (sh->merge_active)
		{
			if (sh->merge_handoff_bytes > 0)
				sift_scope_par_merge_set_handoff(&sh->merge_plan, sh->merge_handoff_bytes);
			sift_progress_build_phase("spill_merge", sh->merge_plan.active_items);
			range_done_pgstat = false;
			job.range_done = range_done;
		}
		if (sh->report_progress && !bo->par->heap->rd_rel->relispartition)
		{
			sh->merge_plan.report_ranges = true;
			range_done_pgstat = true;
			pgstat_progress_update_multi_param(2, (const int[]) {
				PROGRESS_CREATEIDX_PARTITIONS_TOTAL, PROGRESS_CREATEIDX_PARTITIONS_DONE
			}, (const int64[]) {2 * sh->merge_plan.active_items + 1, 0});
		}
		sift_par_barrier_lead(phase, ev);
		sift_par_barrier_finish(phase);

		if (sh->merge_active)
		{
			job.await_ranges = finish_ranges;
			job.range_arg = ldr;
			sift_scope_par_merge_finish(&job, &sh->merge_plan, &sh->fileset, "mshard", merge_handoff_shm(sh));
		}
		else
		{
			MemoryContextSwitchTo(old);
			sift_par_wait(ldr);
			MemoryContextSwitchTo(mcx);
			sift_progress_build_phase("summaries", job.pm->nkeys);
			sift_scope_merge(&job, lspec.output == NULL ? bo->out : NULL);
		}
		peak = Max(peak, (uint64) sift_mem_used(&mem));
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(old);

		close_merge_readers(&mr);
		sift_mem_end(&mem);
		sift_mem_delete_release(mcx);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	close_merge_readers(&mr);
	sift_mem_end(&mem);
	MemoryContextSwitchTo(old);
	sift_mem_delete_release(mcx);
	sift_f2_scope_refreshes.merge_peak_bytes = (int64) peak;
}

static void
fill_build(ParShared *sh, const SiftF2ScopeCfg *cfg, int excl_leaf, const SiftScopeBuildSpec *spec, const SiftScopeDimPlan *dim_plan, Size share)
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
	sh->spec.source = NULL;
	sh->spec.map_meas = NULL;
	sh->spec.list_meas = NULL;
	sh->spec.output = sh->spec.scratch = NULL;
	sh->spec.em_dropped = NULL;
	sh->spec.end_peak_bytes = NULL;
	sh->spec.envelope = NULL;
	sh->spec.pool_budget = NULL;
	sh->spec.mem_budget = share;
	sh->spec.pool_limit = Min(sift_f2s_obj_limit(), share / 8);
	if (dim_plan != NULL && dim_plan->ndict > 0)
	{
		const Size	dbytes = sift_f2s_dim_plan_bytes(dim_plan);

		if (sh->dict_lens_off != 0 && dim_plan->ndict <= sh->dict_n && dbytes <= sh->dict_bytes)
			sift_f2s_dim_plan_pack(dim_plan, AT(sh, sh->dict_lens_off), AT(sh, sh->dict_data_off));
		else
		{
			sift_f2s_dim_plan_write_fs(&sh->fileset.fs, "pdict", dim_plan);
			sh->dict_lens_off = 0;
		}
		sh->dict_n = dim_plan->ndict;
		sh->dict_bytes = dbytes;
	}
	sh->mode = MODE_BUILD;
	pg_atomic_init_u64(&sh->granule_visits, 0);
}

bool
sift_f2s_par_build(SiftF2ScopePar *par, const SiftF2ScopeCfg *cfg, int excl_leaf, const SiftScopeBuildSpec *spec, const SiftScopeDimPlan *dim_plan, StringInfo out)
{
	ParShared	hdr = header(par, cfg, MODE_BUILD);
	BuildOut	bo = {par, spec, out};
	volatile bool aborted = false;

	if (dim_plan != NULL && dim_plan->ndict > 0) { hdr.dict_n = dim_plan->ndict; hdr.dict_bytes = sift_f2s_dim_plan_bytes(dim_plan); }
	if (par->nworkers == 0 || (par->pool == NULL && !launch(par, &hdr)))
		return false;
	PG_TRY();
	{
		ParPool    *pool = par->pool;
		SiftParLeader *ldr = pool->leader;
		ParShared  *sh = ldr->shared;

		fill_build(sh, cfg, excl_leaf, spec, dim_plan, par->share);
		if ((spec->slice_base != 0 || temp_file_limit == 0) && key_budget(spec->shape, spec->time_leaf >= 0, par->pm->nkeys) > par->share)
			sh->spec.key_shard_n = sh->nparticipants;
		sift_par_barrier_lead(&pool->phase, par_barrier_event());
		participate(&par->storage, par->heap, par->snap, sh, ldr->parts, 0, NULL);
		aborted = sift_maint_step_lock_waiter();
		if (!aborted)
		{
			collect_objects(&bo, ldr, &pool->phase, sh, ldr->parts, sh->nparticipants);
			sift_f2_scope_refreshes.par_workers = sh->nparticipants - 1;
			SIFT_SCOPE_NOTE_PAR_WORKERS(sh->nparticipants - 1);
			SIFT_SCOPE_NOTE_GRANULE_VISITS(pg_atomic_read_u64(&sh->granule_visits));
		}
	}
	PG_FINALLY();
	{
		pool_end(par);
	}
	PG_END_TRY();
	if (aborted)
		return false;
	sift_f2_scope_refreshes.par_built++;
	return true;
}
