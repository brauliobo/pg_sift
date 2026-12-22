/*
 * agg/par/group_fold.c - the engine of the parallel Sift Aggregate (agg/par/par.h) over the groups of group.c: the state a participant folds its morsels into is a SiftAggGroup, its groups leave as records
 * and the records of other participants merge into it.
 *
 * A record is a SiftAggRecHdr and the engine's payload. A group of a set of keys is its accumulators and, for a wide key, the bytes of the key after them; the state of a set of no keys is its
 * accumulators (AGGREC_PLAIN); a row of a COUNT(DISTINCT) is the bytes of its key (AGGREC_DIST), which the owner of the hash adds to the exact set of its own state. The hash of a record is the one the
 * group has in its table (of the bytes of the value, for a set of no keys), so every record of a group (its accumulators and its distinct values) reaches the one partition that owns it and the
 * counts of the group are final there. A participant can suppress repeated keys in a small cache before forwarding them to the partition owner.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "miscadmin.h"

#include "core/test_phase.h"

#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/ext.h"
#include "agg/gpu/scan.h"
#include "agg/group/compact.h"
#include "agg/gen/gen.h"
#include "agg/par/fold.h"
#include "agg/topn/topk_run.h"
#include "core/memtrack.h"

/* MEM[MEM-AGG-17]: repeated keys may be suppressed locally. The partition owner does exact deduplication. */
#define SEEN_ENTRY_BYTES	64		/* what an entry of the set of a participant takes, to tell when it is full */

/* What a group of a table of a participant takes while the table is as full as it may be: two slots of the table (its load is at most 7/8 of a power of 2) and the state block */
#define SCAN_GROUP_BYTES(spec)	(2 * (sizeof(SiftAggSlot64) + 1) + (Size) Max((spec)->naggs, 1) * sizeof(AggAcc))

#define PAR_TAIL_CHUNK	((Size) 64 << 20)

typedef struct TailCursor
{
	int			j;
	bool		first;
} TailCursor;

/* The bytes after the accumulators of a record that its states need: the winner of a text state when it does not fit the 8 bytes of the state itself (the offsets of an arena mean nothing to another participant), and the partial state of a generic aggregate */
static bool
tail_build(const ParLocal *l, const AggAcc *acc, AggAcc *out, SiftHugeBytes *buf, TailCursor *tc)
{
	const Size	bytes = (Size) l->env->spec->naggs * sizeof(AggAcc);

	memset(out, 0, bytes);
	if (tc->first)
	{
		for (int k = 0; k < l->env->spec->naggs; k++)
		{
			const SiftAggCall *a = &l->env->spec->agg[k];
			const bool	gen_tail = group_is_gen(a) && (l->g->gen->agg[k]->sorted ? acc[k].v1 != 0 : ((acc[k].n & AGGGEN_INIT) && !(acc[k].n & AGGGEN_NULL)));
			const bool	txt_tail = group_is_text_slot(a) && acc[k].n > 0 && !(((const SiftTextSlot *) &acc[k])->pad & SIFT_TSLOT_INLINE);

			if (!gen_tail && !txt_tail)
				out[k] = acc[k];
		}
		tc->first = false;
	}
	sift_hbytes_reset(buf);
	for (; tc->j < l->env->spec->naggs; tc->j++)
	{
		const int	j = tc->j;
		const SiftAggCall *a = &l->env->spec->agg[j];

		if (group_is_gen(a))
		{
			const AggGenAgg *ga = l->g->gen->agg[j];

			if (ga->sorted)
			{
				if (acc[j].v1 == 0)
					continue;
				if (buf->len >= PAR_TAIL_CHUNK)
					return true;
				if (agg_gen_state_stream(l->g->gen, j, &acc[j], &out[j], buf, true))
					return true;
			}
			else if ((acc[j].n & AGGGEN_INIT) && !(acc[j].n & AGGGEN_NULL))
			{
				const Size	prev = buf->len;

				if (prev >= PAR_TAIL_CHUNK)
					return true;
				out[j] = acc[j];
				agg_gen_state_put(l->g->gen, j, &acc[j], buf);
				if (prev > 0 && buf->len > PAR_TAIL_CHUNK)
				{
					buf->len = prev;
					out[j] = (AggAcc) {0};
					return true;
				}
			}
		}
		else if (group_is_text_slot(a) && acc[j].n > 0 && !(((const SiftTextSlot *) &acc[j])->pad & SIFT_TSLOT_INLINE))
		{
			uint32		len;
			const char *w = sift_tslot_bytes((const SiftTextSlot *) &acc[j], &len);

			if (buf->len > 0 && buf->len + len > PAR_TAIL_CHUNK)
				return true;
			out[j] = acc[j];
			sift_hbytes_put(buf, w, len);
		}
	}
	return false;
}

static void
merge_text(ParLocal *l, const SiftAggCall *a, AggAcc *dst, const AggAcc *src, const char **tail)
{
	const SiftTextSlot *s = (const SiftTextSlot *) src;
	const bool inl = (s->pad & SIFT_TSLOT_INLINE) != 0;

	if (s->n == 0)
		return;
	group_ext_merge_text(l->g, a, dst, src, inl ? (const char *) &s->v0 : *tail);
	if (!inl)
		*tail += s->v1;
}

static void
combine_accs(ParLocal *l, AggAcc *dst, const AggAcc *src, const char *tail)
{
	const ParEnv *e = l->env;

	for (int j = 0; j < e->spec->naggs; j++)
		if (group_is_gen(&e->spec->agg[j]))
			tail = agg_gen_state_take(l->g->gen, j, &dst[j], &src[j], tail);
		else if (group_is_text_slot(&e->spec->agg[j]))
			merge_text(l, &e->spec->agg[j], &dst[j], &src[j], &tail);
		else if (group_is_ext(&e->spec->agg[j]))
			group_ext_merge(l->g, &e->spec->agg[j], &dst[j], &src[j]);
		else
			sift_agg_acc_combine(e->op[j], sift_agg_nan_op(&e->spec->agg[j]), &dst[j], &src[j]);
}

/* The routing hash of an empty grouping set in SAGG_P_RADIX_GROUPED: its AGGREC_PLAIN and AGGREC_DIST records share one partition owner */
static inline uint64
plain_set_hash(uint32 set_idx)
{
	return sift_aggk_hash1((uint64) set_idx);
}

/* The hash the group has in its table: the key of the group is in the bytes after [plen][nulls]; a set of no keys is hashed by the value in SAGG_P_RADIX_UNGROUPED_DIST and by set_idx in SAGG_P_RADIX_GROUPED */
static uint64
dist_record_hash(const ParLocal *l, uint32 set_idx, const uint8 *bytes, uint32 len)
{
	const AggSet *set = &l->g->set[set_idx];
	uint32		plen;
	uint64		nulls;

	if (set->nk == 0)
		return l->env->hdr->strategy == SAGG_P_RADIX_UNGROUPED_DIST ?
			sift_aggk_hash1(sift_aggk_hash_bytes(bytes, len)) : plain_set_hash(set_idx);
	if (l->g->gkeys != NULL)
		return group_dist_key_hash(bytes);
	memcpy(&plen, bytes, sizeof(plen));
	memcpy(&nulls, bytes + sizeof(plen), sizeof(nulls));
	return group_group_hash(set, bytes + sizeof(plen) + sizeof(nulls), plen - (uint32) sizeof(nulls), nulls);
}

static uint8 *
record_room(ParLocal *l, Size len)
{
	if (len > l->rec_cap)
	{
		l->rec_cap = sift_alloc_grow(l->rec_cap, len, "a record of a parallel aggregate");
		l->rec = l->rec == NULL ? MemoryContextAlloc(l->cx, l->rec_cap) : repalloc(l->rec, l->rec_cap);
	}
	return l->rec;
}

/* A distinct value as the record its owner adds to its exact set: the header, the key bytes, the padding; built in the one buffer of the participant and put as it is */
static void
put_dist_record(ParLocal *l, uint32 set_idx, uint32 slot, const void *bytes, uint32 len, uint64 hash, SiftAggRecPut put, void *arg)
{
	const Size	size = MAXALIGN(sizeof(SiftAggRecHdr) + (Size) len);
	uint32		rlen;
	SiftAggRecHdr h = {.set_idx = (uint16) set_idx,.flags = AGGREC_DIST,.hash64 = hash};
	uint8	   *rec;

	sift_agg_par_check_record_size(size);
	h.len = rlen = (uint32) size;
	rec = record_room(l, rlen);
	h.key.i64[0] = slot;
	h.key.i64[1] = len;
	memcpy(rec, &h, sizeof(h));
	memcpy(rec + sizeof(h), bytes, len);
	memset(rec + sizeof(h) + len, 0, rlen - sizeof(h) - len);
	put(arg, rec, rlen);
}

static void dist_flush_put(void *arg, const uint8 *rec, uint32 len);

static void
park_dist(void *arg, uint32 set_idx, uint32 slot, const void *bytes, uint32 len)
{
	ParLocal   *l = arg;
	const uint32 id = (set_idx << 16) | slot;

	if (!sift_dist_cache_seen(l->seen, sift_aggk_hash_bytes(bytes, len), id, bytes, len))
		put_dist_record(l, set_idx, slot, bytes, len, dist_record_hash(l, set_idx, bytes, len), dist_flush_put, l);
}

/* At a resize the input still owns the old array. The control array and
 * aligned slot and state arrays each need a block header and padding. */
static uint64
batch_growth(const SiftAggGroup *g, uint32 rows)
{
	sift_phase_visit(sift_resource_id(agg_parallel_fold, batch_growth_visits, count));
	uint64		growth = 0;

	for (int i = 0; i < g->nsets; i++)
	{
		const SiftSaltedHT *ht = &g->set[i].ht;
		const uint64 groups = (uint64) ht->count + rows;

		if (!g->set[i].nk || (g->fold >= 0 && !g->fold_off && i != g->fold))
			continue;
		if (groups > ht->grow_at)
		{
			uint64 cap = Max(ht->capacity, SIFT_HT_MIN_SLOTS);

			while (groups > cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN)
				cap *= 2;
			growth += cap * (sizeof(SiftAggSlot64) + 1) + 2 * SIFT_MEM_EXACT_BLOCK;
		}
		if (!ht->inline_ext && groups > ht->ext_cap)
		{
			uint64 cap = Max(ht->ext_cap, SIFT_HT_MIN_SLOTS);

			while (cap < groups)
				cap *= 2;
			growth += (cap + cap / 2 - Min(ht->ext_cap, cap / 2)) * ht->ext_stride + SIFT_MEM_EXACT_BLOCK;
		}
	}
	return growth;
}

static void
batch_to_local(void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	sift_phase_visit(sift_resource_id(agg_parallel_fold, batch_to_local_visits, count));
	ParEnv	   *e = arg;
	ParLocal   *l = e->cur;
	SiftAggGroup *g = l->g;

	l->growth = batch_growth(g, bs->n_active);
	if (l->growth && e->relief && !sift_mem_fits(sift_agg_par_local_cap(e, g->budget), sift_mem_used(&g->mt), batch_growth(g, 1)))
	{
		e->relief(e->relief_arg);
		l->growth = 0;
		const Size	held = sift_mem_used(&g->mt);
		const uint64 growth = batch_growth(g, bs->n_active);

		if (!sift_mem_fits(g->budget, held, growth))
		{
			SiftBatchSel slice = {.n_raw = bs->n_raw};
			SiftBatchIter it;
			uint32		row;

			if (bs->n_active <= 1)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("one aggregate row exceeds its share of work_mem"),
								errdetail("The group holds %zu bytes and needs " UINT64_FORMAT " more within " UINT64_FORMAT " bytes.",
										  held, growth, g->budget)));
			sift_batch_iter_init(&it, bs);
			while (sift_batch_iter_next(&it, &row))
			{
				slice.mask[row / 64] |= UINT64CONST(1) << (row % 64);
				if (++slice.n_active == (bs->n_active + 1) / 2)
				{
					batch_to_local(arg, &slice, keyvec, argvec);
					memset(slice.mask, 0, sizeof(slice.mask));
					slice.n_active = 0;
				}
			}
			if (slice.n_active)
				batch_to_local(arg, &slice, keyvec, argvec);
			return;
		}
	}
	l->growth = 0;
	sift_agg_group_update(g, bs, keyvec, argvec);
	if (e->relief)
		e->relief(e->relief_arg);
}

static SiftAggScan *
open_scan(ParEnv *e, uint32 child)
{
	const SiftAggScanSrc *src = &e->sources[child];
	MemoryContext old = MemoryContextSwitchTo(e->scan_cx);

	e->scan[child] = sift_agg_src_par(src)->begin(src->spec, src->heap, src->index, src->keys, src->nkeys, src->quals, e->snap, &e->stats, e->star, NULL, batch_to_local, e);
	sift_agg_par_begin_unit(e->hdr, e->reader, sift_agg_src_par(src), e->scan[child], child);
	MemoryContextSwitchTo(old);
	e->scan_bytes = MemoryContextMemAllocated(e->scan_cx, true);
	e->direct_bytes = MemoryContextMemAllocated(e->cx, false);
	return e->scan[child];
}

static ParLocal *
local_make(ParEnv *e, const SiftAggSpec *spec, bool whole, bool scan)
{
	ParLocal   *l = MemoryContextAllocZero(e->cx, sizeof(ParLocal));
	MemoryContext old = CurrentMemoryContext;
	const uint64 budget = sift_agg_par_share(e->hdr);

	l->env = e;
	l->cx = sift_mem_allocset_exact_create(e->cx, "sift agg parallel state");
	l->g = sift_agg_group_new_within(spec, l->cx, e->desc, budget);
	l->g->mt.parent = &e->owner;
	MemoryContextSwitchTo(l->cx);
	if (l->g->gkeys != NULL)
		sift_hbytes_init(&l->keys, l->cx);
	sift_hbytes_init(&l->tail, l->cx);
	MemoryContextSwitchTo(old);
	if (!whole)
	{
		for (int s = 0; s < l->g->nsets; s++)
			l->g->set[s].plain_row = false;
	}
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
		elog(LOG, "ADMIT %d %d make seg=%u owner=%s parent=%s request=" UINT64_FORMAT " grant=%zu class=%d live=%zu direct=%zu",
			 sift_test_phase_gate, MyProcPid, e->hdr->seg_handle, whole ? "whole" : scan ? "scan" : "merge",
			 l->g->mt.parent ? l->g->mt.parent->name : "none", budget, l->g->mt.budget, l->g->mt.cls,
			 MemoryContextMemAllocated(l->cx, true), MemoryContextMemAllocated(e->cx, false));
#endif
	e->direct_bytes = MemoryContextMemAllocated(e->cx, false);
	return l;
}

static void *
par_local_new(void *env, bool whole)
{
	ParEnv	   *e = env;

	return local_make(e, whole ? e->spec : &e->part_spec, whole, false);
}

static void *
par_scan_new(void *env)
{
	ParEnv	   *e = env;

	return local_make(e, &e->scan_spec, false, true);
}

static void
par_local_free(void *local)
{
	ParLocal   *l = local;

	const Size	peak = MemoryContextMemAllocated(l->cx, true);

	sift_agg_group_free(l->g);
	MemoryContextDelete(l->cx);
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
		elog(LOG, "ADMIT %d %d free seg=%u bytes=%zu", sift_test_phase_gate, MyProcPid, l->env->hdr->seg_handle, peak);
#endif
	pfree(l);
	sift_mem_release_os(peak);
}

static void
par_scan_hook(void *env, void (*fn) (void *arg), SiftAggRecPut put, void *arg)
{
	ParEnv	   *e = env;

	e->relief = fn;
	e->dist_put = put;
	e->relief_arg = arg;
}

static void
dist_flush_put(void *arg, const uint8 *rec, uint32 len)
{
	ParLocal   *l = arg;
	ParEnv	   *e = l->env;
	MemoryContext old = MemoryContextSwitchTo(e->cx);

	e->dist_put(e->relief_arg, rec, len);
	MemoryContextSwitchTo(old);
}

static void
scan_into(ParLocal *l)
{
	sift_phase_visit(sift_resource_id(agg_parallel_fold, scan_into_visits, count));
	ParEnv     *e = l->env;

	if (!l->scanning)
	{
		MemoryContext old = MemoryContextSwitchTo(l->cx);

		l->scanning = true;
		if (e->lean)
			l->dist_out = sift_agg_par_dist_out_new(l->g, sift_agg_par_share(e->hdr), dist_flush_put, l);
		else
		{
			if (l->g->ndist > 0)
				l->seen = palloc0(SIFT_DIST_CACHE_SLOTS * sizeof(*l->seen));
			sift_agg_group_scan_sink(l->g, park_dist, l);
		}
		MemoryContextSwitchTo(old);
	}
	e->cur = l;
}

static void
par_scan_unmatched(void *local)
{
	ParLocal   *l = local;
	ParEnv     *e = l->env;
	SiftAggScan *scan = e->scan[0] != NULL ? e->scan[0] : open_scan(e, 0);

	scan_into(l);
	sift_agg_src_par(&e->sources[0])->unmatched(scan);
}

static void
par_scan_morsel(void *local, const SiftMorsel *m, SiftAggParWorkerStats *st)
{
	sift_phase_visit(sift_resource_id(agg_parallel_fold, par_scan_morsel_visits, count));
	ParLocal   *l = local;
	ParEnv	   *e = l->env;
	SiftMorsel	range = *m;

	scan_into(l);
	while (range.n)
	{
		SiftMorsel	unit;
		const SiftParPartHdr *ref = sift_agg_par_read_unit(e->hdr, e->reader, &range, &unit);
		const uint32 k = ref->child_idx;
		SiftAggScan *scan = e->scan[k] ? e->scan[k] : open_scan(e, k);

		sift_agg_src_par(&e->sources[k])->morsel(scan, l->g, ref, unit.first, unit.n);
	}
	sift_agg_par_fold_stats(st, &e->stats, &e->seen);
	e->seen = e->stats;
	e->scan_bytes = MemoryContextMemAllocated(e->scan_cx, true);
	e->direct_bytes = MemoryContextMemAllocated(e->cx, false);
}

static uint64
par_local_load(const void *local)
{
	const ParLocal *l = local;
	const SiftAggGroup *g = l->g;
	uint64		bytes = g->tx.cap + (g->gen != NULL ? agg_gen_bytes(g->gen) : 0) + l->rec_cap + l->tail.cap + l->keys.cap;

	if (g->gkeys != NULL)
		bytes += sift_agg_genkeys_bytes(g->gkeys);

	if (l->scanning && g->ndist > 0)
		bytes += group_dist_live_bytes(g) +
			(l->env->lean ? sift_agg_par_dist_load(l->dist_out) : SIFT_DIST_CACHE_SLOTS * sizeof(*l->seen) + group_dist_dict_load(g) * SEEN_ENTRY_BYTES);
	for (int s = 0; s < g->nsets; s++)
		bytes += g->set[s].nk > 0 ? sift_ht_bytes(&g->set[s].ht) + group_compact_bytes(&g->set[s]) : 0;
	return Max(bytes, MemoryContextMemAllocated(l->cx, true)) + l->growth;
}

static uint64
par_local_groups(const void *local)
{
	const SiftAggGroup *g = ((const ParLocal *) local)->g;
	uint64		n = 0;

	for (int s = 0; s < g->nsets; s++)
		n += g->set[s].ht.count;
	return n;
}

/* What an export leaves: the tables at the size a spill leaves them, the text winners gone with the groups that held them, so that the next groups start from nothing and a table that was full is not full again;
 * the record and tail buffers go too, as large as the widest record of the export */
static void
release_exported(ParLocal *l)
{
	SiftAggGroup *g = l->g;
	MemoryContext old = MemoryContextSwitchTo(l->cx);

	if (l->rec != NULL)
		pfree(l->rec);
	l->rec = NULL;
	l->rec_cap = 0;
	if (g->gkeys != NULL)
	{
		sift_hbytes_free(&l->keys);
		sift_hbytes_init(&l->keys, l->cx);
	}
	sift_hbytes_free(&l->tail);
	sift_hbytes_init(&l->tail, l->cx);
	MemoryContextSwitchTo(old);
	group_reset_state(g, AGG_RESET_EXPORT);
}

static void
export_plain(ParLocal *l, int s, SiftAggRecPut put, void *arg)
{
	AggSet	   *set = &l->g->set[s];
	const Size	accs = (Size) l->env->spec->naggs * sizeof(AggAcc);
	AggAcc	   *out = palloc(accs);
	TailCursor	tc = {0, true};
	bool		more;
	SiftAggRecHdr h = {.set_idx = (uint16) s,.flags = AGGREC_PLAIN,.hash64 = plain_set_hash((uint32) s)};

	do
	{
		uint8	   *rec;
		Size		len;

		more = l->env->has_tail && tail_build(l, set->plain, out, &l->tail, &tc);
		len = MAXALIGN(sizeof(SiftAggRecHdr) + accs + l->tail.len);
		sift_agg_par_check_record_size(len);
		h.len = (uint32) len;
		rec = record_room(l, len);
		memcpy(rec, &h, sizeof(h));
		memcpy(rec + sizeof(h), l->env->has_tail ? out : set->plain, accs);
		memset(rec + sizeof(h) + accs, 0, len - sizeof(h) - accs);
		if (l->tail.len > 0)
			memcpy(rec + sizeof(h) + accs, l->tail.buf, l->tail.len);
		put(arg, rec, h.len);
	} while (more);
	pfree(out);
	memset(set->plain, 0, accs);
}

StaticAssertDecl(sizeof(SiftAggRecHdr) % 8 == 0 && sizeof(AggAcc) % 8 == 0, "a record of an inline key and no tail is a whole number of 8 bytes");

/* A group of an inline key with no tail is a record of one length, built in the room the transport gives; false when it has none that size */
static bool
export_fixed(ParLocal *l, const SiftAggRecSink *sink, const AggSet *set, int s, const SiftAggSlot64 *slot)
{
	const Size	accs = (Size) l->env->spec->naggs * sizeof(AggAcc),
				len = sizeof(SiftAggRecHdr) + accs;
	const SiftAggRecHdr h = {.len = (uint32) len,.set_idx = (uint16) s,.hash64 = slot->hash64,.key = slot->key};
	uint8	   *rec = sink->room(sink->arg, slot->hash64, (uint32) len);

	if (rec == NULL)
		return false;
	memcpy(rec, &h, sizeof(h));
	memcpy(rec + sizeof(h), sift_ht_ext(&set->ht, slot), accs);
	return true;
}

static void
export_groups(ParLocal *l, int s, const SiftAggRecSink *sink)
{
	AggSet	   *set = &l->g->set[s];
	const Size	accs = (Size) l->env->spec->naggs * sizeof(AggAcc),
				base = sizeof(SiftAggRecHdr) + accs;
	const bool	datum_keys = l->g->gkeys != NULL;
	AggAcc	   *out = l->env->has_tail ? palloc(accs) : NULL;
	const bool	fixed = !datum_keys && !set->wide && !l->env->has_tail && sink->room != NULL;
	const SiftAggSlot64 *slot;
	const bool	compact = set->cmp != NULL;

	group_compact_flush(l->g, set);
	SIFT_HT_FOREACH(&set->ht, slot)
	{
		Size		klen = 0;
		const uint8 *kbytes;
		const AggAcc *acc;
		TailCursor	tc = {0, true};
		bool		more;
		SiftAggRecHdr h = {.set_idx = (uint16) s,.flags = set->wide ? AGGREC_WIDE : 0,.hash64 = slot->hash64,.key = slot->key};

		if (fixed && export_fixed(l, sink, set, s, slot))
			continue;
		if (datum_keys)
		{
			int64		key[SIFT_AGG_MAX_KEYS];
			SiftAggStrIn str[SIFT_AGG_MAX_KEYS];
			uint64		nulls;

			group_slot_keys(l->g, set, &set->ht, slot, key, str, &nulls);
			sift_hbytes_reset(&l->keys);
			h.hash64 = group_keys_put(l->g, set, key, str, nulls, &l->keys);
			h.flags = AGGREC_DATUM_KEYS;
			h.key.i64[0] = (int64) nulls;
			kbytes = l->keys.buf;
			klen = l->keys.len;
		}
		else
		{
			uint32		wklen = 0;

			kbytes = set->wide ? sift_ht_wide_key(&set->ht, slot, &wklen) : NULL;
			klen = wklen;
		}
		acc = (const AggAcc *) sift_ht_ext(&set->ht, slot);
		if (h.flags & AGGREC_WIDE)
		{
			h.key.i64[0] = (int64) slot->key.wide.key_nulls;
			h.key.i64[1] = (int64) klen;
		}
		do
		{
			uint8	   *rec;
			Size		rlen;

			more = l->env->has_tail && tail_build(l, acc, out, &l->tail, &tc);
			rlen = MAXALIGN(base + klen + l->tail.len);
			sift_agg_par_check_record_size(rlen);
			h.len = (uint32) rlen;
			rec = record_room(l, rlen);
			memset(rec + base + klen, 0, rlen - base - klen);
			if (klen > 0)
				memcpy(rec + base, kbytes, klen);
			if (l->tail.len > 0)
				memcpy(rec + base + klen, l->tail.buf, l->tail.len);
			memcpy(rec, &h, sizeof(h));
			memcpy(rec + sizeof(h), out == NULL ? acc : out, accs);
			sink->put(sink->arg, rec, h.len);
		} while (more);
	}
	if (out != NULL)
		pfree(out);
	sift_ht_clear(&set->ht);
	if (sift_ht_bytes(&set->ht) >= sift_agg_par_share(l->env->hdr) && set->ht.capacity > SIFT_HT_MIN_SLOTS)
		sift_ht_shrink_to(&set->ht, Max(set->ht.capacity / 2, SIFT_HT_MIN_SLOTS));
	if (compact)
		set->cmp_off = false;
}

static void
par_local_export(void *local, const SiftAggRecSink *sink)
{
	ParLocal   *l = local;

	if (l->scanning && l->g->ndist > 0)
	{
		SiftAggRecPut saved_put = l->env->dist_put;
		void	   *saved_arg = l->env->relief_arg;

		l->env->dist_put = sink->put;
		l->env->relief_arg = sink->arg;
		for (int s = 0; s < l->g->nsets; s++)
			group_dist_flush_set(l->g, &l->g->set[s]);
		l->env->dist_put = saved_put;
		l->env->relief_arg = saved_arg;
	}
	group_sets_settle(l->g);
	if (sift_agg_group_may_overflow(l->g))
		pg_atomic_write_u32(&l->env->hdr->overflow_risk, 1);
	if (l->scanning && l->env->lean)
		sift_agg_par_dist_export(l->dist_out, sink->put, sink->arg);
	else if (l->seen != NULL)
		group_dist_dict_drain(l->g, park_dist, l);
	if (l->g->gen != NULL)
		agg_gen_hold(l->g->gen);
	for (int s = 0; s < l->g->nsets; s++)
		if (l->g->set[s].nk == 0)
			export_plain(l, s, sink->put, sink->arg);
		else
			export_groups(l, s, sink);
	release_exported(l);
}

/* Merges one record into the state, in the memory context of its group; true when it was a group record (the memory of the groups is then to be checked) */
static bool
merge_record(ParLocal *l, const uint8 *rec)
{
	SiftAggGroup *g = l->g;
	const SiftAggRecHdr *h = (const SiftAggRecHdr *) rec;
	AggSet	   *set;
	const AggAcc *accs = (const AggAcc *) (rec + sizeof(*h));
	const uint8 *key_bytes = rec + sizeof(*h) + (Size) l->env->spec->naggs * sizeof(AggAcc);
	const char *tail = (const char *) key_bytes;
	SiftAggSlot64 *slot;
	bool		found;

	if (h->flags & AGGREC_DIST_INT)
	{
		if (l->dist == NULL)
			l->dist = sift_agg_par_dist_new(g);
		sift_agg_par_dist_add(l->dist, rec);
		return false;
	}
	set = &g->set[h->set_idx];
	if (h->flags & AGGREC_DIST)
	{
		const uint8 *key = rec + sizeof(*h);
		const uint32 len = (uint32) h->key.i64[1];

		group_dist_add(g, set, (uint32) h->key.i64[0], key, len);
		return false;
	}
	if (h->flags & AGGREC_PLAIN)
	{
		combine_accs(l, set->plain, accs, (const char *) key_bytes);
		set->plain_row = true;
		return false;
	}
	if (h->flags & AGGREC_DATUM_KEYS)
		slot = group_keys_take(g, set, &set->ht, (uint64) h->key.i64[0], &tail);
	else if (h->flags & AGGREC_WIDE)
	{
		tail += (uint32) h->key.i64[1];
		slot = sift_ht_upsert_wide(&set->ht, h->hash64, key_bytes, (uint32) h->key.i64[1], (uint64) h->key.i64[0], &found);
	}
	else
		slot = sift_ht_upsert(&set->ht, h->hash64, &h->key, &found);
	combine_accs(l, (AggAcc *) sift_ht_ext(&set->ht, slot), accs, tail);
	return true;
}

static void
par_local_merge(void *local, const uint8 *rec)
{
	ParLocal   *l = local;
	MemoryContext old = MemoryContextSwitchTo(l->g->cx);

	group_sets_unfold(l->g);
	for (int s = 0; s < l->g->nsets; s++)
		group_compact_flush(l->g, &l->g->set[s]);
	if (merge_record(l, rec))
		group_spill_if_over(l->g);
	MemoryContextSwitchTo(old);
}

#define MERGE_BATCH		32

/* The records of one set with an inline key, whose groups one upsert finds together */
typedef struct MergeBatch
{
	uint32		n;
	uint32		set_idx;
	const uint8 *rec[MERGE_BATCH];
	uint64		hash[MERGE_BATCH];
	SiftInlineKey16 key[MERGE_BATCH];
	SiftAggSlot64 *slot[MERGE_BATCH];
} MergeBatch;

static void
batch_flush(ParLocal *l, MergeBatch *b)
{
	AggSet	   *set = &l->g->set[b->set_idx];
	const Size	accs = (Size) l->env->spec->naggs * sizeof(AggAcc);

	if (b->n == 0)
		return;
	sift_ht_upsert_batch(&set->ht, b->hash, b->key, b->n, b->slot);
	for (uint32 i = 0; i < b->n; i++)
		combine_accs(l, (AggAcc *) sift_ht_ext(&set->ht, b->slot[i]), (const AggAcc *) (b->rec[i] + sizeof(SiftAggRecHdr)), (const char *) (b->rec[i] + sizeof(SiftAggRecHdr) + accs));
	b->n = 0;
}

static inline bool
batchable(const ParLocal *l, const SiftAggRecHdr *h)
{
	return !(h->flags & (AGGREC_WIDE | AGGREC_DIST | AGGREC_PLAIN | AGGREC_DIST_INT | AGGREC_DATUM_KEYS)) && l->g->set[h->set_idx].ht.lock_at == 0;
}

static void
par_local_merge_block(void *local, const uint8 *block, uint32 len)
{
	ParLocal   *l = local;
	MemoryContext old = MemoryContextSwitchTo(l->g->cx);
	MergeBatch	b = {0};
	bool		groups = false;

	group_sets_unfold(l->g);
	for (int s = 0; s < l->g->nsets; s++)
		group_compact_flush(l->g, &l->g->set[s]);
	for (uint32 off = 0; off < len;)
	{
		const SiftAggRecHdr *h = (const SiftAggRecHdr *) (block + off);

		if (!batchable(l, h))
		{
			batch_flush(l, &b);
			groups |= merge_record(l, block + off);
		}
		else
		{
			if (b.n > 0 && b.set_idx != h->set_idx)
				batch_flush(l, &b);
			b.set_idx = h->set_idx;
			b.rec[b.n] = block + off;
			b.hash[b.n] = h->hash64;
			b.key[b.n++] = h->key;
			groups = true;
			if (b.n == MERGE_BATCH)
				batch_flush(l, &b);
		}
		off += h->len;
	}
	batch_flush(l, &b);
	if (groups)
		group_spill_if_over(l->g);
	MemoryContextSwitchTo(old);
}

/* A partition of at most n groups: the tables of its sets take them (a quarter of the memory of the groups at most) without growing */
static void
par_local_presize(void *local, uint64 n)
{
	ParLocal   *l = local;
	SiftAggGroup *g = l->g;
	MemoryContext old = MemoryContextSwitchTo(g->cx);
	const uint64 room = g->budget > g->dist_budget ? (g->budget - g->dist_budget) / 4 / (sizeof(SiftAggSlot64) + 1 + g->stride) : 0;

	if (g->ndist == 0 && !l->env->lean)
		for (int s = 0; s < g->nsets; s++)
			if (g->set[s].nk > 0)
				sift_ht_presize(&g->set[s].ht, (uint32) Min(Min(n, room), UINT32_MAX));
	MemoryContextSwitchTo(old);
}

static void
par_local_bound(void *local)
{
	ParLocal   *l = local;

	l->g->dist_put = NULL;
	l->g->dist_arg = NULL;
	if (l->g->gen != NULL)
		l->g->gen->limit = l->g->budget;
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
		elog(LOG, "ADMIT %d %d bound grant=" UINT64_FORMAT, sift_test_phase_gate, MyProcPid, l->g->budget);
#endif
}

static void
par_local_finish(void *local)
{
	ParLocal   *l = local;
	MemoryContext old = MemoryContextSwitchTo(l->g->cx);

	if (l->dist != NULL)
		sift_agg_par_dist_flush(l->dist);
	MemoryContextSwitchTo(old);
	sift_agg_group_finish(l->g);
}

static bool
par_local_next(void *local, Datum *values, bool *isnull)
{
	ParLocal   *l = local;
	MemoryContext old = MemoryContextSwitchTo(l->env->tuple_cx);
	const bool	got = sift_agg_group_next(l->g, values, isnull);

	MemoryContextSwitchTo(old);
	return got;
}

static void
par_local_offer(void *local, SiftAggTopKRun *topk)
{
	sift_agg_topk_run_offer_groups(topk, ((ParLocal *) local)->g, NULL, NULL, NULL);
}

static uint64
par_local_dist_count(const void *local, uint32 slot)
{
	const ParLocal *l = local;
	SiftAggGroup *g = l->g;
	MemoryContext old = MemoryContextSwitchTo(g->cx);
	const uint64 n = l->dist != NULL ? sift_agg_par_dist_count(l->dist, slot) : group_dist_count(g, slot);

	MemoryContextSwitchTo(old);
	return n;
}

static bool
par_local_reset(void *local)
{
	ParLocal   *l = local;

	if (l->g->spilled || l->g->frozen)
		return false;
	if (l->dist != NULL)
		sift_agg_par_dist_reset(l->dist);
	group_reset_state(l->g, AGG_RESET_RECYCLE);
	return true;
}

/* a sum or avg of DISTINCT values has the sums of the partitions instead (par_local_take_sums) */
static void
par_local_set_dist(void *local, uint32 slot, uint64 total)
{
	SiftAggGroup *g = ((ParLocal *) local)->g;

	if (!group_dist_valued(g, slot))
		g->set[0].plain[g->dagg[slot]].v0 = total;
}

static void
par_local_take_sums(void *into, const void *from)
{
	const ParLocal *f = from;
	SiftAggGroup *t = ((ParLocal *) into)->g;

	for (int k = 0; k < f->g->ndist; k++)
		if (group_dist_valued(f->g, (uint32) k))
			sift_agg_acc_combine(f->env->op[f->g->dagg[k]], sift_agg_nan_op(&f->env->spec->agg[f->g->dagg[k]]), &t->set[0].plain[f->g->dagg[k]],
								 &f->g->set[0].plain[f->g->dagg[k]]);
}

void
sift_agg_par_engine_make(SiftAggParEngine *eng, const SiftAggSpec *spec, MemoryContext cx, MemoryContext tuple_cx, TupleDesc desc, SiftAggParDsmHdr *hdr, const SiftAggScanSrc *sources,
						struct SiftAggStarRun *star, Snapshot snap)
{
	ParEnv	   *e = MemoryContextAllocZero(cx, sizeof(ParEnv));

	e->spec = spec;
	e->part_spec = *spec;
	e->part_spec.groups_est = spec->groups_est / Max(hdr->radix_nparts, 1U);
	e->scan_spec = *spec;
	e->scan_spec.groups_est = Min(spec->groups_est, sift_agg_par_share(hdr) / SCAN_GROUP_BYTES(spec));
	e->cx = cx;
	e->scan_cx = sift_mem_allocset_exact_create(cx, "sift agg parallel scan");
	e->desc = desc;
	e->tuple_cx = tuple_cx;
	e->hdr = hdr;
	sift_mem_init_slice(&e->owner, "agg_participant", cx, false, SIFT_BUDGET_HASH_MEM, hdr->mem_budget.slot_bytes);
	sift_mem_init_slice(&e->scan_mt, "agg_scan", e->scan_cx, false, SIFT_BUDGET_HASH_MEM, hdr->mem_budget.slot_bytes);
	e->scan_mt.parent = &e->owner;
	e->sources = sources;
	e->star = star;
	e->nsources = hdr->n_children;
	e->snap = snap;
	e->reader = sift_agg_par_reader(hdr);
	e->scan = e->nsources > 0 ? MemoryContextAllocZero(cx, e->nsources * sizeof(SiftAggScan *)) : NULL;
	e->lean = sift_agg_par_dist_lean(spec);
	e->op = MemoryContextAlloc(cx, Max(spec->naggs, 1) * sizeof(AggAccOp));
	for (int j = 0; j < spec->naggs; j++)
	{
		e->op[j] = group_acc_op(&spec->agg[j]);
		e->has_tail |= sift_agg_has_record_tail(&spec->agg[j]);
	}
	*eng = (SiftAggParEngine) {.env = e,.local_new = par_local_new,.scan_new = par_scan_new,.local_free = par_local_free,.scan_hook = par_scan_hook,.scan_morsel = par_scan_morsel,
		.local_load = par_local_load,.local_groups = par_local_groups,.local_export = par_local_export,.local_merge = par_local_merge,.local_merge_block = par_local_merge_block,.local_presize = par_local_presize,
		.local_bound = par_local_bound,.local_finish = par_local_finish,.local_next = par_local_next,.local_offer = par_local_offer,.local_dist_count = par_local_dist_count,.local_set_dist = par_local_set_dist,
		.local_take_sums = par_local_take_sums,.local_reset = par_local_reset};
	for (int d = 0; spec->ext != NULL && d < spec->ext->ndims; d++)
		if (sift_star_preserves_dim(spec->ext->dim[d].mode))
			eng->scan_unmatched = par_scan_unmatched;
}

uint64
sift_agg_par_local_cap(const void *env, uint64 budget)
{
	const ParEnv *e = env;
	const uint64 slot = e->hdr->mem_budget.slot_bytes;
	const Size	fixed = e->direct_bytes + Min(e->scan_bytes, SIFT_PAR_SCAN_BYTES);
	const uint64 owners = e->hdr->strategy == SAGG_P_RADIX_UNGROUPED_DIST ? 2 : 1;

	return slot == 0 ? budget : Min(budget, Max(slot > fixed ? (slot - fixed) / owners : 0, SIFT_PAR_MIN_SHARE_BYTES));
}

SiftAggGroup *
sift_agg_par_local_group(void *local)
{
	ParLocal   *l = local;

	scan_into(l);
	return l->g;
}

void
sift_agg_par_merge_group(SiftAggParRun *r, SiftAggGroup *group)
{
	ParLocal	into = {.env = r->eng->env,.g = group};

	for (int s = 0; s < group->nsets; s++)
		if (group->set[s].nk > 0)
			group_table_only(group, &group->set[s]);
	for (uint32 p = 0; p < r->coord->n_parts; p++)
		sift_agg_par_merge_part(r, &into, p);
	if (into.dist != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(group->cx);

		sift_agg_par_dist_flush(into.dist);
		MemoryContextSwitchTo(old);
	}
}

void
sift_agg_par_engine_end(SiftAggParEngine *eng)
{
	ParEnv	   *e = eng->env;

	for (uint32 k = 0; k < e->nsources; k++)
	{
		if (e->scan[k] != NULL)
		{
			sift_agg_src_par(&e->sources[k])->end(e->scan[k]);
#ifdef SIFT_TESTING
			if (sift_test_phase_gate)
				elog(LOG, "ADMIT %d %d source_end child=%u", sift_test_phase_gate, MyProcPid, k);
#endif
		}
		e->scan[k] = NULL;
	}
	sift_agg_par_reader_close(e->reader);
	e->reader = NULL;
}
