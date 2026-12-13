/*
 * col/f2/build/stage.c - partitioned LZ4 slice staging (spill-only-on-overflow or direct-spill)
 * and per-partition cache-resident loser-tree merge for Format 2 builds.
 */
#include "postgres.h"
#include "core/bounds.h"
#include "core/progress.h"

#include "common/int.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/buffile.h"
#include "storage/fd.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"
#include "utils/memutils.h"

#include "col/f2/build/stage_int.h"
#include "col/f2/build/stream_write.h"
#include "col/f2/uniq/unique.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/range.h"
#include "core/tempfile.h"

#ifdef SIFT_TESTING
static void
stats_add_pool(SiftF2Stage *st, int64 delta)
{
	uint64		cur;
	uint64		peak;

	if (st->stats == NULL)
		return;
	if (delta >= 0)
		cur = pg_atomic_add_fetch_u64(&st->stats->cur_bytes, (uint64) delta);
	else
		cur = pg_atomic_sub_fetch_u64(&st->stats->cur_bytes, (uint64) (-delta));
	peak = pg_atomic_read_u64(&st->stats->peak_bytes);
	while (cur > peak && !pg_atomic_compare_exchange_u64(&st->stats->peak_bytes, &peak, cur))
		;
}

static void
stats_add_spill(SiftF2Stage *st, uint64 bytes, uint64 files, uint64 slices)
{
	if (st->stats == NULL)
		return;
	if (bytes > 0)
		(void) pg_atomic_fetch_add_u64(&st->stats->temp_bytes, bytes);
	if (files > 0)
		(void) pg_atomic_fetch_add_u64(&st->stats->temp_files, files);
	if (slices > 0)
		(void) pg_atomic_fetch_add_u64(&st->stats->spilled_slices, slices);
}
#else
#define stats_add_pool(st, delta)			((void) 0)
#define stats_add_spill(st, b, f, s)		((void) 0)
#endif

static Size
sift_f2_stage_work_cap_mode(Size budget, bool direct_spill)
{
	if (direct_spill)
		return Max((Size) 128 * 1024, Min((Size) 512 << 20, budget - budget / 8));
	return Min(Max((Size) 128 * 1024, Min((Size) 512 << 20, budget / 4)),
			   Max((Size) 128 * 1024, budget / 2));
}

static Size
sift_f2_stage_work_cap(Size budget)
{
	return sift_f2_stage_work_cap_mode(budget, false);
}

Size
sift_f2_stage_pool_cap(Size budget)
{
	Size		work = sift_f2_stage_work_cap(budget);

	return budget > work ? budget - work : budget / 2;
}

/* Every slice goes to a temp file when the pool would hold little of them, but only when temp_file_limit takes all of them: the range planner counted only the overflow */
bool
sift_f2_stage_direct_spill(double est_comp_bytes, Size pool_cap)
{
	return est_comp_bytes > (double) pool_cap * 0.8 && (temp_file_limit < 0 || est_comp_bytes * 1.25 <= (double) temp_file_limit * 1024.0);
}

static void
init_key_spec(SiftF2Stage *st, Relation index)
{
	int			nkeys = IndexRelationGetNumberOfKeyAttributes(index);

	if (!sift_f2_unique_order_matches(index, st->f))
		return;

	st->key_spec = (SiftPartSpec) {
		.ncols = nkeys,.kinds = st->key_kinds,.nsort = nkeys,.sort_cols = st->key_order,.sort_without_tid = true
	};
	memcpy(st->key_spec.sort_flags, st->f->spec.sort_flags, nkeys);
	for (int k = 0; k < nkeys; k++)
	{
		st->key_order[k] = k;
		st->key_kinds[k] = st->f->spec.kinds[st->f->key_cols[k]];
	}
}

/* Leave the writer a quarter of the stage and the codec and read-ahead an eighth each.
 * Size both the first runs and the reducer's chunks for a pair of decoded inputs. */
static int
epoch_window_rows(const SiftPartSpec *spec, Size budget)
{
	Size		available = budget - sift_epoch_stream_target(budget) - budget / 4;
	int			rows = SIFT_STAGE_CHUNK_ROWS / 2;

	sift_phase_visit(sift_resource_id(col_build_stage, epoch_window_rows_visits, count));
	while (rows > 1)
	{
		Size		raw = (Size) rows * (sizeof(uint64) + spec->ncols * sizeof(int64));
		Size		scratch = sift_f2_stage_chunk_scratch(spec, rows, rows, raw);

		if (scratch + raw + BLCKSZ <= available / 2)
			break;
		rows /= 2;
	}
	return rows;
}

SiftF2Stage *
sift_f2_stage_begin(Relation index, const SiftF2Rel *f, const SiftF2BuildRange *splits, int nparts,
					Size budget, bool parallel, bool direct_spill, Size est_stage_bytes,
					int worker_id, int nparticipants,
					dsa_area *dsa, SharedFileSet *fileset, SiftF2StageWorkerSlot *slots,
					pg_atomic_uint64 *shared_pool_used
#ifdef SIFT_TESTING
					,SiftF2StageStats *stats
#endif
)
{
	sift_phase_visit(sift_resource_id(col_build_stage, f2_stage_begin_visits, count));
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 stage");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftF2Stage *st = palloc0(sizeof(SiftF2Stage));

	st->f = f;
	st->cut = sift_f2_rel_cut(f);
	if (!sift_epoch_cut_splits(&st->cut, &f->spec))
		st->cut.epoch_kind = SIFT_EPOCH_NONE;
	if (st->cut.epoch_kind != SIFT_EPOCH_NONE)
		st->epoch_rows = epoch_window_rows(&f->spec, budget);
	init_key_spec(st, index);
	st->splits = splits;
	st->nparts = nparts;
	st->budget = budget;
	st->direct_spill = direct_spill;
	st->work_cap = sift_f2_stage_work_cap_mode(budget, direct_spill);
	st->pool_cap = direct_spill ? 0 : sift_f2_stage_pool_cap(budget);
	st->shared_pool_used = shared_pool_used;
	if (!direct_spill && parallel && nparticipants > 1)
	{
		Size		total_pool = Min(st->pool_cap * (Size) nparticipants,
									 Max((Size) 64 * 1024, (Size) sift_mem_maint_kb() * 1024 * 3 / 4));
		Size		per_worker = total_pool / (Size) nparticipants;

		if (st->budget > per_worker)
			st->work_cap = Max(st->work_cap, Min(st->budget / 2, st->budget - per_worker));
		st->pool_cap = shared_pool_used != NULL ? total_pool : Max((Size) 64 * 1024, per_worker);
	}
	st->parallel = parallel;
	st->keys_cover_order = f->spec.nsort <= SIFT_BOUND_COMPS && sift_spec_int_keys(&f->spec) == f->spec.nsort;
	st->worker_id = worker_id;
	st->nparticipants = nparticipants;
	st->dsa = dsa;
	st->fileset = fileset;
	st->slots = slots;
#ifdef SIFT_TESTING
	st->stats = stats;
	sift_f2_stage_stats_cur = stats;
#endif
	st->cx = cx;
	if (!parallel && !direct_spill)
		st->pool_cx = sift_mem_allocset_create(cx, "sift f2 stage pool");
	{
		const Size	participants = (Size) Max(nparticipants, 1);
		/* A reclaimable bucket can open one file per participant. */
		const Size	bucket_bytes = Max((Size) 1 << 20, participants * (512 * 1024));
		const Size	max_b = Min((Size) SIFT_STAGE_DIRECT_BUCKETS,
								Min((Size) nparts / participants, budget / (128 * 1024)));

		st->nbuckets = (int) Max(1, Min(max_b, est_stage_bytes / bucket_bytes));
	}
	st->spill_buckets = palloc0((Size) Max(st->nbuckets, 1) * sizeof(BufFile *));
	if (parallel)
	{
		dsa_pointer dp = dsa_allocate0(dsa, (Size) nparts * sizeof(StageHead));

		st->heads = dsa_get_address(dsa, dp);
		slots[worker_id].heads_dp = dp;
	}
	else
		st->heads = palloc0((Size) nparts * sizeof(StageHead));
	initStringInfo(&st->slice_buf);
	st->p1 = sift_p1_summary_begin(f, budget, (uint64) worker_id + 1);
	MemoryContextSwitchTo(old);
	return st;
}

bool
sift_f2_stage_work_full(const SiftF2Stage *st, const SiftRowBuf *rb)
{
	return sift_stage_rowbuf_used(rb) >= st->work_cap || sift_rowbuf_at_cap(rb, 0);
}

static void
spill_bucket_name(char *buf, Size len, int bucket_id, int worker_id)
{
	snprintf(buf, len, "f2_b%02d_w%02d", bucket_id, worker_id);
}

void
sift_stage_spill_bucket_name(char *buf, Size len, int bucket_id, int worker_id)
{
	spill_bucket_name(buf, len, bucket_id, worker_id);
}

/* The last partition of the bucket is merged: its spill files go now, not with the parallel context */
void
sift_stage_drop_bucket(SiftF2Stage *st, int bucket_id)
{
	if (!st->parallel)
	{
		sift_buffile_close(&st->spill_buckets[bucket_id]);
		return;
	}
	for (int w = 0; w < st->nparticipants; w++)
	{
		char		name[32];

		if (!st->slots[w].spilled)
			continue;
		spill_bucket_name(name, sizeof(name), bucket_id, w);
		BufFileDeleteFileSet(&st->fileset->fs, name, true);
	}
}

typedef struct StageClaim
{
	uint64		bucket_weight;
	uint64		weight;
	uint32		bucket;
	uint32		part;
} StageClaim;

static int
claim_cmp(const void *a, const void *b)
{
	const StageClaim *x = a;
	const StageClaim *y = b;

	if (x->bucket_weight != y->bucket_weight)
		return x->bucket_weight > y->bucket_weight ? -1 : 1;
	if (x->bucket != y->bucket)
		return pg_cmp_u32(x->bucket, y->bucket);
	if (x->weight != y->weight)
		return x->weight > y->weight ? -1 : 1;
	return pg_cmp_u32(x->part, y->part);
}

static const StageHead *
worker_heads(const SiftF2Stage *st, int worker)
{
	if (worker == st->worker_id)
		return st->heads;
	return DsaPointerIsValid(st->slots[worker].heads_dp) ? dsa_get_address(st->dsa, st->slots[worker].heads_dp) : NULL;
}

bool
sift_stage_spilled(const SiftF2Stage *st, int part)
{
	sift_phase_visit(sift_resource_id(col_build_stage, stage_spilled_visits, count));
	for (int w = 0; w < (st->parallel ? st->nparticipants : 1); w++)
	{
		const StageHead *heads = worker_heads(st, w);

		if (heads && heads[part].spilled > 0)
			return true;
	}
	return false;
}

static void
part_weights(const SiftF2Stage *st, uint64 *weight)
{
	sift_phase_visit(sift_resource_id(col_build_stage, part_weights_visits, count));
	for (int w = 0; w < (st->parallel ? st->nparticipants : 1); w++)
	{
		const StageHead *heads = worker_heads(st, w);

		if (heads)
			for (int p = 0; p < st->nparts; p++)
				weight[p] += heads[p].weight;
	}
}

/*
 * The order the partitions merge in: bucket by bucket, the heaviest bucket first, and in a bucket the heaviest partition first. A bucket's spill files go
 * once its last partition merged, so the largest ones go first and the rest of the merge holds fewer; rem: the partitions of each bucket
 */
void
sift_f2_stage_claim_order(const SiftF2Stage *st, uint32 *order, uint32 *rem)
{
	uint64	   *weight = palloc0((Size) st->nparts * sizeof(uint64));
	uint64		bucket_weight[SIFT_STAGE_DIRECT_BUCKETS] = {0};
	StageClaim *claim = palloc((Size) st->nparts * sizeof(StageClaim));

	part_weights(st, weight);
	memset(rem, 0, SIFT_STAGE_DIRECT_BUCKETS * sizeof(uint32));
	for (int p = 0; p < st->nparts; p++)
	{
		bucket_weight[p % st->nbuckets] += weight[p];
		rem[p % st->nbuckets]++;
	}
	for (int p = 0; p < st->nparts; p++)
		claim[p] = (StageClaim) {
			.bucket_weight = bucket_weight[p % st->nbuckets],.weight = weight[p],.bucket = (uint32) (p % st->nbuckets),.part = (uint32) p
		};
	qsort(claim, st->nparts, sizeof(StageClaim), claim_cmp);
	for (int p = 0; p < st->nparts; p++)
		order[p] = claim[p].part;
	pfree(claim);
	pfree(weight);
}

/* The leader, once every participant published its slices: the claim order of the partitions and the partitions of each bucket */
void
sift_f2_stage_plan_claims(const SiftF2Stage *st, SiftF2StageClaims *claims)
{
	dsa_pointer dp = dsa_allocate(st->dsa, (Size) st->nparts * sizeof(uint32));
	uint32	   *order = dsa_get_address(st->dsa, dp);
	uint32		rem[SIFT_STAGE_DIRECT_BUCKETS];

	sift_f2_stage_claim_order(st, order, rem);
	pg_atomic_init_u32(&claims->next, 0);
	for (int b = 0; b < SIFT_STAGE_DIRECT_BUCKETS; b++)
		pg_atomic_init_u32(&claims->bucket_rem[b], rem[b]);
#ifdef SIFT_TESTING
	if (st->stats != NULL)
		pg_atomic_write_u64(&st->stats->first_claim, order[0]);
#endif
	claims->order = dp;
}

void
sift_stage_stats_add_spill(SiftF2Stage *st, uint64 bytes, uint64 files, uint64 slices)
{
	stats_add_spill(st, bytes, files, slices);
#ifdef SIFT_TESTING
	if (sift_f2_stage_in_validation)
		SIFT_STAGE_ADD(validation_temp_bytes, bytes);
#endif
}

static BufFile *
ensure_spill_bucket(SiftF2Stage *st, int bucket_id)
{
	if (st->spill_buckets[bucket_id] == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(st->cx);

		if (st->parallel)
		{
			char		name[32];

			spill_bucket_name(name, sizeof(name), bucket_id, st->worker_id);
			st->spill_buckets[bucket_id] = BufFileCreateFileSet(&st->fileset->fs, name);
		}
		else
			st->spill_buckets[bucket_id] = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
		stats_add_spill(st, 0, 1, 0);
	}
	return st->spill_buckets[bucket_id];
}

static void
write_to_spill(SiftF2Stage *st, SiftF2StageSlice s, const void *data)
{
	sift_phase_visit(sift_resource_id(col_build_stage, write_to_spill_visits, count));
	StageHead  *head = &st->heads[s.part_idx];
	uint32		len = s.comp_len + s.key_comp_len;
	int			b = s.part_idx % st->nbuckets;
	BufFile    *f = ensure_spill_bucket(st, b);
	StagePosition prev = head->disk;

	s.bucket_id = b;
	s.dp = InvalidDsaPointer;
	s.local_ptr = NULL;
	s.in_spill = true;
	BufFileTell(f, &s.fileno, &s.offset);
	sift_progress_spill(true);
	BufFileWrite(f, data, len);
	BufFileTell(f, &head->disk.fileno, &head->disk.offset);
	BufFileWrite(f, &prev, sizeof(prev));
	BufFileWrite(f, &s, sizeof(s));
	sift_progress_spill(false);
	head->spilled++;
	stats_add_spill(st, len + sizeof(prev) + sizeof(s), 0, 1);
	sift_progress_build_mem(st->pool_used, st->budget, ++st->spilled_slices);
	SIFT_STAGE_ADD(validation_temp_bytes, s.key_comp_len);
}

static bool
reserve_pool(SiftF2Stage *st, Size bytes)
{
	sift_phase_visit(sift_resource_id(col_build_stage, reserve_pool_visits, count));
	uint64		used = st->shared_pool_used ? pg_atomic_read_u64(st->shared_pool_used) : st->pool_used;

	do
	{
		if (bytes > st->pool_cap - used)
			return false;
	} while (st->shared_pool_used && !pg_atomic_compare_exchange_u64(st->shared_pool_used, &used, used + bytes));
	st->pool_used += bytes;
	stats_add_pool(st, (int64) bytes);
	return true;
}

static void
release_pool(SiftF2Stage *st, Size bytes)
{
	stats_add_pool(st, -(int64) bytes);
	st->pool_used -= Min(st->pool_used, bytes);
	if (st->shared_pool_used)
		pg_atomic_fetch_sub_u64(st->shared_pool_used, bytes);
}

void
sift_stage_free_slice(SiftF2Stage *st, const SiftF2StageSlice *slice)
{
	Size		bytes = offsetof(StageNode, data) + (Size) slice->comp_len + slice->key_comp_len;

	if (st->parallel)
		dsa_free(st->dsa, slice->dp);
	else
		pfree(slice->local_ptr);
	release_pool(st, bytes);
}

static StageNode *
ram_node(const SiftF2Stage *st, StageLink link)
{
	return st->parallel ? dsa_get_address(st->dsa, link.shared) : link.local;
}

static bool
evict_largest_partition(SiftF2Stage *st, Size need)
{
	StageHead  *victim = NULL;
	Size		freed = 0;

	for (int p = 0; p < st->nparts; p++)
		if (st->heads[p].resident && (!victim || st->heads[p].resident > victim->resident))
			victim = &st->heads[p];
	if (!victim)
		return false;
	SIFT_STAGE_COUNT(evictions);
	while (victim->resident && freed < need)
	{
		StageNode  *node = ram_node(st, victim->ram);
		Size		bytes = offsetof(StageNode, data) + (Size) node->slice.comp_len + node->slice.key_comp_len;

		write_to_spill(st, node->slice, node->data);
		victim->ram = node->next;
		victim->resident -= bytes;
		freed += bytes;
		sift_stage_free_slice(st, &node->slice);
	}
	return true;
}

static void
store_slice(SiftF2Stage *st, SiftF2StageSlice s)
{
	sift_phase_visit(sift_resource_id(col_build_stage, store_slice_visits, count));
	StageHead  *head = &st->heads[s.part_idx];
	Size		bytes = offsetof(StageNode, data) + st->slice_buf.len;

	head->weight += s.comp_len;
	if (bytes <= st->pool_cap)
	{
		do
		{
			StageLink	link;
			StageNode  *node;

			if (!reserve_pool(st, bytes))
				continue;
			if (st->parallel)
			{
				link.shared = dsa_allocate_extended(st->dsa, bytes, DSA_ALLOC_NO_OOM);
				if (link.shared == InvalidDsaPointer)
				{
					release_pool(st, bytes);
					continue;
				}
				s.dp = link.shared;
			}
			else
				s.local_ptr = link.local = MemoryContextAlloc(st->pool_cx, bytes);
			node = ram_node(st, link);
			node->slice = s;
			node->next = head->ram;
			memcpy(node->data, st->slice_buf.data, st->slice_buf.len);
			head->ram = link;
			head->resident += bytes;
			return;
		} while (evict_largest_partition(st, bytes));
	}
	write_to_spill(st, s, st->slice_buf.data);
}

static void
append_keys(SiftF2Stage *st, const SiftRowBuf *rb, int lo, int hi, SiftF2StageSlice *slice)
{
	int64		*ints[INDEX_MAX_KEYS];
	const char **strs[INDEX_MAX_KEYS];
	uint32		*lens[INDEX_MAX_KEYS];
	bool		*nulls[INDEX_MAX_KEYS];
	uint8		*tags[INDEX_MAX_KEYS];
	const char **xpay[INDEX_MAX_KEYS];
	uint32		*xplen[INDEX_MAX_KEYS];
	SiftRowBuf key = {.ncols = st->key_spec.ncols,.kinds = st->key_kinds,.tid = rb->tid,.xmin = rb->xmin,.cmin = rb->cmin,
		.i = ints,.s = strs,.slen = lens,.isnull = nulls,.tag = tags,.xpay = xpay,.xplen = xplen};

	for (int k = 0; k < key.ncols; k++)
	{
		int			c = st->f->key_cols[k];

		ints[k] = rb->i[c];
		strs[k] = rb->s[c];
		lens[k] = rb->slen[c];
		nulls[k] = rb->isnull[c];
		tags[k] = rb->tag[c];
		xpay[k] = rb->xpay[c];
		xplen[k] = rb->xplen[c];
	}
	slice->key_raw_len = sift_f2_stage_append_slice_perm(&key, st->perm, lo, hi,
													 st->dels_tmp, slice->ndels, &st->slice_buf);
	slice->key_comp_len = (uint32) st->slice_buf.len - slice->comp_len;
}

static int
run_deletes(SiftF2Stage *st, const SiftRowBuf *rb, const StageDelHash *dh, const int *perm, int n)
{
	int			ndels = 0;

	sift_phase_visit(sift_resource_id(col_build_stage, run_deletes_visits, count));
	if (dh->slots != NULL)
	{
		for (int k = 0; k < n; k++)
		{
			const SiftPendDelRec *d = sift_stage_del_hash_find(dh, rb->tid[perm[k]]);

			if (d == NULL)
				continue;
			if (ndels == st->dels_cap)
			{
				const int	cap = Min(n, Max(32, st->dels_cap * 2));
				const Size	bytes = (Size) cap * sizeof(SiftF2StageDel);

				st->dels_tmp = st->dels_tmp ? repalloc(st->dels_tmp, bytes) : palloc(bytes);
				st->dels_cap = cap;
			}
			st->dels_tmp[ndels++] = (SiftF2StageDel) {.row_idx = (uint32) k,.xmax = d->xmax,.cmax = d->cmax};
		}
	}
	return ndels;
}

typedef struct EpochOrder
{
	const SiftF2Stage *st;
	const SiftRowBuf *rb;
	const int  *keys;
} EpochOrder;

/* The position in the sorted key projection breaks ties, including ties at NULL dates. */
static int
epoch_cmp(const void *a, const void *b, void *arg)
{
	const EpochOrder *order = arg;
	const SiftF2Stage *st = order->st;
	int			i = *(const int *) a;
	int			j = *(const int *) b;
	int64		x = sift_epoch_of_row(&st->cut, &st->f->spec, order->rb, order->keys[i]);
	int64		y = sift_epoch_of_row(&st->cut, &st->f->spec, order->rb, order->keys[j]);

	return x == y ? i - j : x < y ? -1 : 1;
}

static void
store_run(SiftF2Stage *st, const SiftRowBuf *rb, const StageDelHash *dh, int part, int lo, int n, int *epochs)
{
	const int  *keys = st->perm + lo;
	const int  *payload = keys;
	SiftF2StageSlice slice = {.part_idx = (uint32) part,.worker_id = (uint32) st->worker_id,.nrows = (uint32) n};

	sift_phase_visit(sift_resource_id(col_build_stage, store_run_visits, count));
	if (epochs)
	{
		EpochOrder	order = {st, rb, keys};

		for (int i = 0; i < n; i++)
			epochs[i] = i;
		qsort_arg(epochs, n, sizeof(int), epoch_cmp, &order);
		for (int i = 0; i < n; i++)
			epochs[i] = keys[epochs[i]];
		payload = epochs;
	}
	slice.ndels = run_deletes(st, rb, dh, payload, n);
	resetStringInfo(&st->slice_buf);
	slice.raw_len = sift_f2_stage_append_slice_perm(rb, payload, 0, n, st->dels_tmp, slice.ndels, &st->slice_buf);
	slice.comp_len = (uint32) st->slice_buf.len;
	if (st->key_spec.ncols > 0)
	{
		if (epochs && slice.ndels)
			run_deletes(st, rb, dh, keys, n);
		append_keys(st, rb, lo, lo + n, &slice);
	}
	store_slice(st, slice);
}

void
sift_f2_stage_flush_work(SiftF2Stage *st, SiftRowBuf *rb, const SiftPendDelRec *ended, int nended)
{
	MemoryContext old = MemoryContextSwitchTo(st->cx);
	StageDelHash dh = {0};
	int			cur_lo = 0;
	int		   *epoch_perm = NULL;

	sift_phase_visit(sift_resource_id(col_build_stage, f2_stage_flush_work_visits, count));
	if (rb->n == 0)
	{
		MemoryContextSwitchTo(old);
		return;
	}
	if (st->p1 != NULL)
		sift_p1_summary_observe_rowbuf(st->p1, rb);
	if (rb->n > st->perm_cap)
	{
		const Size	bytes = ((Size) rb->max + st->epoch_rows) * sizeof(int);

		st->perm = st->perm ? repalloc(st->perm, bytes) : palloc(bytes);
		st->perm_cap = rb->max;
	}
	sift_rowbuf_sort_perm(rb, &st->f->spec, st->perm);
	if (st->epoch_rows)
		epoch_perm = st->perm + st->perm_cap;
	if (nended > 0)
		dh = sift_stage_del_hash_build(ended, nended);

	for (int p = 0; p < st->nparts && cur_lo < rb->n; p++)
	{
		int			hi = (p + 1 < st->nparts) ? sift_stage_find_split_perm(rb, st->perm, cur_lo, rb->n, st->splits[p + 1].lo) : rb->n;

		while (cur_lo < hi)
		{
			int			n = epoch_perm ? Min(hi - cur_lo, st->epoch_rows) : hi - cur_lo;

			CHECK_FOR_INTERRUPTS();
			store_run(st, rb, &dh, p, cur_lo, n, epoch_perm);
			cur_lo += n;
		}
	}
	if (dh.slots != NULL)
		pfree(dh.slots);
	MemoryContextSwitchTo(old);
}

void
sift_f2_stage_scan_done(SiftF2Stage *st)
{
	sift_phase_visit(sift_resource_id(col_build_stage, f2_stage_scan_done_visits, count));
	if (st->perm != NULL)
	{
		pfree(st->perm);
		st->perm = NULL;
		st->perm_cap = 0;
	}
	if (st->slice_buf.data != NULL)
	{
		pfree(st->slice_buf.data);
		st->slice_buf = (StringInfoData) {0};
	}
	if (st->dels_tmp != NULL)
	{
		pfree(st->dels_tmp);
		st->dels_tmp = NULL;
		st->dels_cap = 0;
	}
	if (!st->parallel)
		return;
	if (st->p1 != NULL && st->worker_id != 0)
	{
		Size		p1_len = 0;
		void	   *p1_blob = sift_p1_summary_serialize(st->p1, &p1_len);
		dsa_pointer dp = dsa_allocate(st->dsa, p1_len);

		memcpy(dsa_get_address(st->dsa, dp), p1_blob, p1_len);
		pfree(p1_blob);
		st->slots[st->worker_id].p1_dp = dp;
		st->slots[st->worker_id].p1_len = p1_len;
		sift_p1_summary_free(st->p1);
		st->p1 = NULL;
	}
	for (int b = 0; b < st->nbuckets; b++)
	{
		if (st->spill_buckets[b] != NULL)
		{
			BufFileExportFileSet(st->spill_buckets[b]);
			BufFileClose(st->spill_buckets[b]);
			st->spill_buckets[b] = NULL;
			st->slots[st->worker_id].spilled = true;
		}
	}
}

void
sift_f2_stage_set_shared_codecs(SiftF2Stage *st, SiftBuildSharedCodecs *sc)
{
	if (st->p1 != NULL)
	{
		sift_p1_summary_free(st->p1);
		st->p1 = NULL;
	}
	st->shared_codecs = sc;
}

dsa_area *
sift_f2_stage_dsa(const SiftF2Stage *st)
{
	return st->dsa;
}

SiftP1WorkerSummary *
sift_f2_stage_p1_summary(const SiftF2Stage *st)
{
	return st->p1;
}

static void
stage_close(SiftF2Stage *st, void (*close_file) (BufFile *volatile *))
{
	Size		freed;

	if (st == NULL)
		return;
#ifdef SIFT_TESTING
	sift_f2_stage_stats_cur = NULL;
#endif
	for (int b = 0; st->spill_buckets != NULL && b < st->nbuckets; b++)
		close_file(&st->spill_buckets[b]);
	for (int r = 0; r < 2; r++)
		close_file(&st->reduce.files[r]);
	if (st->p1 != NULL)
	{
		sift_p1_summary_free(st->p1);
		st->p1 = NULL;
	}
	if (st->shared_codecs != NULL)
	{
		sift_shared_codecs_free(st->shared_codecs);
		st->shared_codecs = NULL;
	}
	freed = Max(st->pool_used, MemoryContextMemAllocated(st->cx, true));
	MemoryContextDelete(st->cx);
	sift_mem_release_os(freed);
}

void
sift_f2_stage_end(SiftF2Stage *st)
{
	stage_close(st, sift_buffile_close);
}

void
sift_f2_stage_abort(SiftF2Stage *st)
{
	stage_close(st, sift_buffile_close_unwind);
}

const SiftF2StageSlice *
sift_stage_next(const SiftF2Stage *st, StageSliceIter *it)
{
	StageHead  *head = &it->head;

	sift_phase_visit(sift_resource_id(col_build_stage, stage_next_visits, count));
	while (!head->resident && !head->spilled)
	{
		const StageHead *heads;

		if (it->worker == (st->parallel ? st->nparticipants : 1))
			return NULL;
		heads = worker_heads(st, it->worker++);
		if (heads)
			*head = heads[it->part];
	}
	if (head->resident)
	{
		StageNode  *node = ram_node(st, head->ram);

		head->ram = node->next;
		head->resident -= offsetof(StageNode, data) + (Size) node->slice.comp_len + node->slice.key_comp_len;
		return &node->slice;
	}
	if (!it->file)
	{
		int			bucket = it->part % st->nbuckets;

		if (st->parallel)
		{
			char		name[32];

			spill_bucket_name(name, sizeof(name), bucket, it->worker - 1);
			it->file = BufFileOpenFileSet(&st->fileset->fs, name, O_RDONLY, false);
		}
		else
			it->file = st->spill_buckets[bucket];
	}
	if (BufFileSeek(it->file, head->disk.fileno, head->disk.offset, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek staged slice directory: %m")));
	BufFileReadExact(it->file, &head->disk, sizeof(head->disk));
	BufFileReadExact(it->file, &it->slice, sizeof(it->slice));
	if (--head->spilled == 0 && st->parallel)
		sift_buffile_close(&it->file);
	return &it->slice;
}

int
sift_f2_stage_collect_slices(const SiftF2Stage *st, int part_idx, SiftF2StageSlice **out, uint64 *total_rows_out, uint64 *est_bytes_out)
{
	StageSliceIter it = {.part = part_idx};
	const SiftF2StageSlice *s;
	int			n = 0;

	sift_phase_visit(sift_resource_id(col_build_stage, f2_stage_collect_slices_visits, count));
	*total_rows_out = *est_bytes_out = 0;
	while ((s = sift_stage_next(st, &it)) != NULL)
	{
		*total_rows_out += s->nrows;
		*est_bytes_out += s->comp_len;
		n++;
	}
	*out = palloc_array(SiftF2StageSlice, n);
	it = (StageSliceIter) {.part = part_idx};
	for (int i = 0; i < n; i++)
		(*out)[i] = *sift_stage_next(st, &it);
	return n;
}
