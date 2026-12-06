/*
 * agg/gpu/slot.c - the slots of the GPU worker, each move of one on its generation (agg/gpu/slot.h).
 */
#include "postgres.h"

#include <errno.h>
#include <signal.h>

#include "miscadmin.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "utils/memutils.h"
#include "utils/timestamp.h"
#include "utils/wait_event.h"

#include "agg/gpu/slot.h"
#include "agg/vk/layout.h"

StaticAssertDecl(SIFT_VK_OP_WORDS * 4 == 32, "wire job overhead matches SIFT_VK_OP_WORDS");
StaticAssertDecl(sizeof(SiftGpuWireGran) == 80, "wire granule size matches budget");
StaticAssertDecl(sizeof(SiftGpuWireChunk) == 88, "wire chunk size matches budget");

#define WAIT_SLICE_MS			5
/* A backend that finds every slot busy waits this long, then gives its job to the CPU: a slot is held for a whole job, often longer */
#define SLOT_WAIT_MS			20

bool
sift_gpu_worker_alive(const SiftGpuShm *shm)
{
	uint32		pid = pg_atomic_read_u32((pg_atomic_uint32 *) &shm->worker_pid);

	return pid != 0 && (kill((pid_t) pid, 0) == 0 || errno != ESRCH);
}

bool
sift_gpu_worker_fresh(SiftGpuShm *shm)
{
	return (uint64) GetCurrentTimestamp() - pg_atomic_read_u64(&shm->heartbeat_us) < (uint64) SIFT_GPU_STALE_US || sift_gpu_worker_alive(shm);
}

bool
sift_gpu_slot_move(SiftGpuSlot *s, uint32 gen, SiftGpuSlotState from, SiftGpuSlotState to)
{
	uint64		w = sift_gpu_slot_word(gen, from);

	return pg_atomic_compare_exchange_u64(&s->word, &w, sift_gpu_slot_word(gen, to));
}

void
sift_gpu_slot_set(SiftGpuSlot *s, uint32 gen, SiftGpuSlotState st)
{
	pg_write_barrier();
	pg_atomic_write_u64(&s->word, sift_gpu_slot_word(gen, st));
}

/* The owner is read while the slot is still the worker's: once DONE is out, the owner may free the slot and another backend claim it and write its own */
void
sift_gpu_slot_finish(SiftGpuSlot *s, uint32 gen, SiftGpuSlotState from)
{
	const ProcNumber owner = s->owner_procno;

	if (!sift_gpu_slot_move(s, gen, from, SIFT_GPU_S_DONE))
		return;
	SetLatch(&GetPGProcByNumber(owner)->procLatch);
	if (sift_gpu_slot_cancelled(s, gen))
		(void) sift_gpu_slot_move(s, gen, SIFT_GPU_S_DONE, SIFT_GPU_S_FREE);
}

/* The owner of (gen) has exited: owner_gen says the pid is the one of that generation, not of the owner before it */
static bool
owner_gone(const SiftGpuSlot *s, uint32 gen)
{
	int32		pid;

	pg_read_barrier();
	if (s->owner_gen != gen)
		return false;
	pg_read_barrier();
	pid = s->owner_pid;
	return pid != 0 && kill((pid_t) pid, 0) != 0 && errno == ESRCH;
}

static bool
try_claim(SiftGpuSlot *s, uint32 *gen)
{
	uint64		w = sift_gpu_slot_read(s);
	SiftGpuSlotState st = sift_gpu_slot_state(w);

	if ((st == SIFT_GPU_S_CLAIMED || st == SIFT_GPU_S_DONE) && owner_gone(s, sift_gpu_slot_gen(w)))
		(void) sift_gpu_slot_move(s, sift_gpu_slot_gen(w), st, SIFT_GPU_S_FREE);
	w = sift_gpu_slot_word(sift_gpu_slot_gen(w), SIFT_GPU_S_FREE);
	*gen = sift_gpu_slot_gen(w) + 1 == 0 ? 1 : sift_gpu_slot_gen(w) + 1;
	if (!pg_atomic_compare_exchange_u64(&s->word, &w, sift_gpu_slot_word(*gen, SIFT_GPU_S_CLAIMED)))
		return false;
	s->owner_pid = MyProcPid;
	s->owner_procno = MyProcNumber;
	pg_write_barrier();
	s->owner_gen = *gen;
	return true;
}

int
sift_gpu_slot_claim(SiftGpuShm *shm, uint32 *gen)
{
	for (int waited = 0; waited < SLOT_WAIT_MS; waited += WAIT_SLICE_MS)
	{
		for (int i = 0; i < SIFT_GPU_SLOTS; i++)
			if (try_claim(&shm->slot[i], gen))
				return i;
		(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, WAIT_SLICE_MS, PG_WAIT_EXTENSION);
		ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
	}
	return -1;
}

SiftGpuSlotState
sift_gpu_slot_wait(SiftGpuShm *shm, SiftGpuSlot *s, uint32 gen)
{
	for (;;)
	{
		uint64 word = sift_gpu_slot_read(s);
		SiftGpuSlotState st = sift_gpu_slot_state(word);

		if (sift_gpu_slot_gen(word) == gen && (st == SIFT_GPU_S_REQ_PAGE || st == SIFT_GPU_S_PAGE || st == SIFT_GPU_S_DONE))
		{
			pg_read_barrier();
			return st;
		}
		if (pg_atomic_read_u32(&shm->worker_state) != SIFT_GPU_W_READY || !sift_gpu_worker_fresh(shm))
			return SIFT_GPU_S_FREE;
		(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, WAIT_SLICE_MS, PG_WAIT_EXTENSION);
		ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
	}
}

static bool
slot_handoff(SiftGpuSlot *s, uint32 gen, SiftGpuSlotState st)
{
	sift_gpu_slot_set(s, gen, st);
	SetLatch(&GetPGProcByNumber(s->owner_procno)->procLatch);
	for (;;)
	{
		ResetLatch(MyLatch);
		if (sift_gpu_slot_cancelled(s, gen) || owner_gone(s, gen))
		{
			pg_atomic_write_u32(&s->cancelled, gen);
			sift_gpu_slot_set(s, gen, SIFT_GPU_S_RUNNING);
			return false;
		}
		if (sift_gpu_slot_read(s) == sift_gpu_slot_word(gen, SIFT_GPU_S_RUNNING))
			return true;
		(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, WAIT_SLICE_MS, PG_WAIT_EXTENSION);
		CHECK_FOR_INTERRUPTS();
	}
}

bool
sift_gpu_slot_page(SiftGpuSlot *s, uint32 gen)
{
	return slot_handoff(s, gen, SIFT_GPU_S_PAGE);
}

bool
sift_gpu_slot_req_page(SiftGpuSlot *s, uint32 gen)
{
	return slot_handoff(s, gen, SIFT_GPU_S_REQ_PAGE);
}

static uint32
acc_rec_bytes(SiftVkMode mode, uint32 naggs, uint32 rec_words)
{
	if (rec_words > 0)
		return rec_words * 8;
	if (mode == SIFT_VK_DENSE || mode == SIFT_VK_UNGROUPED)
		return (1 + 3 * naggs) * 8;
	return 8;
}

typedef struct StreamPart
{
	SiftGpuResPart kind;
	uint64		total;
	uint64		rec_idx;
	uint32		rec_bytes;
	uint32		carry;
	int64		spill[SIFT_VK_RETRY_WORDS];
} StreamPart;

static void
stream_part_feed(StreamPart *sp, const char *src, uint64 len, SiftGpuResSink sink, void *arg)
{
	char	   *spill = (char *) sp->spill;

	if (sp->carry > 0)
	{
		uint32		take = (uint32) Min(len, sp->rec_bytes - sp->carry);

		memcpy(spill + sp->carry, src, take);
		sp->carry += take;
		src += take;
		len -= take;
		if (sp->carry == sp->rec_bytes)
		{
			sink(sp->kind, spill, 1, sp->rec_idx++, arg);
			sp->carry = 0;
		}
	}
	if (len >= sp->rec_bytes)
	{
		uint32		nrec = (uint32) (len / sp->rec_bytes);
		uint64		nbytes = (uint64) nrec * sp->rec_bytes;

		sink(sp->kind, src, nrec, sp->rec_idx, arg);
		sp->rec_idx += nrec;
		src += nbytes;
		len -= nbytes;
	}
	if (len > 0)
	{
		memcpy(spill, src, len);
		sp->carry = (uint32) len;
	}
}

bool
sift_gpu_slot_stream(SiftGpuShm *shm, SiftGpuSlot *s, uint32 gen, const char *stage, SiftVkResult *res, SiftGpuResSink sink, void *arg)
{
	StreamPart	parts[3] = {
		{.kind = SIFT_GPU_PART_ACC, .total = s->acc_bytes, .rec_bytes = acc_rec_bytes(s->job.mode, s->job.naggs, s->res.rec_words)},
		{.kind = SIFT_GPU_PART_CAND, .total = s->cand_bytes, .rec_bytes = 16},
		{.kind = SIFT_GPU_PART_RETRY, .total = (uint64) s->res.retry_words * 8, .rec_bytes = SIFT_VK_RETRY_WORDS * 8}
	};
	uint64		bytes = parts[0].total + parts[1].total + parts[2].total;
	uint64		part_rem = parts[0].total;
	int			pi = 0;

	for (int i = 0; i < 3; i++)
		if (parts[i].rec_bytes == 0 || parts[i].rec_bytes > sizeof(parts[i].spill) || parts[i].total % parts[i].rec_bytes != 0)
			parts[i].rec_bytes = 1;
	*res = s->res;
	res->acc = NULL;
	res->cand = NULL;
	res->retry = NULL;
	for (uint64 off = 0; off < bytes;)
	{
		uint64		n = Min(bytes - off, SIFT_GPU_STAGE_BYTES);
		uint64		pos = 0;

		while (pos < n && pi < 3)
		{
			uint64		chunk;

			if (part_rem == 0)
			{
				if (++pi < 3)
					part_rem = parts[pi].total;
				continue;
			}
			chunk = Min(n - pos, part_rem);
			if (sink != NULL)
				stream_part_feed(&parts[pi], stage + pos, chunk, sink, arg);
			pos += chunk;
			part_rem -= chunk;
		}
		off += n;
		if (off < bytes)
		{
			if (!sift_gpu_slot_move(s, gen, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING))
				return false;
			SetLatch(&GetPGProcByNumber(shm->worker_procno)->procLatch);
			if (sift_gpu_slot_wait(shm, s, gen) == SIFT_GPU_S_FREE || !sift_gpu_result_has_data(s->status))
				return false;
		}
	}
	return true;
}

void
sift_gpu_result_feed(const SiftVkJob *job, const SiftVkResult *res, SiftGpuResSink sink, void *arg)
{
	if (res->acc != NULL && res->acc_words > 0)
	{
		uint32		rb = acc_rec_bytes(job->mode, job->naggs, res->rec_words);
		uint64		bytes = (uint64) res->acc_words * 8;

		sink(SIFT_GPU_PART_ACC, res->acc, (uint32) (bytes / rb), 0, arg);
	}
	if (res->cand != NULL && res->ncand > 0)
		sink(SIFT_GPU_PART_CAND, res->cand, res->ncand, 0, arg);
	if (res->retry != NULL && res->retry_words > 0)
		sink(SIFT_GPU_PART_RETRY, res->retry, res->retry_words / SIFT_VK_RETRY_WORDS, 0, arg);
}

static void
wire_emit(char *stage, uint64 p0, uint64 p1, uint64 *pos, const void *src, uint64 len)
{
	uint64		cur = *pos;
	uint64		end = cur + len;

	*pos = end;
	if (end <= p0 || cur >= p1 || len == 0)
		return;
	{
		uint64		lo = Max(cur, p0);
		uint64		hi = Min(end, p1);

		if (src != NULL)
			memcpy(stage + (lo - p0), (const char *) src + (lo - cur), hi - lo);
		else
			memset(stage + (lo - p0), 0, hi - lo);
	}
}

void
sift_gpu_wire_layout(SiftGpuWireJob *wj, const SiftVkJob *job)
{
	uint64		nchunks = 0,
				ndead = 0,
				data = 0,
				off;

	for (uint32 g = 0; g < job->ngran; g++)
	{
		ndead += job->gran[g].dead != NULL;
		for (uint32 c = 0; c < job->ncols; c++)
		{
			const SiftVkChunk *ch = job->gran[g].col[c];

			nchunks += ch != NULL;
			data += ch != NULL && ch->bytes != NULL ? (uint64) TYPEALIGN(8, (Size) ch->len) : 0;
		}
	}
	wj->chunk_off = 0;
	wj->gran_off = nchunks * sizeof(SiftGpuWireChunk);
	wj->ops_off = wj->gran_off + (uint64) job->ngran * sizeof(SiftGpuWireGran);
	wj->pool_off = wj->ops_off + (uint64) TYPEALIGN(8, (Size) job->nops * SIFT_VK_OP_WORDS * 4);
	off = wj->pool_off + (uint64) TYPEALIGN(8, (Size) job->npool * 4);
	wj->wire_bytes = off + ndead * 1024 + data;
	wj->mode = job->mode;
	wj->ncols = job->ncols;
	wj->ngran = job->ngran;
	wj->nchunks = (uint32) nchunks;
	wj->nops = job->nops;
	wj->npool = job->npool;
	wj->where_slot = job->where_slot;
	wj->nkeys = job->nkeys;
	memcpy(wj->key_reg, job->key_reg, sizeof(wj->key_reg));
	wj->naggs = job->naggs;
	memcpy(wj->agg, job->agg, sizeof(wj->agg));
	memcpy(wj->dense_kmin, job->dense_kmin, sizeof(wj->dense_kmin));
	memcpy(wj->dense_span, job->dense_span, sizeof(wj->dense_span));
	wj->est_groups = job->est_groups;
	wj->tables = job->tables;
	wj->finish = job->finish;
	wj->partial = job->partial;
	wj->topk = job->topk;
	wj->topn_k = job->topn_k;
	wj->topn_desc = job->topn_desc;
	wj->topn_nulls = job->topn_nulls;
	wj->sort_float = job->sort_float;
	wj->sort_reg = job->sort_reg;
	wj->max_cand = job->max_cand;
	wj->host_budget = job->host_budget;
	wj->tab = job->tab;
}

void
sift_gpu_wire_pack_slice(char *stage, uint64 p0, uint64 p1, const SiftGpuWireJob *wj, const SiftVkJob *job)
{
	uint64		ops_bytes = (uint64) job->nops * SIFT_VK_OP_WORDS * 4;
	uint64		pool_bytes = (uint64) job->npool * 4;
	uint64		dead_base = wj->pool_off + (uint64) TYPEALIGN(8, (Size) pool_bytes);
	uint64		ndead = 0,
				data_off,
				dead_off,
				pos = 0;
	uint32		k = 0;

	for (uint32 g = 0; g < job->ngran; g++)
		ndead += job->gran[g].dead != NULL;
	data_off = dead_base + ndead * 1024;
	for (uint32 g = 0; g < job->ngran; g++)
		for (uint32 c = 0; c < job->ncols; c++)
		{
			const SiftVkChunk *ch = job->gran[g].col[c];
			SiftGpuWireChunk wc;

			if (ch == NULL)
				continue;
			wc = (SiftGpuWireChunk) {ch->key, ch->len, ch->enc, ch->flags, ch->nrows, ch->nnonnull, ch->vlen, ch->rawlen, ch->w, ch->base, SIFT_GPU_NOT_THERE};
			if (ch->bytes != NULL)
			{
				wc.data_off = data_off;
				data_off += (uint64) TYPEALIGN(8, (Size) ch->len);
			}
			wire_emit(stage, p0, p1, &pos, &wc, sizeof(wc));
		}
	dead_off = dead_base;
	for (uint32 g = 0; g < job->ngran; g++)
	{
		const SiftVkGranule *sg = &job->gran[g];
		SiftGpuWireGran wg = {.id = sg->id, .nrows = sg->nrows, .dead_off = SIFT_GPU_NOT_THERE};

		if (sg->dead != NULL)
		{
			wg.dead_off = dead_off;
			dead_off += 1024;
		}
		for (uint32 c = 0; c < SIFT_VK_MAXCOLS; c++)
		{
			const SiftVkChunk *ch = c < job->ncols ? sg->col[c] : NULL;

			wg.col[c] = ch == NULL ? UINT32_MAX : k++;
		}
		wire_emit(stage, p0, p1, &pos, &wg, sizeof(wg));
	}
	wire_emit(stage, p0, p1, &pos, job->ops, ops_bytes);
	wire_emit(stage, p0, p1, &pos, NULL, (uint64) TYPEALIGN(8, (Size) ops_bytes) - ops_bytes);
	wire_emit(stage, p0, p1, &pos, job->pool, pool_bytes);
	wire_emit(stage, p0, p1, &pos, NULL, (uint64) TYPEALIGN(8, (Size) pool_bytes) - pool_bytes);
	for (uint32 g = 0; g < job->ngran; g++)
		if (job->gran[g].dead != NULL)
			wire_emit(stage, p0, p1, &pos, job->gran[g].dead, 1024);
	for (uint32 g = 0; g < job->ngran; g++)
		for (uint32 c = 0; c < job->ncols; c++)
		{
			const SiftVkChunk *ch = job->gran[g].col[c];

			if (ch != NULL && ch->bytes != NULL)
			{
				wire_emit(stage, p0, p1, &pos, ch->bytes, ch->len);
				wire_emit(stage, p0, p1, &pos, NULL, (uint64) TYPEALIGN(8, (Size) ch->len) - ch->len);
			}
		}
}

bool
sift_gpu_wire_pack(char *stage, SiftGpuWireJob *wj, const SiftVkJob *job, const char **why)
{
	sift_gpu_wire_layout(wj, job);
	if (wj->wire_bytes > SIFT_GPU_STAGE_BYTES)
	{
		*why = "the job does not fit the staging area of the worker";
		return false;
	}
	sift_gpu_wire_pack_slice(stage, 0, wj->wire_bytes, wj, job);
	return true;
}

bool
sift_gpu_slot_result(SiftGpuShm *shm, SiftGpuSlot *s, uint32 gen, const char *stage, MemoryContext cx, SiftVkResult *res)
{
	uint64 acc = s->acc_bytes, cand = s->cand_bytes;
	uint64 bytes = acc + cand + (uint64) s->res.retry_words * 8;
	char *data = bytes ? MemoryContextAlloc(cx, bytes) : NULL;

	*res = s->res;
	res->acc = acc ? (const int64 *) data : NULL;
	res->cand = cand ? (const int64 *) (data + acc) : NULL;
	res->retry = res->retry_words ? (const uint64 *) (data + acc + cand) : NULL;
	for (uint64 off = 0; off < bytes;)
	{
		uint64 n = Min(bytes - off, SIFT_GPU_STAGE_BYTES);

		memcpy(data + off, stage, n);
		off += n;
		if (off < bytes)
		{
			if (!sift_gpu_slot_move(s, gen, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING))
				return false;
			SetLatch(&GetPGProcByNumber(shm->worker_procno)->procLatch);
			if (sift_gpu_slot_wait(shm, s, gen) == SIFT_GPU_S_FREE || !sift_gpu_result_has_data(s->status))
				return false;
		}
	}
	return true;
}

/*
 * The worker frees a job it takes or finishes after the cancel; the backend frees what the worker will not move again: a slot it never submitted, a job done, a job no live worker took. A
 * RUNNING job is the worker's to free, even of a worker that looks gone (its exit finishes every job it holds).
 */
void
sift_gpu_slot_abandon(SiftGpuShm *shm, SiftGpuSlot *s, uint32 gen)
{
	uint64		w;
	SiftGpuSlotState st;

	(void) pg_atomic_exchange_u32(&s->cancelled, gen);
	w = sift_gpu_slot_read(s);
	st = sift_gpu_slot_state(w);
	if (sift_gpu_slot_gen(w) != gen)
		return;
	if (st == SIFT_GPU_S_CLAIMED || st == SIFT_GPU_S_DONE || (st == SIFT_GPU_S_SUBMITTED && !sift_gpu_worker_alive(shm)))
		(void) sift_gpu_slot_move(s, gen, st, SIFT_GPU_S_FREE);
	else
		SetLatch(&GetPGProcByNumber(shm->worker_procno)->procLatch);
}
