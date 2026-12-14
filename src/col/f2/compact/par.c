/*
 * col/f2/compact/par.c - the compaction of a group by the participants of VACUUM (PARALLEL n) (par.h).
 *
 * The leader of the compaction makes a parallel context of n - 1 workers over the inputs of the group, and the granules of all of them are one list that is cut into n shares. A participant takes the
 * next share nobody has, reads the rows of its granules (a share is a run of the granules of one part or of several, so one large part is shared as well as many small ones), drops the dead
 * and the aborted, freezes and writes what is left as parts of its own, and leaves them in the slot of the share. Nothing of the output is reachable until the manifest takes it in: the
 * leader, when every share is written, commits all the parts in the one change of the manifest of a serial compaction (compact.c), with the deletes that reached the inputs meanwhile.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "core/errctx.h"
#include "core/worker.h"

#include "postmaster/autovacuum.h"

#include "access/parallel.h"
#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "core/shm/dsmreg.h"
#include "col/f2/compact/compact.h"
#include "col/f2/compact/par.h"
#include "col/f2/f2.h"
#include "col/f2/store/store.h"
#include "core/ops.h"
#include "core/parbuild.h"
#include "core/f2/gate.h"
#include "core/xid_cache.h"

#ifdef SIFT_TESTING
int			sift_test_compact_parallel_workers;
#endif

/* A participant is worth this many granules of the inputs: a group of fewer than two granules for each is compacted by one */
#define SIFT_COMPACT_PAR_MIN_GRANULES	2

/* One share per participant aligned sequentially so parallel shares avoid 2 * nworkers fragmentation. */
#define SIFT_COMPACT_PAR_SHARES			1

typedef struct CompactParShared
{
	SiftParCommon common;
	uint32		part_id;
	bool		bounds_hold;
	SiftCompactCut cut;
	uint64		horizon;
	uint64		total;
	int			nin;
	uint32		nparticipants;
	uint32		nshares;
	uint32		slot_cap;
	pg_atomic_uint32 next;		/* the first share nobody has taken */
	pg_atomic_uint32 stopped;	/* result bits of shares that could not finish */
	pg_atomic_uint32 abort;		/* the leader failed: the participants take no more shares */
	SharedFileSet fileset;		/* the extents of the wide values each share dropped, a file per share */
	/* the nin descriptors of the inputs and the nin counts of their granules follow */
} CompactParShared;

/* What the participant that took a share leaves for the leader */
typedef struct CompactSlot
{
	SiftCompactResult res;
	uint32		nwide;			/* the extents in the file of the share */
	uint32		nout;
	SiftPartDesc out[FLEXIBLE_ARRAY_MEMBER];
} CompactSlot;

static SiftPartDesc *
inputs_of(CompactParShared *sh)
{
	return (SiftPartDesc *) (sh + 1);
}

static uint32 *
granules_of(CompactParShared *sh)
{
	return (uint32 *) (inputs_of(sh) + sh->nin);
}

static Size
directory_offset(int nin)
{
	return MAXALIGN(add_size(sizeof(CompactParShared), mul_size(nin, sizeof(SiftPartDesc) + sizeof(uint32))));
}

static Size
slot_size(uint32 cap)
{
	return MAXALIGN(offsetof(CompactSlot, out) + (Size) cap * sizeof(SiftPartDesc));
}

static CompactSlot *
slot_at(void *slots, uint32 cap, uint32 share)
{
	return (CompactSlot *) ((char *) slots + (Size) share * slot_size(cap));
}

static const SiftPartSpec *
spec_of(Relation rel)
{
	return &sift_f2_store_open(rel)->spec;
}

static SiftGranuleDesc *
directories(CompactParShared *sh)
{
	return (SiftGranuleDesc *) ((char *) sh + directory_offset(sh->nin));
}

static void
share_directories(Relation rel, CompactParShared *sh)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, share_directories_visits, count));
	SiftGranuleDesc *dst = directories(sh);
	uint16	   *rows = (uint16 *) (dst + sh->total);

	for (int i = 0; i < sh->nin; i++)
	{
		MemoryContext cx;
		SiftPart   *part = sift_compact_open_input(rel, &inputs_of(sh)[i], sh->part_id, &cx);
		SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);
		uint32		count = granules_of(sh)[i];

		SIFT_INVARIANT(count == part->hdr.ngranules, "sift: compaction input granule count changed");
		memcpy(dst, dir, count * sizeof(*dir));
		for (uint32 g = 0; g < count; g++)
			*rows++ = dir[g].nrows;
		dst += count;
		pfree(dir);
		MemoryContextDelete(cx);
	}
}

static int
share_of(CompactParShared *sh, uint32 s, SiftCompactSlice *sub)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, share_of_visits, count));
	const SiftGranuleDesc *dir = directories(sh);
	const uint16 *rows = (const uint16 *) (dir + sh->total);
	uint64		from = sh->total * s / sh->nshares;
	uint64		to = sh->total * (s + 1) / sh->nshares;
	uint64		off = 0;
	int			k = 0;

	for (int i = 0; i < sh->nin; i++)
	{
		uint32		count = granules_of(sh)[i];
		uint64		first = Max(off, from);
		uint64		end = Min(off + count, to);

		if (first < end)
			sub[k++] = (SiftCompactSlice) {&inputs_of(sh)[i], dir + off, rows + off, count, first - off, end - off};
		off += count;
	}
	return k;
}

static void
wide_file_name(char *name, uint32 s)
{
	snprintf(name, MAXPGPATH, "sift_compact_wide.%u", s);
}

/* The wide values a share dropped: the leader releases exactly these, as the rows the share kept still refer to theirs */
static void
write_wide(CompactParShared *sh, uint32 s, const SiftExtVec *wide)
{
	char		name[MAXPGPATH];
	BufFile    *f;

	wide_file_name(name, s);
	f = BufFileCreateFileSet(&sh->fileset.fs, name);
	BufFileWrite(f, wide->ext, (Size) wide->n * sizeof(SiftExtent));
	BufFileClose(f);
}

static void
read_wide(CompactParShared *sh, uint32 s, uint32 n, SiftExtent **rel_ext, int *nrel)
{
	char		name[MAXPGPATH];
	SiftExtVec	v = {.ext = palloc(n * sizeof(SiftExtent)),.n = (int) n,.cap = (int) n};
	BufFile    *f;

	wide_file_name(name, s);
	f = BufFileOpenFileSet(&sh->fileset.fs, name, O_RDONLY, false);
	BufFileReadExact(f, v.ext, n * sizeof(SiftExtent));
	BufFileClose(f);
	sift_ext_vec_drain(&v, rel_ext, nrel);
	pfree(v.ext);
}

static void
run_share(Relation rel, CompactParShared *sh, void *slots, uint32 s)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, run_share_visits, count));
	CompactSlot *slot = slot_at(slots, sh->slot_cap, s);
	SiftCompactSlice *sub = palloc(sh->nin * sizeof(*sub));
	int			k = share_of(sh, s, sub);
	int			nout = 0;
	SiftExtVec	wide = {0};
	SiftCompactParResult result;

	result = sift_compact_write_slice(rel, sh->part_id, spec_of(rel), sub, k, &sh->cut, sh->bounds_hold, FullTransactionIdFromU64(sh->horizon), (int) sh->nparticipants, &slot->res, &wide, slot->out, (int) sh->slot_cap, &nout);
	if (result != SIFT_COMPACT_PAR_DONE)
		pg_atomic_fetch_or_u32(&sh->stopped, 1U << result);
	if (wide.n > 0)
	{
		write_wide(sh, s, &wide);
		pfree(wide.ext);
	}
	slot->nwide = (uint32) wide.n;
	slot->nout = nout;
	pfree(sub);
}

/* Takes the shares one after another while there are any, no share has stopped and the leader has not failed */
static void
run_shares(Relation rel, CompactParShared *sh, void *slots)
{
	uint32		s;

	while (pg_atomic_read_u32(&sh->stopped) == 0 && pg_atomic_read_u32(&sh->abort) == 0 && (s = pg_atomic_fetch_add_u32(&sh->next, 1)) < sh->nshares)
	{
		run_share(rel, sh, slots, s);
		SIFT_F2_GATE(SIFT_F2_GATE_COMPACT_PAR_SHARE);
	}
}

PGDLLEXPORT void sift_compact_par_worker(dsm_segment *seg, shm_toc *toc);

void
sift_compact_par_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;

	sift_par_worker_begin(&w, toc);
	SharedFileSetAttach(&((CompactParShared *) w.shared)->fileset, seg);
	run_shares(w.index != NULL ? w.index : w.heap, w.shared, w.parts);
	sift_par_worker_end(&w);
}

static void
res_add(SiftCompactResult *to, const SiftCompactResult *r)
{
	to->new_gen = to->new_gen == 0 ? r->new_gen : to->new_gen;
	to->rows_in += r->rows_in;
	to->rows_out += r->rows_out;
	to->dead_dropped += r->dead_dropped;
	to->aborted_dropped += r->aborted_dropped;
	to->frozen += r->frozen;
	to->stripped = sift_fxid_max(to->stripped, r->stripped);
	to->granules_copied += r->granules_copied;
	to->granules_written += r->granules_written;
	to->bytes_out += r->bytes_out;
	to->writer_bytes = Max(to->writer_bytes, r->writer_bytes);
	to->dict_cols_remapped += r->dict_cols_remapped;
	to->dict_codes_remapped += r->dict_codes_remapped;
}

/* The parts the shares that were done wrote, copied out of the shared memory of the participants */
static SiftPartDesc *
slot_outputs(void *slots, uint32 cap, uint32 nshares, int *nout)
{
	SiftPartDesc *out;
	int			total = 0;

	for (uint32 s = 0; s < nshares; s++)
		total += slot_at(slots, cap, s)->nout;
	out = palloc(Max(total, 1) * sizeof(SiftPartDesc));	/* check-memory: allow bounded by the slot allocation */

	*nout = 0;
	for (uint32 s = 0; s < nshares; s++)
	{
		const CompactSlot *slot = slot_at(slots, cap, s);

		memcpy(out + *nout, slot->out, slot->nout * sizeof(SiftPartDesc));
		*nout += (int) slot->nout;
	}
	return out;
}

/* Out of disk or memory: giving the parts back would fail too, and the orphan sweep finds them */
static bool
out_of_space(const ErrorData *e)
{
	return e->sqlerrcode == ERRCODE_DISK_FULL || e->sqlerrcode == ERRCODE_OUT_OF_MEMORY;
}

/* The error being handled, copied out in cx */
static ErrorData *
take_error(MemoryContext cx)
{
	ErrorData  *e;

	MemoryContextSwitchTo(cx);
	e = CopyErrorData();
	FlushErrorState();
	return e;
}

/*
 * Waits for the processes of the workers the leader stopped, though more of them fail (their errors reach the wait): true when one failed out of space. A worker that failed to start stops too,
 * where WaitForParallelWorkersToFinish would raise that again on every call; an interrupt of the leader only ends a wait for workers that are already ending.
 */
static bool
finish_workers(ParallelContext *pcxt, MemoryContext cx)
{
	volatile int i = 0;
	volatile bool space = false;

	while (i < pcxt->nworkers_launched)
	{
		PG_TRY();
		{
			(void) WaitForBackgroundWorkerShutdown(pcxt->worker[i].bgwhandle);
			i++;
		}
		PG_CATCH();
		{
			space |= out_of_space(take_error(cx));
		}
		PG_END_TRY();
	}
	return space;
}

/*
 * A participant failed: the others take no more shares and are waited for (their errors after the first are dropped) before their slots are read, then the parts of the shares that were done are
 * given back, as no manifest will take them; what the failed share wrote is in no slot, and the orphan sweep is told to look for it first (a release that fails leaves the rest to it).
 */
static void
abort_shares(Relation rel, uint64 part_id, SiftParLeader *ldr, uint32 cap, uint32 nshares, MemoryContext cx)
{
	CompactParShared *sh = ldr->shared;
	ErrorData  *e = take_error(cx);
	bool		space;
	SiftPartDesc *out;
	int			nout;

	pg_atomic_write_u32(&sh->abort, 1);
	sift_par_terminate(ldr);
	space = finish_workers(ldr->pcxt, cx) || out_of_space(e);
	out = slot_outputs(ldr->parts, cap, nshares, &nout);
	sift_par_end(ldr);
	sift_fsm_note_orphans(&rel->rd_locator);
	if (!space)
		sift_compact_release_outputs(rel, part_id, out, nout);
	sift_error_rethrow(e);
}

/* Reserve for one flush per granule and side/epoch, plus the final flush. Sliced granules can write more. */
static uint64
slot_cap(Relation rel, const SiftCompactCut *cut, uint64 total, uint32 nshares)
{
	uint32		sides = 1;

	if (sift_epoch_cut_splits(cut, spec_of(rel)))
		sides = cut->epoch_kind == SIFT_EPOCH_NONE ? 2 : 16;
	return sides * ((total + nshares - 1) / nshares + 1);
}

/* The participants the group is worth (none in parallel mode: the leader of a parallel VACUUM of the heap is in it, and a worker is): what VACUUM (PARALLEL n) asks for, no more than the leader and the workers max_parallel_maintenance_workers allows, and two granules for each */
static uint32
participants_of(Relation rel, uint64 granules)
{
	int			workers = sift_vacuum_parallel_workers;
#ifdef SIFT_TESTING
	workers = Max(workers, sift_test_compact_parallel_workers);
#endif
	if (sift_worker_paced() || AmAutoVacuumWorkerProcess() || workers < 2 || IsInParallelMode() || RelationUsesLocalBuffers(rel) || max_parallel_workers < 1)
		return 0;
	return (uint32) Min(Min((uint64) workers, (uint64) max_parallel_maintenance_workers + 1), granules / SIFT_COMPACT_PAR_MIN_GRANULES);
}

/* The outputs of the shares of one side or epoch joined into fewer parts where there are more than SIFT_L2_TARGET_PARTS of them */
static void
join_share_outputs(Relation rel, uint64 part_id, SiftPartDesc *out, int *nout, const SiftCompactCut *cut, bool bounds_hold, FullTransactionId horizon, SiftCompactResult *res)
{
	const SiftPartSpec *sp = spec_of(rel);
	bool		by_ep = sift_epoch_cut_splits(cut, sp);
	int		   *slots = palloc(*nout * sizeof(int));
	bool	   *used = palloc0(*nout * sizeof(bool));

	for (int i = 0; i < *nout; i++)
	{
		int64		ep0 = 0;
		int			cnt = 0;

		if (used[i] || out[i].nrows == 0 || (by_ep && !sift_epoch_of_part(&out[i], cut, bounds_hold, &ep0)))
			continue;
		for (int j = i; j < *nout; j++)
		{
			int64		epj = 0;

			if (used[j] || out[j].nrows == 0)
				continue;
			if (!by_ep || (sift_epoch_of_part(&out[j], cut, bounds_hold, &epj) && epj == ep0))
			{
				used[j] = true;
				slots[cnt++] = j;
			}
		}
		if (cnt > SIFT_L2_TARGET_PARTS)
			sift_compact_join_outputs(rel, part_id, out, slots, cnt, sp, cut, bounds_hold, horizon, res);
	}
	pfree(used);
	pfree(slots);
	sift_compact_drop_dead_outputs(out, nout, 0, &(SiftEpochSink) {0});
}

SiftCompactParResult
sift_compact_par_write(Relation rel, uint64 part_id, const SiftPartDesc *in, const uint32 *granules, int nin, const SiftCompactCut *cut, bool bounds_hold, FullTransactionId horizon, SiftCompactResult *res, SiftExtent **rel_ext, int *nrel,
					   SiftPartDesc **out, int *nout)
{
	uint64		total = 0;
	uint32		n,
				nshares;
	CompactParShared *sh;
	SiftParLeader *ldr;
	bool		index = sift_f2_store_open(rel)->host->host_kind == SIFT_F2_HOST_INDEX;
	uint32		stopped;
	uint64		cap;
	MemoryContext cx = CurrentMemoryContext;

	for (int i = 0; i < nin; i++)
		total += granules[i];
	n = participants_of(rel, total);
	if (n < 2)
		return SIFT_COMPACT_PAR_OFF;
	nshares = (uint32) Min((uint64) SIFT_COMPACT_PAR_SHARES * n, total / SIFT_COMPACT_PAR_MIN_GRANULES);
	cap = slot_cap(rel, cut, total, nshares);
	if (cap > MaxAllocSize / sizeof(SiftPartDesc) || slot_size(cap) > MaxAllocSize / nshares)
		return SIFT_COMPACT_PAR_OFF;
	ldr = sift_par_enter(false);
	if (!sift_par_setup(ldr, "sift_compact_par_worker", (int) n - 1, add_size(directory_offset(nin), mul_size(total, sizeof(SiftGranuleDesc) + sizeof(uint16))), mul_size(slot_size(cap), nshares), NULL))
		return SIFT_COMPACT_PAR_OFF;
	sh = ldr->shared;
	*sh = (CompactParShared) {.common = {index ? InvalidOid : RelationGetRelid(rel), index ? RelationGetRelid(rel) : InvalidOid, false},.part_id = (uint32) part_id,.bounds_hold = bounds_hold,
		.cut = *cut,.horizon = U64FromFullTransactionId(horizon),.total = total,.nin = nin,.nparticipants = n,.nshares = nshares,.slot_cap = cap};
	pg_atomic_init_u32(&sh->next, 0);
	pg_atomic_init_u32(&sh->stopped, 0);
	pg_atomic_init_u32(&sh->abort, 0);
	SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);
	memcpy(inputs_of(sh), in, nin * sizeof(SiftPartDesc));
	memcpy(granules_of(sh), granules, nin * sizeof(uint32));
	share_directories(rel, sh);
	memset(ldr->parts, 0, mul_size(slot_size(cap), nshares));
	if (sift_par_launch_workers(ldr) == 0)
	{
		sift_par_end(ldr);
		return SIFT_COMPACT_PAR_OFF;
	}
	PG_TRY();
	{
		WaitForParallelWorkersToAttach(ldr->pcxt);
		run_shares(rel, sh, ldr->parts);
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "compact_par_share") != NULL)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the leader fails after its shares (compact_par_share)")));	/* check-errors: allow */
#endif
		sift_par_wait(ldr);
	}
	PG_CATCH();
	{
		abort_shares(rel, part_id, ldr, cap, nshares, cx);
	}
	PG_END_TRY();
	stopped = pg_atomic_read_u32(&sh->stopped);
	*out = slot_outputs(ldr->parts, cap, nshares, nout);
	if (stopped & (1U << SIFT_COMPACT_PAR_OFF))
	{
		sift_par_end(ldr);
		sift_compact_release_outputs(rel, part_id, *out, *nout);
		pfree(*out);
		*out = NULL;
		*nout = 0;
		return SIFT_COMPACT_PAR_OFF;
	}
	for (uint32 s = 0; s < nshares; s++)
	{
		const CompactSlot *slot = slot_at(ldr->parts, cap, s);

		res_add(res, &slot->res);
		if (stopped == 0 && slot->nwide > 0)
			read_wide(sh, s, slot->nwide, rel_ext, nrel);
	}
	sift_par_end(ldr);
	PG_TRY();
	{
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "compact_par_join") != NULL)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the outputs of the shares cannot be joined (compact_par_join)")));	/* check-errors: allow */
#endif
		if (stopped == 0 && *nout > SIFT_L2_TARGET_PARTS)
			join_share_outputs(rel, part_id, *out, nout, cut, bounds_hold, horizon, res);
	}
	PG_CATCH();
	{
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return stopped != 0 ? SIFT_COMPACT_PAR_UNSETTLED : SIFT_COMPACT_PAR_DONE;
}

SiftCompactParResult
sift_compact_par_run(Relation rel, uint64 part_id, const SiftPartDesc *descs, const uint32 *granules, int ngens,
					 const SiftCompactCut *cut, bool bounds_hold, FullTransactionId horizon, SiftCompactResult *res,
					 SiftExtent **rel_ext, int *nrel, SiftPartDesc **out, int *nout)
{
	SiftCompactParResult par = sift_compact_par_write(rel, part_id, descs, granules, ngens, cut, bounds_hold, horizon, res, rel_ext, nrel, out, nout);

	if (par == SIFT_COMPACT_PAR_UNSETTLED)
	{
		sift_compact_release_outputs(rel, part_id, *out, *nout);
		*out = NULL;
		*nout = 0;
	}
	for (int i = 0; par == SIFT_COMPACT_PAR_DONE && i < ngens; i++)
	{
		MemoryContext icx;

		sift_compact_release_part(sift_compact_open_input(rel, &descs[i], (uint32) part_id, &icx), rel_ext, nrel);
		MemoryContextDelete(icx);
	}
	return par;
}
