/*
 * shm_combiner.c - the combiner protocol of shm_combiner.h.
 */
#include "core/shm/combiner.h"
#if defined(SIFT_TESTING) && !defined(SIFT_SHM_STANDALONE)
#include "core/shm/dsmreg.h"
extern void sift_test_phase_wait(int phase);
#endif

/* What a leader detached and owes a state, from the first detach to its resolve (n is 0 outside of it), and the pool slot of a parked leader (own): a backend that exits in between resolves them on its way out */
typedef struct CombLead
{
	SiftCombArena arena;
	uint32		own;
	bool		locked;			/* the queue lock is held (apply_unlocked lets it go before the batch) */
	SiftCombQueue *applying;	/* the queue whose batch this backend applies with the lock let go */
	int32		handoff;		/* the procno of the writer woken to lead the requests put back on the stack, -1: none */
	uint32		n;
	uint32		idx[SIFT_COMB_MAX_SLOTS];
	uint32		fin[SIFT_COMB_MAX_SLOTS];
} CombLead;

SIFT_SHM_BACKEND_LOCAL CombLead lead_state = {.own = SIFT_COMB_NONE,.handoff = -1};
SIFT_SHM_BACKEND_LOCAL bool exit_hooked;

/* MEM[MEM-CORE-15]: SHM flat-combiner queue state (caller-owned SHM region) */
void
sift_comb_pool_init(SiftCombPool *pool)
{
	Assert((uintptr_t) pool % PG_CACHE_LINE_SIZE == 0);
	for (uint32 s = 0; s < SIFT_COMB_SHARDS; s++)
		pg_atomic_init_u64(&pool->shard[s].free_mask, UINT64_MAX);
}

void
sift_comb_queue_init(SiftCombQueue *q, int tranche_id)
{
	sift_shm_lock_init(&q->lock, tranche_id);
	pg_atomic_init_u32(&q->wait_head, SIFT_COMB_NONE);
	pg_atomic_init_u32(&q->contend_streak, 0);
	pg_atomic_init_u32(&q->hot_epoch, 0);
	q->appliers = 0;
#if defined(SIFT_TESTING) && !defined(SIFT_SHM_STANDALONE)
	pg_atomic_init_u32(&q->test_gathering, 0);
#endif
}

static inline SiftCombHdr *
slot_at(const SiftCombArena *a, uint32 idx)
{
	return (SiftCombHdr *) (a->slots + (Size) idx * a->stride);
}

static int32
pool_claim(SiftCombPool *pool)
{
	uint32		home = (uint32) sift_shm_my_procno() % SIFT_COMB_SHARDS;

	for (uint32 i = 0; i < SIFT_COMB_SHARDS; i++)
	{
		uint32		shard = (home + i) % SIFT_COMB_SHARDS;
		pg_atomic_uint64 *word = &pool->shard[shard].free_mask;
		uint64		mask = pg_atomic_read_u64(word);

		while (mask != 0)
		{
			int			pos = pg_rightmost_one_pos64(mask);

			if (pg_atomic_compare_exchange_u64(word, &mask, mask & ~(UINT64CONST(1) << pos)))
				return shard * SIFT_COMB_POOL_SLOTS + pos;
		}
	}
	return -1;
}

static void
pool_release(SiftCombPool *pool, uint32 idx)
{
	pg_atomic_fetch_or_u64(&pool->shard[idx / SIFT_COMB_POOL_SLOTS].free_mask, UINT64CONST(1) << (idx % SIFT_COMB_POOL_SLOTS));
}

static uint32
push(SiftCombQueue *q, SiftCombHdr *slot, uint32 idx)
{
	uint32		head = pg_atomic_read_u32(&q->wait_head);

	do
		slot->next = head;
	while (!pg_atomic_compare_exchange_u32(&q->wait_head, &head, idx));
	return head;
}

/* The stack as one exchange, appended to the leader's list oldest first */
static void
detach(const SiftCombArena *a, SiftCombQueue *q, CombLead *ld)
{
	uint32 n = 0;

	Assert(ld->n == 0);
	if (pg_atomic_read_u32(&q->wait_head) == SIFT_COMB_NONE)
		return;
	for (uint32 i = pg_atomic_exchange_u32(&q->wait_head, SIFT_COMB_NONE); i != SIFT_COMB_NONE; i = slot_at(a, i)->next)
	{
		ld->idx[n] = i;
		ld->fin[n++] = SIFT_COMB_RETRY;
	}
	ld->n = n;
	for (uint32 i = 0; i < n / 2; i++)
	{
		uint32 first = ld->idx[i];

		ld->idx[i] = ld->idx[n - 1 - i];
		ld->idx[n - 1 - i] = first;
	}
}

static void
resolve(const SiftCombArena *a, CombLead *ld, uint32 own_idx)
{
	for (uint32 i = 0; i < ld->n; i++)
	{
		SiftCombHdr *hdr = slot_at(a, ld->idx[i]);
		int32		procno = hdr->procno;
		uint32		st = pg_atomic_read_u32(&hdr->state);
		uint32		out = (ld->fin[i] == SIFT_COMB_DONE || st == SIFT_COMB_APPLIED) ? SIFT_COMB_DONE :
						  (ld->fin[i] == SIFT_COMB_WAITING || ld->fin[i] == SIFT_COMB_CANCELLED) ? SIFT_COMB_RETRY : ld->fin[i];

		/* a full barrier: the read of procno and the writes of the batch come before the state that gives the slot back to its writer, who may reuse it */
		pg_atomic_write_membarrier_u32(&hdr->state, out);
		if (ld->idx[i] != own_idx)
			sift_shm_wake(procno);
	}
	ld->n = 0;
	if (ld->handoff >= 0)
		sift_shm_wake(ld->handoff);
	ld->handoff = -1;
}

/*
 * Track queue cooling when no followers waited on entry, without busy-spinning inside q->lock
 * (spinning inside an LWLock burns CPU across 64 cores and blocks unrelated waiters on the lock).
 */
static void
gather(const SiftCombArena *a pg_attribute_unused(), SiftCombQueue *q)
{
#if defined(SIFT_TESTING) && !defined(SIFT_SHM_STANDALONE)
	sift_test_phase_wait(40);	/* phase 40: the queue lock is held, before the batch detaches */
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "l0_shard_gather") != NULL)
	{
		uint32		want = strstr(sift_test_dsm_fail, "l0_shard_gather_2") != NULL ? 2 : 1;

		pg_atomic_write_membarrier_u32(&q->test_gathering, 1);
		for (int i = 0; i < 5000; i++)
		{
			uint32		cnt = 0;

			for (uint32 cur = pg_atomic_read_u32(&q->wait_head); cur != SIFT_COMB_NONE && cnt < want; cur = slot_at(a, cur)->next)
				cnt++;
			if (cnt >= want)
				break;
			pg_usleep(1000);
		}
		pg_atomic_write_u32(&q->test_gathering, 0);
	}
#endif
	if (sift_comb_queue_hot(q) && pg_atomic_read_u32(&q->wait_head) == SIFT_COMB_NONE)
		sift_comb_queue_cool(q);
}

/* The requests detached and not applied yet that are of the group of key, at most max_batch of them, oldest first */
static uint32
select_group(const SiftCombArena *a, CombLead *ld, const SiftCombOps *ops, SiftCombHdr *key, SiftCombHdr **batch, uint32 *sel, uint32 nb)
{
	for (uint32 i = 0; i < ld->n && nb < ops->max_batch; i++)
	{
		SiftCombHdr *s = slot_at(a, ld->idx[i]);

		if (ld->fin[i] == SIFT_COMB_RETRY && (s == key || pg_atomic_read_u32(&s->state) != SIFT_COMB_CANCELLED) && ops->same_group(key, s))
		{
			sel[nb] = i;
			batch[nb++] = s;
		}
	}
	return nb;
}

/*
 * The requests of other groups go back on the stack, oldest at the bottom, still WAITING, and are no longer the leader's to resolve. Where the stack was empty the oldest is told to lead
 * them while the queue lock is held, so that no other leader detaches it before: it is woken once the lock is let go (resolve). While a batch is applied with the lock let go
 * none is told: the leader of that batch hands the stack on when it ends (end_apply)
 */
static void
requeue(const SiftCombArena *a, SiftCombQueue *q, CombLead *ld)
{
	uint32		kept = 0;
	bool		bottom = true;

	for (uint32 i = 0; i < ld->n; i++)
	{
		SiftCombHdr *s = slot_at(a, ld->idx[i]);

		Assert(kept <= i);
		if (ld->fin[i] != SIFT_COMB_RETRY)
		{
			ld->idx[kept] = ld->idx[i];
			ld->fin[kept++] = ld->fin[i];
			continue;
		}
		if (pg_atomic_read_u32(&s->state) == SIFT_COMB_CANCELLED)
		{
			ld->idx[kept] = ld->idx[i];
			ld->fin[kept++] = SIFT_COMB_CANCELLED;
			continue;
		}
		if (push(q, s, ld->idx[i]) == SIFT_COMB_NONE && bottom && q->appliers == 0)
		{
			pg_write_barrier();
			pg_atomic_write_u32(&s->state, SIFT_COMB_LEAD);
			ld->handoff = s->procno;
		}
		bottom = false;
	}
	ld->n = kept;
}

static bool
holds(SiftCombHdr *const *batch, uint32 nb, const SiftCombHdr *key)
{
	for (uint32 b = 0; b < nb; b++)
		if (batch[b] == key)
			return true;
	return false;
}

/* The queue lock let go before the batch is applied, and the writer told to lead the requests put back woken now rather than after the batch */
static void
let_go(SiftCombQueue *q, CombLead *ld)
{
	sift_shm_unlock(&q->lock);
	ld->locked = false;
	if (ld->handoff >= 0)
		sift_shm_wake(ld->handoff);
	ld->handoff = -1;
}

/*
 * A leader applies one batch: the one of its group that holds its own request, so that an error of apply() is always of a batch the leader is in and never undoes a batch of its own
 * already applied. A parked leader whose request another leader detached applies none. The requests it detached besides go back on the stack, the oldest woken to lead them
 */
static void
leader_round(const SiftCombArena *a, SiftCombQueue *q, const SiftCombOps *ops, void *ctx, SiftCombHdr *key, bool key_local)
{
	CombLead   *ld = &lead_state;
	SiftCombHdr *batch[SIFT_COMB_BATCH_MAX] = {key};
	uint32		sel[SIFT_COMB_BATCH_MAX];
	uint32		nb;

	gather(a, q);
	detach(a, q, ld);
	nb = select_group(a, ld, ops, key, batch, sel, key_local ? 1 : 0);
	if (!holds(batch, nb, key))
	{
		requeue(a, q, ld);
		return;
	}
	for (uint32 b = key_local ? 1 : 0; b < nb; b++)
	{
		if (batch[b] == key)
			ld->fin[sel[b]] = SIFT_COMB_WAITING;
		else
		{
			uint32		exp = SIFT_COMB_WAITING;

			if (pg_atomic_compare_exchange_u32(&batch[b]->state, &exp, SIFT_COMB_APPLYING))
				ld->fin[sel[b]] = SIFT_COMB_WAITING;
			else
				ld->fin[sel[b]] = SIFT_COMB_CANCELLED;
		}
	}
	uint32		applied = 0;

	for (uint32 b = 0; b < nb && applied < SIFT_COMB_BATCH_MAX; b++)
		if (batch[b] == key || ld->fin[sel[b]] == SIFT_COMB_WAITING)
			batch[applied++] = batch[b];
	nb = applied;
	if (ops->apply_unlocked)
	{
		q->appliers++;
		ld->applying = q;
	}
	/* what requeue keeps is the batch, each WAITING (RETRY to its writer where apply fails) */
	requeue(a, q, ld);
	if (ops->apply_unlocked)
		let_go(q, ld);
	ops->apply(ctx, batch, nb);
	for (uint32 i = 0; i < ld->n; i++)
		if (ld->fin[i] == SIFT_COMB_WAITING)
			ld->fin[i] = SIFT_COMB_DONE;
}

/* The batch applied with the lock let go is over (or failed): where it was the last one, the requests that parked while it ran go back on the stack, the oldest told to lead them as one batch */
static void
end_apply(const SiftCombArena *a, CombLead *ld)
{
	SiftCombQueue *q = ld->applying;

	if (q == NULL)
		return;
	sift_shm_lock(&q->lock);
	ld->applying = NULL;
	if (--q->appliers == 0)
	{
		detach(a, q, ld);
		requeue(a, q, ld);
	}
	sift_shm_unlock(&q->lock);
	resolve(a, ld, SIFT_COMB_NONE);
}

static void
wait_slot(SiftCombHdr *slot, bool interruptible)
{
	bool		waited = false;
	uint32		st;

	if (!interruptible)
		SIFT_SHM_HOLD_INTERRUPTS();
	while ((st = pg_atomic_read_u32(&slot->state)) == SIFT_COMB_WAITING || st == SIFT_COMB_APPLYING ||
		   st == SIFT_COMB_CANCELLED || st == SIFT_COMB_APPLIED)
	{
		if (interruptible && st == SIFT_COMB_WAITING && sift_shm_interrupts_pending())
		{
			uint32		exp = SIFT_COMB_WAITING;

			(void) pg_atomic_compare_exchange_u32(&slot->state, &exp, SIFT_COMB_CANCELLED);
		}
		sift_shm_wait();
		waited = true;
	}
	pg_read_barrier();
	if (!interruptible)
		SIFT_SHM_RESUME_INTERRUPTS();
	if (waited)
		sift_shm_wait_done();
}

/*
 * A backend that exits (FATAL) while it leads gives the followers it detached the state it has for them (RETRY where it did not apply them), wakes the one it told to lead the requests it put
 * back, and gives its own slot back once the leader that detached it wrote its state
 */
static void
lead_exit(int code, Datum arg)
{
	CombLead   *ld = &lead_state;

	if (ld->n > 0 || ld->handoff >= 0)
		resolve(&ld->arena, ld, ld->own);
	end_apply(&ld->arena, ld);
	if (ld->own != SIFT_COMB_NONE)
	{
		wait_slot(slot_at(&ld->arena, ld->own), false);
		pool_release(ld->arena.pool, ld->own);
		ld->own = SIFT_COMB_NONE;
	}
}

/*
 * The queue lock is held; it is released before the followers are woken (before the batch is applied with apply_unlocked). A parked leader (key_idx its slot) whose apply() fails keeps its slot until it is resolved: an earlier leader may
 * have detached it and write its state still
 */
static void
run_leader(const SiftCombArena *a, SiftCombQueue *q, const SiftCombOps *ops, void *ctx, SiftCombHdr *key, uint32 key_idx)
{
	CombLead   *ld = &lead_state;
	bool		key_local = key_idx == SIFT_COMB_NONE;
#ifndef SIFT_SHM_STANDALONE
	uint32		holdoff = InterruptHoldoffCount - 1;
#endif

	Assert(ops->max_batch >= 1 && ops->max_batch <= SIFT_COMB_BATCH_MAX);
	Assert(q->appliers == 0);
	ld->n = 0;
	ld->handoff = -1;
	ld->arena = *a;
	ld->own = key_idx;
	ld->locked = true;
	SIFT_SHM_TRY();
	{
		leader_round(a, q, ops, ctx, key, key_local);
	}
	SIFT_SHM_CATCH();
	{
#ifndef SIFT_SHM_STANDALONE
		InterruptHoldoffCount = holdoff + ld->locked;
#endif
		if (ld->locked)
		{
			sift_shm_unlock(&q->lock);
			ld->locked = false;
		}
		resolve(a, ld, key_idx);
		end_apply(a, ld);
		if (!key_local)
		{
			wait_slot(key, false);
			pool_release(a->pool, key_idx);
		}
		ld->own = SIFT_COMB_NONE;
		SIFT_SHM_RETHROW();
	}
	SIFT_SHM_END_TRY();
	if (ld->locked)
		sift_shm_unlock(&q->lock);
	ld->locked = false;
	resolve(a, ld, key_idx);
	end_apply(a, ld);
	ld->own = SIFT_COMB_NONE;
}

/* A queue that is hot stays so: its counters are read first and written only when they move, so that the writers that find it contended do not take turns on its line */
static void
note_contention(SiftCombQueue *q)
{
	if (pg_atomic_read_u32(&q->contend_streak) < SIFT_COMB_HOT_STREAK)
		(void) pg_atomic_add_fetch_u32(&q->contend_streak, 1);
	if (pg_atomic_read_u32(&q->contend_streak) >= SIFT_COMB_HOT_STREAK && pg_atomic_read_u32(&q->hot_epoch) != SIFT_COMB_HOT_EPOCHS)
		pg_atomic_write_u32(&q->hot_epoch, SIFT_COMB_HOT_EPOCHS);
}

static void
leader_locked(const SiftCombArena *a, SiftCombQueue *q, const SiftCombOps *ops, void *ctx, SiftCombHdr *req)
{
	run_leader(a, q, ops, ctx, req, SIFT_COMB_NONE);
}

static void
leader_parked(const SiftCombArena *a, SiftCombQueue *q, const SiftCombOps *ops, void *ctx, SiftCombHdr *slot, uint32 idx)
{
	sift_shm_lock(&q->lock);
	if (pg_atomic_read_u32(&slot->state) == SIFT_COMB_WAITING && q->appliers == 0)
		run_leader(a, q, ops, ctx, slot, idx);
	else
	{
		CombLead   *ld = &lead_state;

		if (pg_atomic_read_u32(&slot->state) == SIFT_COMB_CANCELLED && q->appliers == 0)
		{
			ld->n = 0;
			ld->handoff = -1;
			detach(a, q, ld);
			for (uint32 i = 0; i < ld->n; i++)
				if (ld->idx[i] == idx)
					ld->fin[i] = SIFT_COMB_CANCELLED;
			requeue(a, q, ld);
			sift_shm_unlock(&q->lock);
			resolve(a, ld, idx);
		}
		else
			sift_shm_unlock(&q->lock);
	}
	/* an earlier lock holder may have detached this slot and not resolved it yet (it does so without the lock), or a batch is applied: its leader hands the stack on when it ends */
	wait_slot(slot, true);
}

/* Hands off any queued requests when an interrupted writer was told to lead */
static void
cancel_lead(const SiftCombArena *a, SiftCombQueue *q, SiftCombHdr *slot, uint32 idx)
{
	CombLead   *ld = &lead_state;

	sift_shm_lock(&q->lock);
	if (pg_atomic_read_u32(&slot->state) == SIFT_COMB_WAITING && q->appliers == 0)
	{
		ld->n = 0;
		ld->handoff = -1;
		detach(a, q, ld);
		for (uint32 i = 0; i < ld->n; i++)
			if (ld->idx[i] == idx)
				ld->fin[i] = SIFT_COMB_CANCELLED;
		requeue(a, q, ld);
		sift_shm_unlock(&q->lock);
		resolve(a, ld, idx);
	}
	else
	{
		uint32		exp = SIFT_COMB_WAITING;

		(void) pg_atomic_compare_exchange_u32(&slot->state, &exp, SIFT_COMB_CANCELLED);
		sift_shm_unlock(&q->lock);
		wait_slot(slot, false);
	}
}

/* A writer told to lead (LEAD) waits again where a leader resolved its request meanwhile, else it leads it as one that pushed on an empty stack */
static bool
take_lead(SiftCombHdr *slot)
{
	uint32		lead = SIFT_COMB_LEAD;

	return pg_atomic_read_u32(&slot->state) == SIFT_COMB_LEAD && pg_atomic_compare_exchange_u32(&slot->state, &lead, SIFT_COMB_WAITING);
}

/* The request in slot idx, pushed on the stack and applied: its state is DONE, or RETRY where the leader that detached it failed */
static uint32
park(const SiftCombArena *a, SiftCombQueue *q, const SiftCombOps *ops, void *ctx, SiftCombHdr *req, Size used,
	 uint32 idx)
{
	SiftCombHdr *slot = slot_at(a, idx);
	bool		lead;

	memcpy(slot, req, used);
	slot->procno = sift_shm_my_procno();
	slot->result = 0;
	slot->out = 0;
	pg_atomic_write_u32(&slot->state, SIFT_COMB_WAITING);
	pg_write_barrier();
	lead = push(q, slot, idx) == SIFT_COMB_NONE;
	do
	{
		if (lead)
			leader_parked(a, q, ops, ctx, slot, idx);
		else
			wait_slot(slot, true);
		lead = true;
		if (!take_lead(slot))
			break;
		if (sift_shm_interrupts_pending())
		{
			cancel_lead(a, q, slot, idx);
			break;
		}
	} while (true);
	return pg_atomic_read_u32(&slot->state);
}

/* The queue lock, where it is free and no batch of the queue is applied with the lock let go */
static bool
lead_now(SiftCombQueue *q)
{
	if (!sift_shm_lock_try(&q->lock))
		return false;
	if (q->appliers == 0)
		return true;
	sift_shm_unlock(&q->lock);
	return false;
}

/* Acquire the queue lock once no apply_unlocked batch is running on the queue (release before backing off so end_apply can decrement appliers) */
static void
lock_for_lead(SiftCombQueue *q)
{
	uint32		spins = 0;

	for (;;)
	{
		sift_shm_lock(&q->lock);
		if (q->appliers == 0)
			return;
		sift_shm_unlock(&q->lock);
		sift_shm_check_interrupts();
		sift_spin_backoff(&spins);
	}
}

void
sift_comb_submit(const SiftCombArena *a, SiftCombQueue *q, const SiftCombOps *ops, void *ctx, SiftCombHdr *req,
				 Size used)
{
	int32		idx;
	SiftCombHdr *slot;
	uint32		state;

	if (!exit_hooked)
	{
		sift_shm_before_exit(lead_exit);
		exit_hooked = true;
	}
	if (lead_now(q))
	{
		if (pg_atomic_read_u32(&q->contend_streak) != 0)
			pg_atomic_write_u32(&q->contend_streak, 0);
		leader_locked(a, q, ops, ctx, req);
		return;
	}
	note_contention(q);
	if ((idx = pool_claim(a->pool)) < 0)
	{
		lock_for_lead(q);
		leader_locked(a, q, ops, ctx, req);
		return;
	}
	for (int retries = 0;; retries++)
	{
		state = park(a, q, ops, ctx, req, used, idx);
		if (state != SIFT_COMB_RETRY)
			break;
		if (sift_shm_interrupts_pending())
		{
			pool_release(a->pool, idx);
			sift_shm_check_interrupts();
			lock_for_lead(q);
			leader_locked(a, q, ops, ctx, req);
			return;
		}
		if (retries >= SIFT_COMB_MAX_RETRIES)
		{
			pool_release(a->pool, idx);
			lock_for_lead(q);
			leader_locked(a, q, ops, ctx, req);
			return;
		}
		sift_shm_backoff(retries);
	}
	Assert(state == SIFT_COMB_DONE);
	slot = slot_at(a, idx);
	req->result = slot->result;
	req->out = slot->out;
	pool_release(a->pool, idx);
}
