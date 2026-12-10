/*
 * agg/gpu/worker.c - the persistent GPU worker and the connection of a backend to it (agg/gpu/shm.h), and the device of a backend of its own where the worker cannot be had.
 *
 * Nothing of this runs with sift.gpu = off. A build without SIFT_VULKAN has no device: every connection is refused.
 */
#include "postgres.h"

#include <signal.h>
#include <sys/mman.h>
#include <unistd.h>

#include "miscadmin.h"
#include "core/shm/budget.h"
#include "core/sift.h"
#include "postmaster/bgworker.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "tcop/tcopprot.h"
#include "utils/memutils.h"
#include "utils/timestamp.h"
#include "utils/wait_event.h"

#include "agg/gpu/shm.h"
#include "agg/gpu/slot.h"
#include "agg/gpu/scan.h"
#include "agg/vk/layout.h"
#include "core/shm/dsmreg.h"
#include "core/memtrack.h"

#ifndef SIFT_VULKAN

#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-parameter"
SiftGpuConn *
sift_gpu_conn_open(bool allow_local, const char **why)
{
	*why = "this build has no Vulkan support (build with VULKAN=1)";
	return NULL;
}

void
sift_gpu_conn_close(SiftGpuConn *c)
{
}

const SiftVkCaps *
sift_gpu_conn_caps(const SiftGpuConn *c)
{
	return NULL;
}

bool
sift_gpu_conn_shared(const SiftGpuConn *c)
{
	return false;
}

uint64
sift_gpu_conn_batch_bytes(const SiftGpuConn *c)
{
	return 0;
}

void
sift_gpu_conn_resident(SiftGpuConn *c, uint64 tables, const SiftVkKey *keys, uint32 n, uint8 *resident)
{
	memset(resident, 0, n);
}

SiftVkStatus
sift_gpu_conn_run(SiftGpuConn *c, const SiftVkJob *job, SiftVkResult *res)
{
	return SIFT_VK_FAIL;
}

SiftVkStatus
sift_gpu_conn_run_stream(SiftGpuConn *c, const SiftVkJob *job, SiftVkResult *res, SiftGpuResSink sink, void *arg)
{
	return SIFT_VK_FAIL;
}

const char *
sift_gpu_conn_error(const SiftGpuConn *c)
{
	return "this build has no Vulkan support";
}

void
sift_gpu_worker_main(Datum main_arg)
{
	proc_exit(0);
}

#pragma GCC diagnostic pop

#else							/* SIFT_VULKAN */

#define WAIT_SLICE_MS			5
#define START_WAIT_MS			2000
#define FAILED_RETRY_US			(30 * USECS_PER_SEC)
#define ALIGN8(x)				TYPEALIGN(8, (x))

/* What the backend that registers the worker passes to it: the device and the cache it will be asked for */
typedef struct WorkerExtra
{
	uint32		cache_mb;
	bool		software;
	char		device[64];
} WorkerExtra;

StaticAssertDecl(sizeof(WorkerExtra) <= BGW_EXTRALEN, "bgw_extra holds the device the worker opens");

/* ---- running a job on a device: the worker's, or the backend's own ---- */

static bool
query_cancelled(void)
{
	return QueryCancelPending || ProcDiePending;
}

static void
account_to(void *arg, int64 delta)
{
	pg_atomic_fetch_add_u64((pg_atomic_uint64 *) arg, (uint64) delta);
}

/* ---- the job in the staging area ---- */

/* The job as the device runs it: its arrays in the current memory context, its bytes in the staging area */
static SiftVkJob
wire_unpack(char *stage, const SiftGpuWireJob *wj)
{
	const SiftGpuWireChunk *wc = (const SiftGpuWireChunk *) (stage + wj->chunk_off);
	const SiftGpuWireGran *wg = (const SiftGpuWireGran *) (stage + wj->gran_off);
	SiftVkChunk *chunk = palloc(Max(wj->nchunks, 1) * sizeof(SiftVkChunk));
	SiftVkGranule *gran = palloc0(Max(wj->ngran, 1) * sizeof(SiftVkGranule));
	SiftVkJob	job = {.mode = wj->mode,.ncols = wj->ncols,.ngran = wj->ngran,.nops = wj->nops,.npool = wj->npool,.where_slot = wj->where_slot,
	.nkeys = wj->nkeys,.naggs = wj->naggs,.est_groups = wj->est_groups,.tables = wj->tables,.finish = wj->finish,.partial = wj->partial,.topk = wj->topk,.topn_k = wj->topn_k,.topn_desc = wj->topn_desc,
	.topn_nulls = wj->topn_nulls,.sort_float = wj->sort_float,.sort_reg = wj->sort_reg,.max_cand = wj->max_cand,.host_budget = wj->host_budget,.tab = wj->tab};

	for (uint32 k = 0; k < wj->nchunks; k++)
		chunk[k] = (SiftVkChunk) {.key = wc[k].key,.bytes = wc[k].data_off == SIFT_GPU_NOT_THERE ? NULL : stage + wc[k].data_off,.len = wc[k].len,.enc = wc[k].enc,
		.flags = wc[k].flags,.nrows = wc[k].nrows,.nnonnull = wc[k].nnonnull,.vlen = wc[k].vlen,.rawlen = wc[k].rawlen,.w = wc[k].w,.base = wc[k].base};
	for (uint32 g = 0; g < wj->ngran; g++)
	{
		gran[g].id = wg[g].id;
		gran[g].nrows = wg[g].nrows;
		gran[g].dead = wg[g].dead_off == SIFT_GPU_NOT_THERE ? NULL : (const uint32 *) (stage + wg[g].dead_off);
		for (uint32 c = 0; c < SIFT_VK_MAXCOLS; c++)
			gran[g].col[c] = wg[g].col[c] == UINT32_MAX ? NULL : &chunk[wg[g].col[c]];
	}
	memcpy(job.key_reg, wj->key_reg, sizeof(job.key_reg));
	memcpy(job.agg, wj->agg, sizeof(job.agg));
	memcpy(job.dense_kmin, wj->dense_kmin, sizeof(job.dense_kmin));
	memcpy(job.dense_span, wj->dense_span, sizeof(job.dense_span));
	job.gran = gran;
	job.ops = (const uint32 *) (stage + wj->ops_off);
	job.pool = (const uint32 *) (stage + wj->pool_off);
	return job;
}

/* ---- the worker ---- */

typedef struct WorkerState
{
	SiftGpuShm *shm;
	SiftVkSeat	seat;
	MemoryContext jobcx;		/* NULL between jobs: nothing of the worker is a context of its own while it waits */
	MemoryContext basecx;
	const SiftGpuSlot *cur;
	uint32		gen;			/* of cur */
} WorkerState;

static WorkerState *worker;

static void
heartbeat(SiftGpuShm *shm)
{
	pg_atomic_write_u64(&shm->heartbeat_us, (uint64) GetCurrentTimestamp());
}

static bool
worker_cancelled(void)
{
	heartbeat(worker->shm);
	return sift_gpu_slot_cancelled(worker->cur, worker->gen) || ProcDiePending;
}

static void
shm_init(SIFT_DSM_INIT_ARGS)
{
	SiftGpuShm *shm = ptr;

	memset(shm, 0, sizeof(*shm));
	shm->magic = 0x47505536;
	shm->version = SIFT_GPU_SHM_VERSION;
	pg_atomic_init_u32(&shm->worker_state, SIFT_GPU_W_STOPPED);
	pg_atomic_init_u32(&shm->worker_pid, 0);
	pg_atomic_init_u64(&shm->heartbeat_us, 0);
	pg_atomic_init_u64(&shm->failed_at_us, 0);
	pg_atomic_init_u64(&shm->host_bytes, 0);
	pg_atomic_init_u32(&shm->caps_seq, 0);
	for (int i = 0; i < SIFT_GPU_SLOTS; i++)
	{
		pg_atomic_init_u64(&shm->slot[i].word, sift_gpu_slot_word(0, SIFT_GPU_S_FREE));
		pg_atomic_init_u32(&shm->slot[i].cancelled, 0);
	}
}

static SiftGpuShm *
attach_shm(void)
{
	static SiftGpuShm *shm;

	if (shm == NULL)
		shm = sift_dsm_try(SIFT_GPU_SHM_NAME, SIFT_GPU_SHM_BYTES, shm_init);
	return shm;
}

/* A job the ending worker holds: its own RUNNING one, or one it takes from SUBMITTED, is lost; the move on the generation first, so that no job of another worker is touched */
static void
worker_lose(SiftGpuSlot *s, uint32 gen, SiftGpuSlotState st)
{
	if (st == SIFT_GPU_S_SUBMITTED && !sift_gpu_slot_move(s, gen, st, SIFT_GPU_S_RUNNING))
		return;
	s->status = SIFT_VK_LOST;
	snprintf(s->error, sizeof(s->error), "the GPU worker ended");
	(void) sift_gpu_slot_move(s, gen, SIFT_GPU_S_REQ_PAGE, SIFT_GPU_S_RUNNING);
	(void) sift_gpu_slot_move(s, gen, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING);
	sift_gpu_slot_finish(s, gen, SIFT_GPU_S_RUNNING);
}

/* The worker that holds the pid owns the state: a second one started for the same STARTING finds a live pid and ends, leaving the slots, the pid and the state alone */
static bool
worker_claim(SiftGpuShm *shm)
{
	uint32		pid = pg_atomic_read_u32(&shm->worker_pid);

	return (pid == 0 || !sift_gpu_worker_alive(shm)) && pg_atomic_compare_exchange_u32(&shm->worker_pid, &pid, (uint32) MyProcPid);
}

/* The start the worker was registered for ends in to; false when a backend gave it up (the worker ends and another start owns the state) */
static bool
worker_settle(SiftGpuShm *shm, SiftGpuWorkerState to)
{
	uint32		st = SIFT_GPU_W_STARTING;

	pg_write_barrier();
	return pg_atomic_compare_exchange_u32(&shm->worker_state, &st, to);
}

/*
 * The worker ends, whatever the way. Its pid leaves first: one that is no longer there was replaced, and the state and the jobs belong to the new worker but for its own job. Else the state is
 * STOPPING while every job it holds is lost, so that no backend waits for it and no new worker takes a slot it still writes, then STOPPED; one that ends before it is READY leaves STOPPED.
 */
static void
worker_exit(pg_attribute_unused() int code, Datum arg)
{
	SiftGpuShm *shm = (SiftGpuShm *) DatumGetPointer(arg);
	uint32		pid = (uint32) MyProcPid;
	uint32		st = SIFT_GPU_W_READY;
	const bool	owner = pg_atomic_compare_exchange_u32(&shm->worker_pid, &pid, 0);
	const bool	stopping = owner && pg_atomic_compare_exchange_u32(&shm->worker_state, &st, SIFT_GPU_W_STOPPING);

	for (int i = 0; i < SIFT_GPU_SLOTS; i++)
	{
		SiftGpuSlot *s = &shm->slot[i];
		const uint64 w = sift_gpu_slot_read(s);
		const uint32 gen = sift_gpu_slot_gen(w);
		const SiftGpuSlotState sst = sift_gpu_slot_state(w);

		if (((sst == SIFT_GPU_S_RUNNING || sst == SIFT_GPU_S_REQ_PAGE || sst == SIFT_GPU_S_PAGE) && s == worker->cur && gen == worker->gen) || (sst == SIFT_GPU_S_SUBMITTED && stopping))
			worker_lose(s, gen, sst);
	}
	if (stopping)
	{
		pg_write_barrier();
		pg_atomic_write_u32(&shm->worker_state, SIFT_GPU_W_STOPPED);
	}
	else if (owner)
		(void) worker_settle(shm, SIFT_GPU_W_STOPPED);
	if (worker->jobcx != NULL)
	{
		MemoryContextSwitchTo(worker->basecx);
		MemoryContextDelete(worker->jobcx);
		worker->jobcx = NULL;
	}
	sift_vk_seat_close(&worker->seat);
}

/* The worker is the one writer of the capabilities (fetch_add is a full barrier on both sides of the copy) */
static void
caps_publish(SiftGpuShm *shm, const SiftVkCaps *caps)
{
	pg_atomic_fetch_add_u32(&shm->caps_seq, 1);
	shm->caps = *caps;
	pg_atomic_fetch_add_u32(&shm->caps_seq, 1);
}

static void
caps_read(SiftGpuShm *shm, SiftVkCaps *caps)
{
	uint32		seq;

	do
	{
		seq = pg_atomic_read_u32(&shm->caps_seq);
		pg_read_barrier();
		*caps = shm->caps;
		pg_read_barrier();
	} while ((seq & 1) != 0 || pg_atomic_read_u32(&shm->caps_seq) != seq);
}

/* The device the job asks for (agg/vk/seat.c): one that was lost or timed out, or that was opened for other settings, is opened again, a change of the cache resizes it (the worker runs one job at a time: no job is in flight) */
static bool
worker_open(WorkerState *w, const char *device, bool software, uint64 cache_bytes, char *err, size_t errlen)
{
	const uint32 opens = w->seat.opens;
	SiftVk	   *vk = sift_vk_seat_follow(&w->seat, device, software, cache_bytes);

	if (vk == NULL)
	{
		snprintf(err, errlen, "%s", w->seat.err);
		return false;
	}
	if (w->seat.opens != opens)
	{
		sift_vk_set_account(vk, account_to, &w->shm->host_bytes);
		caps_publish(w->shm, sift_vk_caps(vk));
	}
	return true;
}

static bool
worker_follow(WorkerState *w, const SiftGpuSlot *s, char *err, size_t errlen)
{
	if (!worker_open(w, s->device, s->software, (uint64) s->cache_mb << 20, err, errlen))
		return false;
	if (!s->software && sift_vk_caps(w->seat.vk)->software)
	{
		snprintf(err, errlen, "the only device is a software one, which sift.gpu = on alone may use");
		return false;
	}
	return true;
}

static void
serve_resident(WorkerState *w, SiftGpuSlot *s, char *stage)
{
	const SiftVkKey *keys = (const SiftVkKey *) stage;
	uint8	   *out = (uint8 *) stage + ALIGN8((Size) s->nkeys * sizeof(SiftVkKey));

	s->status = sift_vk_fit_cache(w->seat.vk, s->tables) ? SIFT_VK_OK : SIFT_VK_FAIL;
	if (s->status == SIFT_VK_OK)
		sift_vk_resident_batch(w->seat.vk, keys, s->nkeys, out);
}

static void
serve_run(WorkerState *w, SiftGpuSlot *s, char *stage)
{
	char	   *buf = stage;
	SiftVkJob	job;
	SiftVkResult res;
	SiftVkStatus st;
	uint64		acc,
				cand;

	if (s->job.wire_bytes > SIFT_GPU_STAGE_BYTES)
	{
		const uint64 wire_max = Min((uint64) MaxAllocSize, s->job.host_budget > 0 ? Max(s->job.host_budget, SIFT_VK_HOST_MIN_BYTES) : SIFT_VK_HOST_MAX_BYTES);

		if (s->job.wire_bytes > wire_max)
		{
			s->status = SIFT_VK_FAIL;
			strlcpy(s->error, "the job exceeds the wire transfer limit", sizeof(s->error));
			return;
		}
		buf = palloc(s->job.wire_bytes);
		memcpy(buf, stage, SIFT_GPU_STAGE_BYTES);
		for (uint64 off = SIFT_GPU_STAGE_BYTES; off < s->job.wire_bytes;)
		{
			uint64		n = Min(s->job.wire_bytes - off, SIFT_GPU_STAGE_BYTES);

			if (!sift_gpu_slot_req_page(s, w->gen))
				return;
			memcpy(buf + off, stage, n);
			off += n;
		}
	}
	job = wire_unpack(buf, &s->job);
	st = sift_vk_run(w->seat.vk, &job, worker_cancelled, &res);
	acc = (uint64) res.acc_words * 8;
	cand = (uint64) res.ncand * 16;

	s->acc_bytes = acc;
	s->cand_bytes = cand;
	s->res = res;
	s->status = st;
	if (sift_gpu_result_has_data(st))
	{
		const void *data[] = {res.acc, res.cand, res.retry};
		const uint64 bytes[] = {acc, cand, (uint64) res.retry_words * 8};
		uint64		left = acc + cand + bytes[2], used = 0;

		for (int i = 0; i < lengthof(data); i++)
			for (uint64 off = 0; off < bytes[i];)
			{
				uint64 n = Min(bytes[i] - off, SIFT_GPU_STAGE_BYTES - used);

				memcpy(stage + used, (const char *) data[i] + off, n);
				off += n;
				left -= n;
				used += n;
				if (used == SIFT_GPU_STAGE_BYTES && left)
				{
					if (!sift_gpu_slot_page(s, w->gen))
						return;
					used = 0;
				}
			}
	}
	else if (st != SIFT_VK_PROG_ERROR && st != SIFT_GPU_NEED_BYTES)
		strlcpy(s->error, sift_vk_error(w->seat.vk), sizeof(s->error));
}

/* MEM[MEM-VK-01]: gpu worker jobcx ("sift gpu job" made for each job and deleted when it ends, so none is live while the worker waits or exits idle: the leak gate of leak_test.c finds nothing) */
static void
serve(WorkerState *w, SiftGpuSlot *s, uint32 gen, char *stage)
{
	MemoryContext old = MemoryContextSwitchTo(w->basecx);

	w->jobcx = sift_mem_allocset_create(w->basecx, "sift gpu job");
	MemoryContextSwitchTo(w->jobcx);
	w->cur = s;
	w->gen = gen;
	s->error[0] = '\0';
	s->res = (SiftVkResult) {0};
	SIFT_PG_TRY_QUIET();
	{
		char		err[160];

		if (!worker_follow(w, s, err, sizeof(err)))
		{
			s->status = SIFT_VK_FAIL;
			strlcpy(s->error, err, sizeof(s->error));
		}
		else if (s->kind == SIFT_GPU_REQ_RESIDENT)
			serve_resident(w, s, stage);
		else
			serve_run(w, s, stage);
	}
	SIFT_PG_CATCH_QUIET();
	{
		ErrorData  *ed;

		MemoryContextSwitchTo(w->jobcx);
		ed = CopyErrorData();
		FlushErrorState();
		(void) sift_gpu_slot_move(s, gen, SIFT_GPU_S_REQ_PAGE, SIFT_GPU_S_RUNNING);
		(void) sift_gpu_slot_move(s, gen, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING);
		s->status = SIFT_VK_FAIL;
		strlcpy(s->error, ed->message, sizeof(s->error));
		if (!sift_gpu_slot_cancelled(s, gen))
			ereport(LOG, (errmsg("sift: GPU worker: %s", ed->message)));
	}
	SIFT_PG_END_TRY_QUIET();
	MemoryContextSwitchTo(old);
	sift_mem_release_os(MemoryContextMemAllocated(w->jobcx, true));
	MemoryContextDelete(w->jobcx);
	w->jobcx = NULL;
	w->cur = NULL;
	sift_gpu_slot_finish(s, gen, SIFT_GPU_S_RUNNING);
}

/* The worker idle: the device is closed with its buffers, cache and compiled kernels (the next job opens it again: what the driver keeps of a device grows with the kernels it ran), the pages of the free staging areas leave this process, and the heap goes back to the system */
static void
worker_idle_release(WorkerState *w)
{
	const Size	page = sysconf(_SC_PAGESIZE);

	sift_vk_seat_close(&w->seat);
	for (int i = 0; i < SIFT_GPU_SLOTS; i++)
		if (sift_gpu_slot_state(sift_gpu_slot_read(&w->shm->slot[i])) == SIFT_GPU_S_FREE)
			(void) madvise((void *) TYPEALIGN(page, sift_gpu_stage(w->shm, i)), SIFT_GPU_STAGE_BYTES - page, MADV_DONTNEED);
	sift_mem_trim_os();
}

static void
worker_loop(WorkerState *w, const WorkerExtra *extra)
{
	SiftGpuShm *shm = w->shm;
	TimestampTz last_job = GetCurrentTimestamp();
	bool		released = false;
	char		err[160];

	if (!worker_open(w, extra->device, extra->software, (uint64) extra->cache_mb << 20, err, sizeof(err)))
	{
		strlcpy(shm->last_error, err, sizeof(shm->last_error));
		pg_atomic_write_u64(&shm->failed_at_us, (uint64) GetCurrentTimestamp());
		(void) worker_settle(shm, SIFT_GPU_W_FAILED);
		return;
	}
	if (!worker_settle(shm, SIFT_GPU_W_READY))
	{
		sift_vk_seat_close(&w->seat);
		return;
	}
	for (;;)
	{
		bool		did = false;

		ResetLatch(MyLatch);
		heartbeat(shm);
		for (int i = 0; i < SIFT_GPU_SLOTS; i++)
		{
			SiftGpuSlot *s = &shm->slot[i];
			const uint32 gen = sift_gpu_slot_gen(sift_gpu_slot_read(s));

			if (!sift_gpu_slot_move(s, gen, SIFT_GPU_S_SUBMITTED, SIFT_GPU_S_RUNNING))
				continue;
			did = true;
			if (sift_gpu_slot_cancelled(s, gen))
				(void) sift_gpu_slot_move(s, gen, SIFT_GPU_S_RUNNING, SIFT_GPU_S_FREE);
			else
				serve(w, s, gen, sift_gpu_stage(shm, i));
		}
		CHECK_FOR_INTERRUPTS();
		if (did)
		{
			last_job = GetCurrentTimestamp();
			released = false;
		}
		else if (GetCurrentTimestamp() - last_job > SIFT_GPU_IDLE_US)
			break;
		else
		{
			if (!released && GetCurrentTimestamp() - last_job > SIFT_GPU_RELEASE_US)
			{
				worker_idle_release(w);
				released = true;
			}
			(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, 1000, PG_WAIT_EXTENSION);
		}
	}
	sift_vk_seat_close(&w->seat);
}

void
sift_gpu_worker_main(pg_attribute_unused() Datum main_arg)
{
	WorkerState w = {0};
	WorkerExtra extra;

	memcpy(&extra, MyBgworkerEntry->bgw_extra, sizeof(extra));
	pqsignal(SIGTERM, die);
	BackgroundWorkerUnblockSignals();
	w.shm = attach_shm();
	if (w.shm == NULL)
		proc_exit(1);
	w.basecx = CurrentMemoryContext;
	worker = &w;
	if (!worker_claim(w.shm))
		proc_exit(0);
	sift_shm_register_before_exit(worker_exit, PointerGetDatum(w.shm));
	w.shm->worker_procno = MyProcNumber;
	heartbeat(w.shm);
	worker_loop(&w, &extra);
	proc_exit(0);
}

/* ---- a backend ---- */

struct SiftGpuConn
{
	SiftGpuShm *shm;			/* NULL: the device is the backend's own */
	SiftVk	   *vk;
	SiftVkCaps	caps;
	char		error[200];
	/* MEM[MEM-VK-10]: GPU client result context rcx (the copy of a result, at most the staging area of 4MiB; the heap goes back to the system when the connection closes) */
	MemoryContext rcx;
};

/* A start that no worker took up goes back to STOPPED: once a worker holds the pid, the state is the worker's */
static bool
abandon_start(SiftGpuShm *shm)
{
	uint32		st = SIFT_GPU_W_STARTING;

	return !sift_gpu_worker_alive(shm) && pg_atomic_compare_exchange_u32(&shm->worker_state, &st, SIFT_GPU_W_STOPPED);
}

static bool
register_worker(SiftGpuShm *shm)
{
	BackgroundWorker bw = {0};
	BackgroundWorkerHandle *handle;
	WorkerExtra extra = {.cache_mb = (uint32) sift_gpu_cache_mb,.software = sift_gpu_mode == SIFT_GPU_ON};
	pid_t		pid;
	bool		started;

	strlcpy(extra.device, sift_gpu_device, sizeof(extra.device));
	bw.bgw_flags = BGWORKER_SHMEM_ACCESS;
	bw.bgw_start_time = BgWorkerStart_ConsistentState;
	bw.bgw_restart_time = BGW_NEVER_RESTART;
	bw.bgw_notify_pid = MyProcPid;
	snprintf(bw.bgw_library_name, BGW_MAXLEN, "pg_sift");
	snprintf(bw.bgw_function_name, BGW_MAXLEN, "sift_gpu_worker_main");
	snprintf(bw.bgw_name, BGW_MAXLEN, "sift gpu worker");
	snprintf(bw.bgw_type, BGW_MAXLEN, "sift gpu");
	memcpy(bw.bgw_extra, &extra, sizeof(extra));
	PG_TRY();
	{
		started = RegisterDynamicBackgroundWorker(&bw, &handle) && WaitForBackgroundWorkerStartup(handle, &pid) == BGWH_STARTED;
	}
	PG_CATCH();
	{
		(void) abandon_start(shm);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (!started && abandon_start(shm))
		strlcpy(shm->last_error, "no background worker could be started (max_worker_processes)", sizeof(shm->last_error));
	return started;
}

/* True when the worker is up and ready; else why not. The first backend that finds none registers it and waits for its device to open */
static bool
ensure_worker(SiftGpuShm *shm, const char **why)
{
	for (int waited = 0; waited <= START_WAIT_MS;)
	{
		uint32		st = pg_atomic_read_u32(&shm->worker_state);

		pg_read_barrier();
		if (st == SIFT_GPU_W_READY && sift_gpu_worker_fresh(shm))
			return true;
		if (st == SIFT_GPU_W_FAILED && (uint64) GetCurrentTimestamp() - pg_atomic_read_u64(&shm->failed_at_us) < (uint64) FAILED_RETRY_US)
		{
			*why = shm->last_error;
			return false;
		}
		if (st != SIFT_GPU_W_STARTING && st != SIFT_GPU_W_STOPPING && pg_atomic_compare_exchange_u32(&shm->worker_state, &st, SIFT_GPU_W_STARTING))
		{
			if (!register_worker(shm))
			{
				*why = shm->last_error;
				return false;
			}
			continue;
		}
		(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, WAIT_SLICE_MS, PG_WAIT_EXTENSION);
		ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
		waited += WAIT_SLICE_MS;
	}
	(void) abandon_start(shm);
	*why = shm->last_error[0] ? shm->last_error : "the GPU worker did not start in time";
	return false;
}

/*
 * Whether the host has a device that sift.gpu = auto may use, asked once by the backend for each value of sift.gpu_device. A host with none (no loader, no driver, a software device only) has none for
 * every query: the first backend that finds a table of the worker does not ask (a worker of the server saw a device), and where there is no table, a headless host makes none (16 MiB of shared memory
 * and a worker that fails to open its device again every FAILED_RETRY_US).
 */
static bool
host_has_device(const char **why)
{
	static struct
	{
		bool		probed,
					found;
		char		device[NAMEDATALEN];
		char		why[160];
	}			host;
	SiftVkDevInfo devs[16];
	int			chosen = -1;

	if (!host.probed || strcmp(host.device, sift_gpu_device) != 0)
	{
		const int	n = sift_vk_list_devices(devs, lengthof(devs), &chosen, sift_gpu_device, false, host.why, sizeof(host.why));

		if (n >= 0 && chosen < 0)
			strlcpy(host.why, "no Vulkan device that sift.gpu = auto may use", sizeof(host.why));
		host.found = chosen >= 0;
		host.probed = true;
		strlcpy(host.device, sift_gpu_device, sizeof(host.device));
	}
	*why = host.why;
	return host.found;
}

SiftGpuConn *
sift_gpu_conn_open(bool allow_local, const char **why)
{
	SiftGpuShm *shm;
	SiftGpuConn *c;

	if (sift_gpu_mode == SIFT_GPU_AUTO && sift_dsm_find(SIFT_GPU_SHM_NAME, NULL) == NULL && !host_has_device(why))
		return NULL;
	shm = attach_shm();
	c = palloc0(sizeof(SiftGpuConn));
	if (shm != NULL && ensure_worker(shm, why))
	{
		c->shm = shm;
		caps_read(shm, &c->caps);
	}
	else if (allow_local && (c->vk = sift_gpu_local_open(why)) != NULL)
		c->caps = *sift_vk_caps(c->vk);
	else
	{
		pfree(c);
		return NULL;
	}
	c->rcx = sift_mem_allocset_create(CurrentMemoryContext, "sift gpu result");
	return c;
}

void
sift_gpu_conn_close(SiftGpuConn *c)
{
	if (c == NULL)
		return;
	sift_mem_release_os(MemoryContextMemAllocated(c->rcx, true));
	MemoryContextDelete(c->rcx);
	pfree(c);
}

const SiftVkCaps *
sift_gpu_conn_caps(const SiftGpuConn *c)
{
	return &c->caps;
}

bool
sift_gpu_conn_shared(const SiftGpuConn *c)
{
	return c->shm != NULL;
}

uint64
sift_gpu_conn_batch_bytes(const SiftGpuConn *c)
{
	return c->shm != NULL ? SIFT_GPU_STAGE_BYTES : SIFT_GPU_LOCAL_BATCH_BYTES;
}

const char *
sift_gpu_conn_error(const SiftGpuConn *c)
{
	return c->shm != NULL ? c->error : sift_vk_error(c->vk);
}

/* Submits what the caller put in slot i and waits for the answer; the slot is the caller's again when this returns true */
static bool
submit(SiftGpuConn *c, int i, uint32 gen)
{
	SiftGpuShm *shm = c->shm;
	SiftGpuSlot *s = &shm->slot[i];

	sift_gpu_slot_set(s, gen, SIFT_GPU_S_SUBMITTED);
	SetLatch(&GetPGProcByNumber(shm->worker_procno)->procLatch);
	if (sift_gpu_slot_wait(shm, s, gen) != SIFT_GPU_S_FREE)
		return true;
	snprintf(c->error, sizeof(c->error), "the GPU worker is gone");
	sift_gpu_slot_abandon(shm, s, gen);
	return false;
}

static void
fill_request(SiftGpuSlot *s, uint32 kind)
{
	s->kind = kind;
	s->cache_mb = (uint32) sift_gpu_cache_mb;
	s->software = sift_gpu_mode == SIFT_GPU_ON;
	strlcpy(s->device, sift_gpu_device, sizeof(s->device));
}

static bool
submit_paged(SiftGpuConn *c, int i, uint32 gen, const SiftVkJob *job)
{
	SiftGpuShm *shm = c->shm;
	SiftGpuSlot *s = &shm->slot[i];
	char	   *stage = sift_gpu_stage(shm, i);
	uint64		total = s->job.wire_bytes;
	uint64		off = Min(total, SIFT_GPU_STAGE_BYTES);

	sift_gpu_wire_pack_slice(stage, 0, off, &s->job, job);
	sift_gpu_slot_set(s, gen, SIFT_GPU_S_SUBMITTED);
	SetLatch(&GetPGProcByNumber(shm->worker_procno)->procLatch);
	for (;;)
	{
		SiftGpuSlotState st = sift_gpu_slot_wait(shm, s, gen);

		if (st == SIFT_GPU_S_FREE)
		{
			snprintf(c->error, sizeof(c->error), "the GPU worker is gone");
			return false;
		}
		if (st != SIFT_GPU_S_REQ_PAGE)
			return true;
		if (off >= total)
		{
			snprintf(c->error, sizeof(c->error), "the GPU worker asked for a page past the end of the job");
			return false;
		}
		{
			uint64		n = Min(total - off, SIFT_GPU_STAGE_BYTES);

			sift_gpu_wire_pack_slice(stage, off, off + n, &s->job, job);
			off += n;
		}
		if (!sift_gpu_slot_move(s, gen, SIFT_GPU_S_REQ_PAGE, SIFT_GPU_S_RUNNING))
		{
			snprintf(c->error, sizeof(c->error), "the GPU worker dropped the job while it was paged");
			return false;
		}
		SetLatch(&GetPGProcByNumber(shm->worker_procno)->procLatch);
	}
}

static SiftVkStatus
remote_run_impl(SiftGpuConn *c, const SiftVkJob *job, SiftVkResult *res, SiftGpuResSink sink, void *arg)
{
	SiftGpuShm *shm = c->shm;
	uint32		gen;
	int			i = sift_gpu_slot_claim(shm, &gen);
	SiftGpuSlot *s;
	char	   *stage;
	bool		answered;
	volatile SiftVkStatus st = SIFT_VK_LOST;

	memset(res, 0, sizeof(*res));
	if (i < 0)
	{
		snprintf(c->error, sizeof(c->error), "every slot of the GPU worker is busy");
		return SIFT_VK_FAIL;
	}
	s = &shm->slot[i];
	stage = sift_gpu_stage(shm, i);
	fill_request(s, SIFT_GPU_REQ_RUN);
	sift_gpu_wire_layout(&s->job, job);
	if (s->job.wire_bytes > MaxAllocSize)
	{
		snprintf(c->error, sizeof(c->error), "the job exceeds the wire transfer limit");
		sift_gpu_slot_set(s, gen, SIFT_GPU_S_FREE);
		return SIFT_VK_FAIL;
	}
	PG_TRY();
	{
		answered = submit_paged(c, i, gen, job);
		if (answered)
		{
			MemoryContextReset(c->rcx);
			if (sift_gpu_result_has_data(s->status))
			{
				const uint64 res_bytes = s->acc_bytes + s->cand_bytes + (uint64) s->res.retry_words * 8;

				if (sink == NULL && job->host_budget > 0 && res_bytes > job->host_budget)
				{
					st = SIFT_VK_FAIL;
					snprintf(c->error, sizeof(c->error), "the device result exceeds the host memory budget");
					answered = false;
				}
				else
					answered = sink != NULL ? sift_gpu_slot_stream(shm, s, gen, stage, res, sink, arg)
						: sift_gpu_slot_result(shm, s, gen, stage, c->rcx, res);
			}
			else
			{
				*res = s->res;
				res->acc = res->cand = NULL;
				res->retry = NULL;
			}
		}
		if (answered)
		{
			st = (SiftVkStatus) s->status;
			if (!sift_gpu_result_has_data(st))
				snprintf(c->error, sizeof(c->error), "%s", s->error);
			sift_gpu_slot_set(s, gen, SIFT_GPU_S_FREE);
		}
		else
			sift_gpu_slot_abandon(shm, s, gen);
	}
	PG_CATCH();
	{
		sift_gpu_slot_abandon(shm, s, gen);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return st;
}

static SiftVkStatus
remote_run(SiftGpuConn *c, const SiftVkJob *job, SiftVkResult *res)
{
	return remote_run_impl(c, job, res, NULL, NULL);
}

SiftVkStatus
sift_gpu_conn_run(SiftGpuConn *c, const SiftVkJob *job, SiftVkResult *res)
{
	SiftVkStatus st;

	if (c->shm != NULL)
		return remote_run(c, job, res);
	st = sift_vk_run(c->vk, job, query_cancelled, res);
	if (st == SIFT_VK_CANCELLED)
		CHECK_FOR_INTERRUPTS();
	return st;
}

SiftVkStatus
sift_gpu_conn_run_stream(SiftGpuConn *c, const SiftVkJob *job, SiftVkResult *res, SiftGpuResSink sink, void *arg)
{
	SiftVkStatus st;

	if (c->shm != NULL)
		return remote_run_impl(c, job, res, sink, arg);
	st = sift_vk_run(c->vk, job, query_cancelled, res);
	if (st == SIFT_VK_CANCELLED)
		CHECK_FOR_INTERRUPTS();
	if (sink != NULL && sift_gpu_result_has_data(st))
		sift_gpu_result_feed(job, res, sink, arg);
	return st;
}

/* Which of the m keys the worker holds, asked through a slot; none when no slot is free */
static void
resident_remote(SiftGpuConn *c, uint64 tables, const SiftVkKey *keys, uint32 m, uint8 *out)
{
	SiftGpuShm *shm = c->shm;
	uint32		gen;
	int			i = sift_gpu_slot_claim(shm, &gen);
	SiftGpuSlot *s;
	char	   *stage;

	memset(out, 0, m);
	if (i < 0)
		return;
	s = &shm->slot[i];
	stage = sift_gpu_stage(shm, i);
	fill_request(s, SIFT_GPU_REQ_RESIDENT);
	s->nkeys = m;
	s->tables = tables;
	memcpy(stage, keys, (Size) m * sizeof(SiftVkKey));
	PG_TRY();
	{
		if (submit(c, i, gen))
		{
			if (s->status == SIFT_VK_OK)
				memcpy(out, stage + ALIGN8((Size) m * sizeof(SiftVkKey)), m);
			sift_gpu_slot_set(s, gen, SIFT_GPU_S_FREE);
		}
	}
	PG_CATCH();
	{
		sift_gpu_slot_abandon(shm, s, gen);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

void
sift_gpu_conn_resident(SiftGpuConn *c, uint64 tables, const SiftVkKey *keys, uint32 n, uint8 *resident)
{
	uint32		per = (uint32) (SIFT_GPU_STAGE_BYTES / (sizeof(SiftVkKey) + 8));

	if (c->shm == NULL && !sift_vk_fit_cache(c->vk, tables))
		return;
	for (uint32 from = 0; from < n; from += per)
		if (c->shm != NULL)
			resident_remote(c, tables, keys + from, Min(per, n - from), resident + from);
		else
			sift_vk_resident_batch(c->vk, keys + from, Min(per, n - from), resident + from);
}

#endif							/* SIFT_VULKAN */
