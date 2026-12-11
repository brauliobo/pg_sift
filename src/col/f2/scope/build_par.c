/*
 * col/f2/scope/build_par.c - the summary of a scope built by the participants of a parallel index build (max_parallel_maintenance_workers).
 *
 * The leader lays out the parts (each at the base the serial build gives it), the pairs and the spec in shared memory. Each participant claims runs of parts,
 * a partition at a time while more than two a participant are left and then a part at a time, and summarizes their granules with a builder of its own that
 * numbers granules as the whole build does; its object goes to a shared file, and the leader joins the objects (sift_scope_merge). The inference of the map
 * measures, which the spec needs, goes the same way first: each participant counts the map keys of the parts it claims, the leader sorts the counts and picks.
 * The builders together take the memory of a serial build, half of it in the validation of a concurrent build, where PostgreSQL's sort of the addresses holds
 * the rest. The same participants count map keys and build and merge their summaries.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/parallel.h"
#include "access/table.h"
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
#include "col/f2/scope/scope.h"
#include "core/errctx.h"
#include "core/f2/gate.h"
#include "core/shm/budget.h"
#include "core/memtrack.h"
#include "core/maint/sched.h"
#include "core/parbuild.h"

#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/lz4file.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"
#include "core/tempfile.h"

#define MODE_MAPS	1
#define MODE_BUILD	2

typedef struct ParPart
{
	SiftPartDesc d;
	uint64		part_id;
	uint32		base;
	uint32		ng;
} ParPart;

/* What a participant claims: the parts [lo, hi) */
typedef struct ParItem
{
	uint32		lo;
	uint32		hi;
} ParItem;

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
	uint32		nitems;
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
	Size		items_off;
	Size		keys_off;
	Size		members_off;
	Size		offsets_off;
	Size		ords_off;
	Size		dict_lens_off;
	Size		dict_data_off;
	pg_atomic_uint32 next_item;
	uint32		em_dropped;		/* atomic flag: any participant dropped sparse entity_month */
	int			nparticipants;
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
	ParItem    *items;
	uint32		nitems;
	int			nworkers;
	ParPool    *pool;
};

#define PARTS_OF(sh)	((ParPart *) ((char *) (sh) + MAXALIGN(sizeof(ParShared))))
#define AT(sh, off)		((void *) ((char *) (sh) + (off)))

/* The claims of np participants over the runs of parts of one partition each: whole runs while more than two a participant are left, then single parts */
static uint32
plan_items(const SiftF2ScopeParts *p, int np, ParItem *items)
{
	uint32	   *run = palloc(sizeof(uint32) * (p->n + 1));
	uint32		nruns = 0,
				n = 0;

	for (int i = 0; i < p->n; i++)
		if (i == 0 || p->s[i].part_id != p->s[i - 1].part_id)
			run[nruns++] = i;
	run[nruns] = p->n;
	for (uint32 r = 0; r < nruns; r++)
		if (r + 2 * (uint32) np < nruns)
			items[n++] = (ParItem) {run[r], run[r + 1]};
		else
			for (uint32 i = run[r]; i < run[r + 1]; i++)
				items[n++] = (ParItem) {i, i + 1};
	pfree(run);
	return n;
}

SiftF2ScopePar *
sift_f2s_par_begin(const SiftScopeStorage *storage, Relation heap, const SiftF2ScopeCfg *cfg, const SiftScopePairMap *pm, const SiftF2ScopeParts *p, Snapshot snap)
{
	SiftF2ScopePar *par;
	int			np;

	if (cfg->run == NULL || pm->base != NULL ||
		RelationUsesLocalBuffers(storage->base) || IsInParallelMode() || temp_file_limit == 0)
		return NULL;
	np = Min(Min(cfg->run->workers, p->n - 1) + 1, (int) Min(sift_f2s_build_mem(cfg) / sift_limit(scope_build_mem_min, SIFT_SCOPE_BUILD_MEM_MIN), INT_MAX));
	if (np < 2)
		return NULL;
	par = palloc0(sizeof(*par));
	*par = (SiftF2ScopePar) {.heap = heap,.storage = *storage,.snap = snap,.pm = pm,.nparts = p->n,.nworkers = np - 1};
	par->parts = palloc(sizeof(ParPart) * p->n);
	for (int i = 0; i < p->n; i++)
		par->parts[i] = (ParPart) {p->s[i].d, p->s[i].part_id, p->s[i].base, p->s[i].ng};
	par->items = palloc(sizeof(ParItem) * p->n);
	par->nitems = plan_items(p, np, par->items);
	return par;
}

/* The pairs of the leader, read where it laid them out */
static SiftScopePairMap
pm_view(ParShared *sh)
{
	return (SiftScopePairMap) {.nmembers = sh->pm_nmembers,.npairs = sh->pm_npairs,.nkeys = sh->pm_nkeys,.member_ids = sh->pm_probed ? NULL : AT(sh, sh->members_off),
	.offsets = sh->pm_probed ? NULL : AT(sh, sh->offsets_off),.key_ordinals = sh->pm_probed ? NULL : AT(sh, sh->ords_off),.scope_keys = AT(sh, sh->keys_off),.from_btree = sh->pm_from_btree};
}

static bool
claim(ParShared *sh, ParItem *it)
{
	uint32		i = pg_atomic_fetch_add_u32(&sh->next_item, 1);

	if (i >= sh->nitems)
		return false;
	*it = ((ParItem *) AT(sh, sh->items_off))[i];
	return true;
}

static void
map_sink(void *arg, const SiftScopeMapMeasure *m, uint64 count)
{
	BufFileWrite(arg, m, sizeof(*m));
	BufFileWrite(arg, &count, sizeof(count));
}

static void
count_maps(SiftF2ScopeParts *p, ParShared *sh, BufFile *f)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope map discovery");
	ParItem		it;

	while (claim(sh, &it))
		for (uint32 i = it.lo; i < it.hi; i++)
		{
			MemoryContext old = MemoryContextSwitchTo(cx);

			sift_f2s_maps_count(p, &p->s[i], map_sink, f);
			MemoryContextSwitchTo(old);
			MemoryContextReset(cx);
		}
	MemoryContextDelete(cx);
}

static uint64
build_claimed(SiftF2ScopeParts *p, ParShared *sh, SiftScopePairMap *pm, const SiftScopeDimPlan *dim_plan, BufFile *f)
{
	SiftScopeBuildSpec spec = sh->spec;
	SiftScopeMapMeasures maps = sh->maps;
	SiftScopeListMeasures lists = sh->lists;
	SiftLz4Writer lz4w;
	SiftScopeWrite out = {.append = sift_lz4w_write,.arg = &lz4w};
	SiftScopeGranSource src = sift_f2s_source(p);
	SiftScopeBuild *volatile b = NULL;
	MemoryContext cx = CurrentMemoryContext;
	ParItem		it;

	sift_lz4w_init(&lz4w, f);
	spec.map_meas = &maps;
	spec.list_meas = &lists;
	spec.output = &out;
	spec.em_dropped = &sh->em_dropped;
	PG_TRY();
	{
		b = sift_scope_build_begin(&spec, pm);
		p->dim_plan = dim_plan;
		sift_f2s_dims_seed(b, dim_plan);
		for (uint32 i = 0; i < sh->nparts; i++)
			(void) sift_scope_build_add_part(b, p->s[i].part_gen, p->s[i].ng);
#ifdef SIFT_TESTING
		bool		looked_up = false;
#endif

		while (claim(sh, &it))
			for (uint32 i = it.lo; i < it.hi; i++)
				for (uint32 g = 0; g < p->s[i].ng; g++)
				{
					sift_scope_build_on_granule(b, &src, p->s[i].base + g);
#ifdef SIFT_TESTING
					if (!looked_up)
					{
						SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_LOOKUP);
						looked_up = true;
					}
#endif
				}
		sift_scope_build_end(b, NULL, NULL);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_scope_build_abort(b);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	return sift_lz4w_finish(&lz4w);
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
	BufFile    *f;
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
	sift_buffile_close(&wc->f);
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
participant_end(ParWorkerCleanup *wc, BufFile *volatile *f, void (*close_file) (BufFile *volatile *))
{
	if (wc != NULL)
	{
		wc->f = NULL;
		wc->cx = NULL;
	}
	close_file(f);
}

/* One participant (who: 0 the leader, the workers after it): its claims counted or summarized into its file of the set */
static void
participate(const SiftScopeStorage *storage, Relation heap, Snapshot snap, ParShared *sh, uint64 *out_len, int who, ParWorkerCleanup *wc)
{
	MemoryContext old = CurrentMemoryContext;
	MemoryContext cx = sift_mem_allocset_create(old, "sift scope parallel build");
	SiftF2Store *store;
	SiftScopePairMap pm;
	const ParPart *parts;
	SiftF2ScopeCfg cfg;
	SiftF2ScopeParts *p;
	char		name[MAXPGPATH];
	BufFile    *volatile f = NULL;
	SiftScopeDimPlan dim_plan = {0};

	if (wc != NULL)
	{
		wc->parent = old;
		wc->cx = cx;
	}
	MemoryContextSwitchTo(cx);
	store = sift_f2_store_open(storage->base);
	pm = pm_view(sh);
	parts = PARTS_OF(sh);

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
	p = sift_f2s_parts_new(storage->base, store, heap, &cfg, snap, &pm, (int) sh->nparts);
	for (uint32 i = 0; i < sh->nparts; i++)
		(void) sift_f2s_parts_add(p, &parts[i].d, parts[i].part_id, parts[i].base, parts[i].ng);
	p->excl_leaf = sh->excl_leaf;
	file_name(name, sh->mode, who);
	PG_TRY();
	{
		f = BufFileCreateFileSet(&sh->fileset.fs, name);
		if (wc != NULL)
			wc->f = f;
		if (sh->mode == MODE_MAPS)
			count_maps(p, sh, f);
		else
			out_len[who] = build_claimed(p, sh, &pm, &dim_plan, f);
		participant_end(wc, &f, sift_buffile_close);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(old);

		participant_end(wc, &f, sift_buffile_close_unwind);
		MemoryContextDelete(cx);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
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
	BufFile   **files;
	SiftLz4Reader *readers;
	SiftScopeMeta *metas;
	SiftScopeMergeSrc *src;
	SiftScopePartMapEntry *parts;
};

static void
open_merge_readers(ParShared *sh, const uint64 *out_len, int np, ParMergeReaders *mr)
{
	const ParPart *pp = PARTS_OF(sh);

	mr->np = np;
	mr->files = palloc0(sizeof(BufFile *) * np);
	mr->readers = palloc0(sizeof(SiftLz4Reader) * np);
	mr->metas = palloc0(sizeof(SiftScopeMeta) * np);
	mr->src = palloc0(sizeof(SiftScopeMergeSrc) * np);
	mr->parts = palloc(sizeof(SiftScopePartMapEntry) * Max(sh->nparts, 1));
	for (uint32 i = 0; i < sh->nparts; i++)
		mr->parts[i] = (SiftScopePartMapEntry) {pp[i].d.part_gen, pp[i].base, pp[i].ng};
	for (int who = 0; who < np; who++)
	{
		char		name[MAXPGPATH];
		SiftScopeSection sec;

		file_name(name, MODE_BUILD, who);
		mr->files[who] = BufFileOpenFileSet(&sh->fileset.fs, name, O_RDONLY, false);
		sift_lz4r_open(&mr->readers[who], mr->files[who], out_len[who]);
		sec = (SiftScopeSection) {.len = mr->readers[who].raw_len,.read = sift_lz4r_read,.arg = &mr->readers[who]};
		SIFT_INVARIANT(sift_scope_meta_open_range(&mr->metas[who], &sec, 0),
					   "scope parallel build: the object of participant %d does not open", who);
		mr->src[who] = (SiftScopeMergeSrc) {&mr->metas[who], 0};
	}
}

static void
close_merge_readers(ParMergeReaders *mr)
{
	if (mr->files == NULL)
		return;
	for (int who = 0; who < mr->np; who++)
	{
		if (mr->metas != NULL && mr->metas[who].len > 0)
			sift_scope_meta_close(&mr->metas[who]);
		if (mr->readers != NULL)
			sift_lz4r_close(&mr->readers[who]);
		sift_buffile_close(&mr->files[who]);
	}
	if (mr->parts != NULL)
		pfree(mr->parts);
	if (mr->src != NULL)
		pfree(mr->src);
	if (mr->metas != NULL)
		pfree(mr->metas);
	if (mr->readers != NULL)
		pfree(mr->readers);
	pfree(mr->files);
	memset(mr, 0, sizeof(*mr));
}

static void
merge_worker_phase2(ParShared *sh, const uint64 *out_len, ParWorkerCleanup *wc)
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

/* The shared memory of a launch: the header, the parts, the claims and the pairs */
static Size
layout(const SiftF2ScopePar *par, ParShared *sh)
{
	Size		at = add_size(MAXALIGN(sizeof(ParShared)), MAXALIGN(mul_size(sizeof(ParPart), par->nparts)));

	sh->items_off = at;
	at = add_size(at, MAXALIGN(mul_size(sizeof(ParItem), par->nitems)));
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
	return add_size(at, MAXALIGN(SIFT_F2S_DIM_DICT_BUDGET * SIFT_F2S_DIM_STR_MAX));
}

static void
fill(const SiftF2ScopePar *par, ParShared *sh, const ParShared *hdr)
{
	const SiftScopePairMap *pm = par->pm;

	*sh = *hdr;
	sh->nparts = par->nparts;
	sh->nitems = par->nitems;
	sh->pm_nkeys = pm->nkeys;
	sh->pm_nmembers = pm->nmembers;
	sh->pm_npairs = pm->npairs;
	sh->pm_from_btree = pm->from_btree;
	pg_atomic_init_u32(&sh->next_item, 0);
	sh->em_dropped = 0;
	sh->nparticipants = 0;
	sh->merge_active = false;
	sift_par_barrier_init(&sh->phase);
	memcpy(PARTS_OF(sh), par->parts, sizeof(ParPart) * par->nparts);
	memcpy(AT(sh, sh->items_off), par->items, sizeof(ParItem) * par->nitems);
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
	if (!sift_par_setup(ldr, "sift_f2_scope_par_worker", par->nworkers, size, sizeof(uint64) * (par->nworkers + 1), ldr->snapshot))
	{
		pfree(ldr);
		return false;
	}
	sh = ldr->shared;
	fill(par, sh, &header);
	memset(ldr->parts, 0, sizeof(uint64) * (par->nworkers + 1));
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
		.base_oid = RelationGetRelid(par->storage.base),.mode = mode,.ord = cfg->ord,.excl_leaf = -1
	};
}

static void
collect_maps(Tuplesortstate *sort, ParShared *sh)
{
	for (int who = 0; who < sh->nparticipants; who++)
	{
		char		name[MAXPGPATH];
		BufFile    *volatile f = NULL;
		SiftScopeMapMeasure m;
		uint64		count;

		file_name(name, MODE_MAPS, who);
		PG_TRY();
		{
			f = BufFileOpenFileSet(&sh->fileset.fs, name, O_RDONLY, false);
			while (BufFileReadMaybeEOF(f, &m, sizeof(m), true) != 0)
			{
				BufFileReadExact(f, &count, sizeof(count));
				sift_f2s_maps_sort_put(sort, &m, count);
			}
		}
		PG_FINALLY();
		{
			sift_buffile_close(&f);
		}
		PG_END_TRY();
	}
}

bool
sift_f2s_par_maps(SiftF2ScopePar *par, const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	ParShared	hdr = header(par, cfg, MODE_MAPS);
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
		collect_maps(sort, ldr->shared);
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
collect_objects(const BuildOut *bo, SiftParLeader *ldr, SiftParMember *phase, ParShared *sh, const uint64 *out_len, int np)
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
	pg_atomic_write_u32(&sh->next_item, 0);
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
