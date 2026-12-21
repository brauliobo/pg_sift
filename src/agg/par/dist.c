/*
 * agg/par/dist.c - COUNT(DISTINCT integer column) of the parallel Sift Aggregate over the flat sets of agg/distinct/u64.h (agg/par/dist.h).
 *
 * A participant of a query of no keys empties bounded integer sets into the partitions when they fill. A participant of a GROUP BY makes a record of every row through the sink of group_dist.c: the set of (group, value) pairs is as large as the rows, and
 * its random probes leave the cache; the owner of a partition, which holds a share of the pairs, counts them in a cache. The owner fills a flat set with the records it is given, a batch at a
 * time (the prefetching of the sets works on batches), and the finish of its group reads the counts from it as it does in a serial run. A set that outgrows its budget at the owner moves to the exact
 * generic set, which spills, so that a partition larger than its memory is still counted.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "agg/par/dist.h"
#include "agg/distinct/cache.h"
#include "agg/datum.h"

#define DIST_BATCH			512
#define DIST_PREFIX_MAX		((uint32) 1 << 20)	/* the bytes of the groups of the records a batch holds: a batch of wide groups is handed over before it is full */
#define DIST_OUT_FLUSH_MAX	((uint64) 32 << 20)

static inline bool
flat_kind(const SiftAggCall *a)
{
	const SiftAggClass cls = sift_agg_col_class(&a->arg);

	return a->nxcols == 0 && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL);
}

bool
sift_agg_par_dist_lean(const SiftAggSpec *spec)
{
	bool		any = false;

	for (int k = 0; k < spec->nkeys; k++)
		if (sift_agg_key_generic(spec, &spec->key[k]))
			return false;
	for (int j = 0; j < spec->naggs; j++)
		if (sift_agg_kind_distinct(spec->agg[j].kind))
		{
			if (spec->agg[j].kind != SAGG_COUNT_DISTINCT || !flat_kind(&spec->agg[j]))
				return false;
			any = true;
		}
	return any && spec->nsets == 0;
}

void
sift_agg_par_check_record_size(Size rlen)
{
	if (rlen > MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a group key or a COUNT(DISTINCT) value is over 1 GB"),
						errhint("Group by or count a shorter value.")));
}

/* ---- a participant that scans ---- */

struct SiftAggParDistOut
{
	SiftAggGroup *g;
	SiftDistCache *cache;
	SiftDistinctU64 **flat;
	SiftBytes	recs;			/* scratch for one grouped value */
	SiftAggRecPut put;
	void	   *put_arg;
	uint64		flush_bytes;	/* total for all local integer sets */
};

/* The routing hash of the group of a prefix (its nulls, then its key): the one the group has in its table, so that the value reaches the partition of the group's accumulators */
static uint64
prefix_hash(const AggSet *set, const uint8 *prefix, uint32 plen)
{
	const uint8 *key = prefix + sizeof(uint64);
	uint64		nulls;

	memcpy(&nulls, prefix, sizeof(nulls));
	return group_group_hash(set, key, plen - (uint32) sizeof(nulls), nulls);
}

/* the plen of the head of a group of 65535 bytes or more: the length is the uint32 after the head */
#define PLEN_BIG	UINT16_MAX

/* the bytes of a record of a value before the bytes of its group */
static inline uint32
value_head(uint16 flags, uint32 plen)
{
	return (uint32) sizeof(SiftAggDistRec) + (plen >= PLEN_BIG ? (uint32) sizeof(uint32) : 0) +
		((flags & AGGREC_DIST_FUSED) ? (uint32) sizeof(uint64) : 0);
}

/* the head of the record of a value whose group has plen bytes */
static void
fill_head(uint8 *rec, uint32 rlen, uint16 flags, uint32 slot, uint64 hash, uint64 value, uint32 plen, uint64 mask)
{
	const SiftAggDistRec h = {.len = rlen,.plen = (uint16) Min(plen, PLEN_BIG),.flags = flags,.hash64 = hash,.value = (int64) value,.slot = (uint16) slot};
	uint32		at = (uint32) sizeof(h);

	memcpy(rec, &h, sizeof(h));
	if (plen >= PLEN_BIG)
	{
		memcpy(rec + at, &plen, sizeof(plen));
		at += (uint32) sizeof(plen);
	}
	if (flags & AGGREC_DIST_FUSED)
		memcpy(rec + at, &mask, sizeof(mask));
}

/* the record of a value: its head, the bytes of its group, the padding */
static void
fill_value(uint8 *rec, uint32 rlen, uint16 flags, uint32 slot, uint64 hash, uint64 value, uint64 mask, const uint8 *prefix, uint32 plen)
{
	const uint32 at = value_head(flags, plen);

	fill_head(rec, rlen, flags, slot, hash, value, plen, mask);
	if (plen > 0)
		memcpy(rec + at, prefix, plen);
	memset(rec + at + plen, 0, rlen - at - plen);
}

/* A fused distinct record: one record per (group, value) carrying the OR'd arm bitmask */
static void
fused_sink(void *arg, uint32 set_idx, uint32 fidx, const SiftAggSlot64 *s, uint64 val, uint64 mask)
{
	SiftAggParDistOut *o = arg;
	AggSet	   *set = &o->g->set[set_idx];
	const uint16 flags = AGGREC_DIST_INT | AGGREC_DIST_FUSED;
	uint32		plen = 0;
	uint64		hash;
	Size		size;
	uint32		rlen;

	if (set->nk == 0)
		hash = sift_aggk_hash1(val);
	else
	{
		group_dist_put_slot_prefix(o->g, set, &o->g->dkey, s);
		plen = o->g->dkey.len - (uint32) sizeof(uint32);
		hash = prefix_hash(set, o->g->dkey.buf + sizeof(uint32), plen);
	}
	size = MAXALIGN((Size) value_head(flags, plen) + plen);
	sift_agg_par_check_record_size(size);
	rlen = (uint32) size;
	fill_value(sift_bytes_room(&o->recs, rlen), rlen, flags, fidx, hash, val, mask,
			   plen > 0 ? o->g->dkey.buf + sizeof(uint32) : NULL, plen);
	o->put(o->put_arg, o->recs.buf, rlen);
}

/* A row of a GROUP BY COUNT(DISTINCT): the bytes group_dist.c builds (the length of the group's bytes, the bytes, the value as a distinct key) become a record */
static void
row_sink(void *arg, uint32 set_idx, uint32 slot, const void *bytes, uint32 len)
{
	SiftAggParDistOut *o = arg;
	const uint8 *b = bytes;
	uint32		plen;
	Size		size;
	uint32		rlen;
	int64		value;

	if (sift_dist_cache_seen(o->cache, sift_aggk_hash_bytes(bytes, len), slot, bytes, len))
		return;
	memcpy(&plen, b, sizeof(plen));
	memcpy(&value, b + len - sizeof(value), sizeof(value));
	size = MAXALIGN((Size) value_head(AGGREC_DIST_INT, plen) + plen);
	sift_agg_par_check_record_size(size);
	rlen = (uint32) size;
	fill_value(sift_bytes_room(&o->recs, rlen), rlen, AGGREC_DIST_INT, slot, prefix_hash(&o->g->set[set_idx], b + sizeof(plen), plen), (uint64) value, 0, b + sizeof(plen), plen);
	o->put(o->put_arg, o->recs.buf, rlen);
}

typedef struct PlainSink
{
	SiftAggRecPut put;
	void	   *arg;
	uint32		slot;
} PlainSink;

static void
put_plain(void *arg, uint64 value)
{
	const PlainSink *to = arg;
	uint8		rec[sizeof(SiftAggDistRec)];

	fill_head(rec, sizeof(rec), AGGREC_DIST_INT, to->slot, sift_aggk_hash1(value), value, 0, 0);
	to->put(to->arg, rec, sizeof(rec));
}

static void
flush_plain(SiftAggParDistOut *o, PlainSink *sink)
{
	SiftDistinctU64 **set = &o->flat[sink->slot];

	sift_du64_each(*set, put_plain, sink);
	sift_du64_free(*set);
	*set = NULL;
}

static void
plain_sink(void *arg, uint32 set_idx, uint32 slot, const void *bytes, uint32 len)
{
	SiftAggParDistOut *o = arg;
	uint64		value;

	memcpy(&value, (const uint8 *) bytes + len - sizeof(value), sizeof(value));
	if (o->g->dfused != NULL && o->g->dfused[slot] >= 0)
	{
		PlainSink	sink = {o->put, o->put_arg, slot};

		put_plain(&sink, value);
		return;
	}
	if (!o->flat[slot])
		o->flat[slot] = sift_du64_create(o->g->cx, o->flush_bytes / o->g->ndist);
	if (!sift_du64_add(o->flat[slot], &value, 1))
	{
		PlainSink sink = {o->put, o->put_arg, slot};

		flush_plain(o, &sink);
		put_plain(&sink, value);
	}
}

SiftAggParDistOut *
sift_agg_par_dist_out_new(SiftAggGroup *g, uint64 share, SiftAggRecPut put, void *put_arg)
{
	sift_phase_visit(sift_resource_id(agg_parallel_distinct, dist_out_new_visits, count));
	SiftAggParDistOut *o = MemoryContextAllocZero(g->cx, sizeof(SiftAggParDistOut));

	o->g = g;
	o->put = put;
	o->put_arg = put_arg;
	o->flush_bytes = Min(share / 4, DIST_OUT_FLUSH_MAX);
	if (g->set[0].nk > 0)
	{
		o->cache = MemoryContextAllocZero(g->cx, SIFT_DIST_CACHE_SLOTS * sizeof(SiftDistCache));
		sift_bytes_init(&o->recs, g->cx);
		sift_agg_group_scan_sink(g, row_sink, o);
	}
	else
	{
		o->flat = MemoryContextAllocZero(g->cx, sizeof(*o->flat) * g->ndist);
		sift_bytes_init(&o->recs, g->cx);
		sift_agg_group_scan_sink(g, plain_sink, o);
	}
	g->dist_fused_put = fused_sink;
	return o;
}

uint64
sift_agg_par_dist_load(const SiftAggParDistOut *o)
{
	uint64		bytes = o->recs.cap;

	for (int k = 0; o->flat && k < o->g->ndist; k++)
		if (o->flat[k])
			bytes += sift_du64_bytes_after(o->flat[k], SIFT_VEC_LEN);
	return bytes;
}

void
sift_agg_par_dist_export(SiftAggParDistOut *o, SiftAggRecPut put, void *arg)
{
	sift_phase_visit(sift_resource_id(agg_parallel_distinct, dist_export_visits, count));
	for (int k = 0; o->flat && k < o->g->ndist; k++)
		if (o->flat[k])
			flush_plain(o, &(PlainSink) {put, arg, k});
}

/* ---- the owner of a partition ---- */

typedef struct DistIn
{
	uint32		n;
	uint32		off[DIST_BATCH];
	uint32		plen[DIST_BATCH];
	uint64		hash[DIST_BATCH];
	uint64		val[DIST_BATCH];
	uint32		gid[DIST_BATCH];
	SiftBytes	prefix;
} DistIn;

typedef struct FusedIn
{
	uint32		n;
	uint32		off[DIST_BATCH];
	uint32		plen[DIST_BATCH];
	uint64		hash[DIST_BATCH];
	uint64		val[DIST_BATCH];
	uint64		mask[DIST_BATCH];
	uint32		gid[DIST_BATCH];
	SiftBytes	prefix;
} FusedIn;

struct SiftAggParDist
{
	SiftAggGroup *g;
	SiftBytes	key;
	DistIn	   *in;				/* of each aggregate slot */
	FusedIn	   *fin;			/* of each fused group */
};

SiftAggParDist *
sift_agg_par_dist_new(SiftAggGroup *g)
{
	SiftAggParDist *d = MemoryContextAllocZero(g->cx, sizeof(SiftAggParDist));

	d->g = g;
	d->in = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(DistIn));
	for (int k = 0; k < g->ndist; k++)
		sift_bytes_init(&d->in[k].prefix, g->cx);
	if (g->nfused > 0)
	{
		d->fin = MemoryContextAllocZero(g->cx, g->nfused * sizeof(FusedIn));
		for (int f = 0; f < g->nfused; f++)
			sift_bytes_init(&d->fin[f].prefix, g->cx);
	}
	sift_bytes_init(&d->key, g->cx);
	return d;
}

/* One pair as the row of the exact generic set the serial run keeps, which the sets that outgrew their budget move to (the bytes group_dist.c builds for a row) */
static void
add_generic(SiftAggParDist *d, uint32 slot, const uint8 *prefix, uint32 plen, uint64 value)
{
	SiftAggGroup *g = d->g;
	AggSet	   *set = &g->set[0];

	sift_bytes_reset(&d->key);
	if (set->nk > 0)
	{
		sift_bytes_put(&d->key, &plen, sizeof(plen));
		sift_bytes_put(&d->key, prefix, plen);
	}
	sift_dkey_i64(&d->key, (int64) value);
	group_dist_add_dkey(g, set, slot, &d->key);
}

static void
move_value(void *arg, uint64 v)
{
	const struct
	{
		SiftAggParDist *d;
		uint32		slot;
	}		   *to = arg;

	add_generic(to->d, to->slot, NULL, 0, v);
}

static void
move_to_generic(SiftAggParDist *d, uint32 slot)
{
	AggSet	   *set = &d->g->set[0];
	const struct
	{
		SiftAggParDist *d;
		uint32		slot;
	}			to = {d, slot};

	if (set->nk == 0)
	{
		sift_du64_each(set->dstate.flat[slot], move_value, (void *) &to);
		sift_du64_free(set->dstate.flat[slot]);
		set->dstate.flat[slot] = NULL;
		set->dstate.flat_moved[slot] = true;
	}
	else
		group_dist_gflat_flush(d->g, set);
}

static bool
is_moved(const AggSet *set, uint32 slot)
{
	return set->nk == 0 ? set->dstate.flat_moved != NULL && set->dstate.flat_moved[slot] : !group_dist_fast(set, slot);
}

/* the flat set of the slot, made when it is the first record of the slot */
static void
open_flat(SiftAggParDist *d, uint32 slot)
{
	SiftAggGroup *g = d->g;
	AggSet	   *set = &g->set[0];
	const uint64 budget = g->dist_budget / ((uint64) g->nsets * (uint64) g->ndist);

	if (set->nk == 0)
	{
		if (set->dstate.flat == NULL)
		{
			set->dstate.flat = MemoryContextAllocZero(g->cx, g->ndist * sizeof(SiftDistinctU64 *));
			set->dstate.flat_moved = MemoryContextAllocZero(g->cx, g->ndist * sizeof(bool));
		}
		if (set->dstate.flat[slot] == NULL)
			set->dstate.flat[slot] = sift_du64_create(g->cx, budget);
	}
	else
	{
		if (set->dstate.gflat == NULL)
		{
			set->dstate.gflat = MemoryContextAllocZero(g->cx, g->ndist * sizeof(SiftDu64G *));
			set->dstate.tier = MemoryContextAllocZero(g->cx, g->ndist * sizeof(AggDistTier));
		}
		if (set->dstate.gflat[slot] == NULL)
			set->dstate.gflat[slot] = sift_du64g_create(g->cx, budget);
	}
}

/* The number of the group of a record in the table of the owner (its slot's ext_idx), made when the group is new: the table is the one the accumulators of the group merge into */
static uint32
group_gid(AggSet *set, uint64 hash, const uint8 *prefix, uint32 plen)
{
	const uint8 *key = prefix + sizeof(uint64);
	SiftInlineKey16 ik = {0};
	uint64		nulls;
	bool		found;

	memcpy(&nulls, prefix, sizeof(nulls));
	if (set->wide)
		return sift_ht_upsert_wide(&set->ht, hash, key, plen - (uint32) sizeof(nulls), nulls, &found)->ext_idx;
	if (set->packed)
		memcpy(&ik, key, sizeof(ik));
	else
	{
		memcpy(&ik.i64[0], key, sizeof(int64));
		ik.i64[1] = (int64) nulls;
	}
	return sift_ht_upsert(&set->ht, hash, &ik, &found)->ext_idx;
}

static uint32
add_flat_pairs(SiftAggParDist *d, uint32 slot, DistIn *in)
{
	AggSet	   *set = &d->g->set[0];
	uint32		done;

	if (set->nk == 0)
		return sift_du64_add(set->dstate.flat[slot], in->val, in->n);
	for (uint32 i = 0; i < in->n; i++)
		in->gid[i] = group_gid(set, in->hash[i], in->prefix.buf + in->off[i], in->plen[i]);
	done = sift_du64g_add_batch(set->dstate.gflat[slot], in->gid, in->val, in->n);
	group_spill_if_over(d->g);
	return done;
}

static void
flush_slot(SiftAggParDist *d, uint32 slot)
{
	DistIn	   *in = &d->in[slot];
	AggSet	   *set = &d->g->set[0];
	uint32		done = 0;

	if (in->n == 0)
		return;
	if (!is_moved(set, slot))
	{
		open_flat(d, slot);
		done = add_flat_pairs(d, slot, in);
		if (done < in->n)
			move_to_generic(d, slot);
	}
	for (uint32 i = done; i < in->n; i++)
		add_generic(d, slot, in->prefix.buf + in->off[i], in->plen[i], in->val[i]);
	in->n = 0;
	sift_bytes_reset(&in->prefix);
}

static void
flush_fused(SiftAggParDist *d, uint32 f)
{
	FusedIn	   *in = &d->fin[f];
	AggSet	   *set = &d->g->set[0];

	if (in->n == 0)
		return;
	for (uint32 i = 0; i < in->n; i++)
		in->gid[i] = set->nk > 0 ? group_gid(set, in->hash[i], in->prefix.buf + in->off[i], in->plen[i]) : 0;
	group_dist_fused_merge_batch(d->g, set, (int) f, in->gid, in->val, in->mask,
								 in->prefix.buf, in->off, in->plen, in->n);
	in->n = 0;
	sift_bytes_reset(&in->prefix);
}

void
sift_agg_par_dist_add(SiftAggParDist *d, const uint8 *rec)
{
	const SiftAggDistRec *h = (const SiftAggDistRec *) rec;
	const uint32 slot = h->slot;
	uint32		plen = h->plen;
	const uint8 *prefix = rec + value_head(h->flags, plen);

	if (plen >= PLEN_BIG)
		memcpy(&plen, rec + sizeof(*h), sizeof(plen));
	if (h->flags & AGGREC_DIST_FUSED)
	{
		FusedIn	   *fin = &d->fin[slot];
		uint64		mask;

		memcpy(&mask, rec + sizeof(*h) + (h->plen >= PLEN_BIG ? sizeof(uint32) : 0), sizeof(mask));
		if (fin->n == DIST_BATCH || (fin->n > 0 && (uint64) fin->prefix.len + plen > DIST_PREFIX_MAX))
			flush_fused(d, slot);
		fin->off[fin->n] = fin->prefix.len;
		fin->plen[fin->n] = plen;
		fin->hash[fin->n] = h->hash64;
		fin->val[fin->n] = (uint64) h->value;
		fin->mask[fin->n++] = mask;
		if (plen > 0)
			sift_bytes_put(&fin->prefix, prefix, plen);
		return;
	}
	{
		DistIn	   *in = &d->in[slot];

		if (in->n == DIST_BATCH || (in->n > 0 && (uint64) in->prefix.len + plen > DIST_PREFIX_MAX))
			flush_slot(d, slot);
		in->off[in->n] = in->prefix.len;
		in->plen[in->n] = plen;
		in->hash[in->n] = h->hash64;
		in->val[in->n++] = (uint64) h->value;
		sift_bytes_put(&in->prefix, prefix, plen);
	}
}

void
sift_agg_par_dist_flush(SiftAggParDist *d)
{
	for (int k = 0; k < d->g->ndist; k++)
		flush_slot(d, (uint32) k);
	for (int f = 0; d->fin != NULL && f < d->g->nfused; f++)
		flush_fused(d, (uint32) f);
}

uint64
sift_agg_par_dist_count(SiftAggParDist *d, uint32 slot)
{
	AggSet	   *set = &d->g->set[0];

	sift_agg_par_dist_flush(d);
	if (set->nk == 0 && d->g->dfused != NULL && d->g->dfused[slot] >= 0)
	{
		AggAcc	   *acc = (AggAcc *) ((uint8 *) set->plain + d->g->off[d->g->dagg[slot]]);
		uint64		cnt;

		group_dist_tiered_finish(d->g, set);
		cnt = (uint64) acc->v0;
		acc->v0 = 0;
		return cnt;
	}
	if (set->nk == 0 && set->dstate.flat != NULL && set->dstate.flat[slot] != NULL)
		return sift_du64_count(set->dstate.flat[slot]);
	return group_dist_count(d->g, slot);
}

void
sift_agg_par_dist_reset(SiftAggParDist *d)
{
	for (int k = 0; k < d->g->ndist; k++)
	{
		d->in[k].n = 0;
		sift_bytes_reset(&d->in[k].prefix);
	}
	for (int f = 0; d->fin != NULL && f < d->g->nfused; f++)
	{
		d->fin[f].n = 0;
		sift_bytes_reset(&d->fin[f].prefix);
	}
}
