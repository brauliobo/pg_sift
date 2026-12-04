/*
 * agg/group/dist.c - count(DISTINCT) of the groups of Sift Aggregate through the exact set of agg/distinct/distinct.h: any number of such aggregates in a statement, on one column or on a row of several
 * (COUNT(DISTINCT (a, b))), with or without keys, whatever the number of groups.
 *
 * Each set of keys (a plain GROUP BY is one; GROUPING SETS, ROLLUP and CUBE have one each) has one SiftDistinct whose slots are the COUNT(DISTINCT) aggregates of the statement. A set with no keys
 * counts in them as the set of an ungrouped aggregate does. A set with keys holds the bytes of the group in each key (its nulls and its key bytes, the prefix of agg/distinct/distinct.h): the group has no
 * number, which is what lets its accumulators leave for a temporary file when the groups outgrow their share of memory and come back merged. When the scan ends, the set hands the counts of each
 * (aggregate, group), in pieces, to dist_emit, which adds them to the accumulator of the group: AggAcc.v0 of a COUNT(DISTINCT) is a count that merges by addition like COUNT.
 */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/datum.h"
#include "agg/gpu/scan.h"
#include "agg/ht/ht.h"
#include "agg/group/int.h"
#include "agg/group/compact.h"

static bool dist_by_row(const SiftAggCall *a);

void
group_dist_init(SiftAggGroup *g)
{
	const SiftAggSpec *spec = g->spec;
	int			k = 0;
	bool		has_valued = false;

	g->dslot = palloc(Max(spec->naggs, 1) * sizeof(int));
	g->dagg = palloc(Max(spec->naggs, 1) * sizeof(int));
	for (int j = 0; j < spec->naggs; j++)
	{
		g->dslot[j] = -1;
		if (sift_agg_kind_distinct(spec->agg[j].kind))
		{
			g->dagg[k] = j;
			has_valued |= sift_agg_kind_valued(spec->agg[j].kind);
			g->dslot[j] = k++;
		}
	}
	g->ndist = k;
	if (has_valued)
	{
		g->dvalued_words = (uint32) ((k + 63) / 64);
		g->dvalued = palloc0(g->dvalued_words * sizeof(uint64));
		for (int i = 0; i < k; i++)
			if (sift_agg_kind_valued(spec->agg[g->dagg[i]].kind))
				g->dvalued[i >> 6] |= UINT64CONST(1) << (i & 63);
	}
	g->dist_only = spec->naggs == 1 && spec->agg[0].kind == SAGG_COUNT_DISTINCT && !dist_by_row(&spec->agg[0]);
	g->dist_budget = k > 0 ? Min(g->budget / 2, (uint64) work_mem * 1024) : 0;
	sift_dkey_init(&g->dkey, g->cx);
	sift_dkey_init(&g->pkey, g->cx);
	group_dist_fused_init(g);
}

/* The state block of the group a prefix of its nulls and key bytes names in a grouped set: the group is made when it has none */
static uint8 *
group_state(AggSet *set, const uint8 *prefix, uint32 plen)
{
	SiftAggSlot64 *s;
	uint64		nulls;

	Assert(set->cmp == NULL);
	memcpy(&nulls, prefix, sizeof(nulls));
	if (set->owner->gkeys != NULL)
	{
		const char *keys = (const char *) prefix + 2 * sizeof(uint64);

		return sift_ht_ext(&set->ht, group_keys_take(set->owner, set, &set->ht, nulls, &keys));
	}
	sift_ht_reserve(&set->ht, 1);
	if (set->wide)
	{
		const uint8 *key = prefix + sizeof(nulls);
		const uint32 klen = plen - (uint32) sizeof(nulls);
		bool		found;

		s = sift_ht_upsert_wide(&set->ht, sift_aggk_hash1(sift_aggk_hash_bytes(key, klen) ^ nulls), key, klen, nulls, &found);
	}
	else if (set->packed)
	{
		SiftInlineKey16 ik;
		uint64		h = 0;

		memcpy(&ik, prefix + sizeof(nulls), sizeof(ik));
		h = sift_pack_hash(&ik);
		sift_ht_upsert_batch(&set->ht, &h, &ik, 1, &s);
	}
	else
	{
		SiftInlineKey16 ik;
		uint64		h;

		memcpy(&ik.i64[0], prefix + sizeof(nulls), sizeof(int64));
		ik.i64[1] = (int64) nulls;
		h = sift_aggk_hash1((uint64) ik.i64[0]);
		sift_ht_upsert_batch(&set->ht, &h, &ik, 1, &s);
	}
	return sift_ht_ext(&set->ht, s);
}

/* The bytes of a group in a grouped set, added to its accumulator as a piece of the count of aggregate dagg[slot] */
static void
dist_emit(void *arg, uint32 slot, const uint8 *prefix, uint32 plen, uint64 count)
{
	AggSet	   *set = arg;
	SiftAggGroup *g = set->owner;

	uint8	   *state;

	if (group_dist_valued(g, slot))
		return;
	state = group_state(set, prefix, plen);
	if (slot < (uint32) g->ndist)
		((AggAcc *) (state + g->off[g->dagg[slot]]))->v0 += count;
	group_spill_if_over(g);
}

/* A distinct value (the key of agg/distinct/distinct.h: a tag byte and the 8 bytes of an integer, or the bits of a float) joins the sum of its group */
static void
add_value(const SiftAggCall *a, AggAcc *acc, const uint8 *value)
{
	int64		x;

	memcpy(&x, value + 1, sizeof(x));
	if (sift_agg_class(a->arg.typid) == SAGG_C_F64)
	{
		double		d;

		memcpy(&d, &x, sizeof(d));
		group_sum_f64(acc, d);
	}
	else
	{
		SiftI128	s = acc_i128(acc);

		sift_i128_add(&s, sift_i128_of_i64(x));
		acc_set_i128(acc, s);
	}
	acc->n++;
}

/* A distinct key of a slot that adds its values: [plen][prefix][value] in a grouped set, the value alone in one of no keys */
static void
value_visit(void *arg, uint32 slot, const void *key, uint32 len)
{
	AggSet	   *set = arg;
	SiftAggGroup *g = set->owner;
	const SiftAggCall *a = &g->spec->agg[g->dagg[slot]];
	const uint8 *k = key;
	uint32		plen;

	if (set->nk == 0)
	{
		add_value(a, &set->plain[g->dagg[slot]], k);
		return;
	}
	memcpy(&plen, k, sizeof(plen));
	add_value(a, (AggAcc *) (group_state(set, k + sizeof(plen), plen) + g->off[g->dagg[slot]]), k + sizeof(plen) + plen);
	group_spill_if_over(g);
}

uint64
group_dist_key_hash(const uint8 *key)
{
	uint64		hash;

	memcpy(&hash, key + sizeof(uint32) + sizeof(uint64), sizeof(hash));
	return hash;
}

static bool
group_dist_key_equal(void *arg, const uint8 *a, uint32 alen, const uint8 *b, uint32 blen)
{
	const AggSet *set = arg;
	SiftAggGroup *g = set->owner;
	uint32		aplen;
	uint32		bplen;
	uint64		anulls;
	uint64		bnulls;
	const char *pa;
	const char *pb;

	memcpy(&aplen, a, sizeof(aplen));
	memcpy(&bplen, b, sizeof(bplen));
	aplen += sizeof(aplen);
	bplen += sizeof(bplen);
	if (alen - aplen != blen - bplen || memcmp(a + aplen, b + bplen, alen - aplen) != 0)
		return false;
	memcpy(&anulls, a + sizeof(uint32), sizeof(anulls));
	memcpy(&bnulls, b + sizeof(uint32), sizeof(bnulls));
	if (anulls != bnulls)
		return false;
	pa = (const char *) a + sizeof(uint32) + 2 * sizeof(uint64);
	pb = (const char *) b + sizeof(uint32) + 2 * sizeof(uint64);
	for (int i = 0; i < set->nk; i++)
	{
		const int	k = set->kidx[i];
		uint32		len = sizeof(int64);

		if ((anulls >> i) & 1)
			continue;
		if (sift_agg_genkeys_is(g->gkeys, k))
		{
			if (!sift_agg_genkeys_equal(g->gkeys, k, &pa, &pb))
				return false;
			continue;
		}
		if (sift_agg_class(g->spec->key[k].typid) == SAGG_C_TEXT)
		{
			uint32		other;

			memcpy(&len, pa, sizeof(len));
			memcpy(&other, pb, sizeof(other));
			if (len != other)
				return false;
			pa += sizeof(len);
			pb += sizeof(other);
		}
		if (memcmp(pa, pb, len) != 0)
			return false;
		pa += len;
		pb += len;
	}
	return true;
}

SiftDistinct *
group_dist_dist_of(SiftAggGroup *g, AggSet *set)
{
	if (set->dist == NULL)
	{
		const uint64 budget = g->dist_budget / (uint64) g->nsets;

		set->dist = set->nk == 0 ? sift_distinct_create(g->cx, budget) : sift_distinct_create_grouped(g->cx, budget, dist_emit, set);
		if (set->nk > 0 && g->gkeys != NULL)
			sift_distinct_group_keys(set->dist, group_dist_key_hash, group_dist_key_equal);
		if (g->dvalued != NULL)
			sift_distinct_visit_values(set->dist, g->dvalued, g->dvalued_words, value_visit, set);
	}
	return set->dist;
}

#define dist_of(g, set) group_dist_dist_of((g), (set))

static void
move_value(void *arg, uint64 v)
{
	const struct
	{
		SiftDistinct *d;
		uint32		slot;
	}		   *to = arg;

	sift_distinct_add_u64(to->d, to->slot, v);
}

static void
flat_move(SiftAggGroup *g, AggSet *set, uint32 slot)
{
	struct
	{
		SiftDistinct *d;
		uint32		slot;
	}			to = {dist_of(g, set), slot};

	sift_du64_each(set->flat[slot], move_value, &to);
	group_dist_note_peak(g);
	sift_du64_free(set->flat[slot]);
	set->flat[slot] = NULL;
	set->flat_moved[slot] = true;
}

static void
flat_add(SiftAggGroup *g, AggSet *set, uint32 slot, const uint64 *vals, uint32 n)
{
	uint32		done = 0;

	if (set->flat == NULL)
	{
		set->flat = MemoryContextAllocZero(g->cx, g->ndist * sizeof(SiftDistinctU64 *));
		set->flat_moved = MemoryContextAllocZero(g->cx, g->ndist * sizeof(bool));
	}
	if (!set->flat_moved[slot])
	{
		if (set->flat[slot] == NULL)
			set->flat[slot] = sift_du64_create(g->cx, g->dist_budget / ((uint64) g->nsets * g->ndist));
		done = sift_du64_add(set->flat[slot], vals, n);
		if (done == n)
			return;
		flat_move(g, set, slot);
	}
	for (uint32 i = done; i < n; i++)
		sift_distinct_add_u64(dist_of(g, set), slot, vals[i]);
}

/* the values of the aggregate go to the exact set as the bytes of a row: it has columns beyond the first, its values are no integers, or the set hands them to a sum */
static bool
dist_by_row(const SiftAggCall *a)
{
	const SiftAggClass cls = sift_agg_col_class(&a->arg);

	return a->nxcols > 0 || !(cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL) || sift_agg_kind_valued(a->kind);
}

/* the columns of the row r of aggregate j after what is in the key */
static void
append_row(SiftAggGroup *g, const SiftAggCall *a, int j, SiftVec *const *argvec, uint16 r)
{
	sift_dkey_vec(&g->dkey, argvec[j], r, NULL);
	for (int c = 0; c < a->nxcols; c++)
		sift_dkey_vec(&g->dkey, argvec[sift_agg_agg_xvec(g->spec, j) + c], r, NULL);
}

/* A string the dictionary path holds that must leave it (its cap, or a dictionary that is not in byte order): a row of the set */
static void
dict_emit(void *arg, const void *bytes, uint32 len)
{
	AggDictSlot *ds = arg;
	SiftAggGroup *g = ds->g;

	ds->mixed = true;
	sift_dkey_reset(&g->dkey);
	sift_dkey_bytes(&g->dkey, bytes, len);
	if (g->dist_put != NULL)
		g->dist_put(g->dist_arg, (uint32) (ds->set - g->set), ds->slot, g->dkey.buf, g->dkey.len);
	else
		sift_distinct_add_dkey(dist_of(g, ds->set), ds->slot, &g->dkey);
}

static AggDictSlot *
dict_slot_of(SiftAggGroup *g, AggSet *set, uint32 slot)
{
	if (set->dict == NULL)
	{
		set->dict = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(AggDictSlot));
		for (int k = 0; k < g->ndist; k++)
			set->dict[k] = (AggDictSlot) {.g = g,.set = set,.slot = (uint32) k};
	}
	return &set->dict[slot];
}

static AggDictSlot *
dict_slot(SiftAggGroup *g, AggSet *set, uint32 slot)
{
	AggDictSlot *ds = dict_slot_of(g, set, slot);

	if (ds->seen == NULL)
		ds->seen = sift_dictseen_create(g->cx, (g->dist_put == NULL ? g->dist_budget / 2 : (uint64) work_mem * 1024) / ((uint64) g->nsets * g->ndist));
	return ds;
}

/* The codes of a batch of a column the parts code by dictionaries: false when the dictionary is too large, and the rows are read as strings */
static bool
dict_batch(SiftAggGroup *g, AggSet *set, int j, const SiftVec *v, uint16 n_raw, const uint64 *take)
{
	AggDictSlot *ds = dict_slot(g, set, (uint32) g->dslot[j]);

	return sift_dictseen_batch(ds->seen, v->dict, v->data, take, v->all_valid ? NULL : v->valid, n_raw, dict_emit, ds);
}

typedef struct DrainArg
{
	AggDictSlot *ds;
	AggDistKeyFn fn;
	void	   *arg;
} DrainArg;

static void
drain_emit(void *arg, const void *bytes, uint32 len)
{
	const DrainArg *da = arg;
	SiftAggGroup *g = da->ds->g;

	sift_dkey_reset(&g->dkey);
	sift_dkey_bytes(&g->dkey, bytes, len);
	da->fn(da->arg, (uint32) (da->ds->set - g->set), da->ds->slot, g->dkey.buf, g->dkey.len);
}

bool
group_dist_dict_only(const SiftAggGroup *g)
{
	if (g->nsets != 1 || g->set[0].nk != 0 || g->nfilters != 0 || g->spec->naggs == 0)
		return false;
	for (int j = 0; j < g->spec->naggs; j++)
	{
		const SiftAggCall *a = &g->spec->agg[j];

		if (a->kind != SAGG_COUNT_DISTINCT || a->nxcols != 0 || a->arg.derive != 0 || a->fclause != 0)
			return false;
	}
	return true;
}

bool
group_dist_dict_fits(const SiftDictSrc *src)
{
	return sift_dictseen_fits(src);
}

void
group_dist_dict_part(SiftAggGroup *g, int attno, const SiftDictSrc *src)
{
	for (int j = 0; j < g->spec->naggs; j++)
		if (g->spec->agg[j].arg.attno == attno)
		{
			AggDictSlot *ds = dict_slot(g, &g->set[0], (uint32) g->dslot[j]);

			sift_dictseen_part(ds->seen, src, dict_emit, ds);
		}
}

/* The strings of a set of no keys that its parts have named, and nothing else has, are counted where they are: they are not rows of the exact set */
static void
dict_exact(SiftAggGroup *g)
{
	for (int s = 0; s < g->nsets; s++)
		for (int k = 0; g->dist_put == NULL && g->set[s].nk == 0 && g->set[s].dict != NULL && k < g->ndist; k++)
		{
			AggDictSlot *ds = &g->set[s].dict[k];

			ds->direct = ds->seen != NULL && !ds->mixed && sift_dictseen_exact(ds->seen, dict_emit, ds, &ds->direct_n) && !ds->mixed;
		}
}

void
group_dist_dict_drain(SiftAggGroup *g, AggDistKeyFn fn, void *arg)
{
	for (int s = 0; s < g->nsets; s++)
		for (int k = 0; g->set[s].dict != NULL && k < g->ndist; k++)
			if (g->set[s].dict[k].seen != NULL && !g->set[s].dict[k].direct)
			{
				DrainArg	da = {&g->set[s].dict[k], fn, arg};

				sift_dictseen_drain(g->set[s].dict[k].seen, drain_emit, &da);
			}
}

uint64
group_dist_dict_load(const SiftAggGroup *g)
{
	uint64		n = 0;

	for (int s = 0; s < g->nsets; s++)
		for (int k = 0; g->set[s].dict != NULL && k < g->ndist; k++)
			n += g->set[s].dict[k].seen != NULL ? sift_dictseen_count(g->set[s].dict[k].seen) : 0;
	return n;
}

static void
dist_finish_add(void *arg, uint32 set_idx, uint32 slot, const void *key, uint32 len)
{
	SiftAggGroup *g = arg;

	sift_distinct_add(dist_of(g, &g->set[set_idx]), slot, key, len);
}

static void
group_dist_flat(SiftAggGroup *g, AggSet *set, int j, uint16 n_raw, const uint64 *take, SiftVec *const *argvec);

void
group_dist_plain(SiftAggGroup *g, AggSet *set, int j, uint16 n_raw, const uint64 *take, SiftVec *const *argvec)
{
	const SiftAggCall *a = &g->spec->agg[j];
	const SiftVec *v = argvec[j];
	SiftDistinct *d;
	const uint32 slot = (uint32) g->dslot[j];
	const bool	row_key = dist_by_row(a);
	uint32		r;

	if (g->dist_put == NULL && set->nk == 0 && !row_key)
	{
		group_dist_flat(g, set, j, n_raw, take, argvec);
		return;
	}
	d = g->dist_put != NULL ? NULL : dist_of(g, set);

	if (v->type == SVEC_DICT32 && a->nxcols == 0 && dict_batch(g, set, j, v, n_raw, take))
		return;
	dict_slot_of(g, set, slot)->mixed = true;
	AGG_FOR_EACH_ROW(take, n_raw, r)
	{
		if (a->nxcols == 0 && !is_valid(v, r))
			continue;
		if (g->dist_put == NULL && !row_key)
		{
			sift_distinct_add_u64(d, slot, (uint64) int_at(v, r));
			continue;
		}
		sift_dkey_reset(&g->dkey);
		if (row_key)
			append_row(g, a, j, argvec, r);
		else
			sift_dkey_i64(&g->dkey, int_at(v, r));
		if (g->dist_put != NULL)
			g->dist_put(g->dist_arg, (uint32) (set - g->set), slot, g->dkey.buf, g->dkey.len);
		else
			sift_distinct_add_dkey(d, slot, &g->dkey);
	}
}

static void
group_dist_flat(SiftAggGroup *g, AggSet *set, int j, uint16 n_raw, const uint64 *take, SiftVec *const *argvec)
{
	const SiftVec *v = argvec[j];
	uint64		vals[SIFT_VEC_LEN];
	uint32		n = 0;

	uint32		r;

	AGG_FOR_EACH_ROW(take, n_raw, r)
		if (is_valid(v, r))
			vals[n++] = (uint64) int_at(v, r);
	if (n > 0)
		flat_add(g, set, (uint32) g->dslot[j], vals, n);
}

/* The group of a slot of the set as the bytes its COUNT(DISTINCT) pairs name it by: its nulls and its key */
static AggRowKey
slot_key(const AggSet *set, const SiftAggSlot64 *s)
{
	if (set->wide)
		return (AggRowKey) {s->key.wide.ref->bytes, s->key.wide.ref->len, s->key.wide.key_nulls};
	if (set->packed)
		return (AggRowKey) {&s->key, sizeof(SiftInlineKey16), 0};
	return (AggRowKey) {&s->key.i64[0], sizeof(int64), (uint64) s->key.i64[1]};
}

const SiftAggSlot64 **
group_dist_slots_by_gid(const SiftSaltedHT *ht)
{
	const SiftAggSlot64 **by_gid = MemoryContextAllocExtended(CurrentMemoryContext, Max(ht->ext_used, 1) * sizeof(*by_gid), MCXT_ALLOC_HUGE);
	const SiftAggSlot64 *slot;

	SIFT_HT_FOREACH(ht, slot)
		by_gid[slot->ext_idx] = slot;
	return by_gid;
}

#define slots_by_gid(ht) group_dist_slots_by_gid(ht)

typedef struct MovePairs
{
	SiftAggGroup *g;
	AggSet	   *set;
	uint32		slot;
	SiftDistinctKey *k;
	const SiftAggSlot64 **by_gid;
} MovePairs;

static void
put_prefix(SiftDistinctKey *k, const AggRowKey *rk)
{
	const uint32 plen = (uint32) sizeof(rk->nulls) + rk->len;

	sift_dkey_reset(k);
	sift_bytes_put(k, &plen, sizeof(plen));
	sift_bytes_put(k, &rk->nulls, sizeof(rk->nulls));
	sift_bytes_put(k, rk->p, rk->len);
}

static void
put_slot_prefix(SiftAggGroup *g, AggSet *set, SiftDistinctKey *k, const SiftAggSlot64 *slot)
{
	if (g->gkeys != NULL)
	{
		int64		keys[SIFT_AGG_MAX_KEYS];
		SiftAggStrIn str[SIFT_AGG_MAX_KEYS];
		uint64		nulls;
		uint64		hash;
		uint32		plen;

		group_slot_keys(g, set, &set->ht, slot, keys, str, &nulls);
		sift_hbytes_reset(&g->kbuf);
		hash = group_keys_put(g, set, keys, str, nulls, &g->kbuf);
		plen = 2 * sizeof(uint64) + (uint32) g->kbuf.len;
		sift_dkey_reset(k);
		sift_bytes_put(k, &plen, sizeof(plen));
		sift_bytes_put(k, &nulls, sizeof(nulls));
		sift_bytes_put(k, &hash, sizeof(hash));
		sift_bytes_put(k, sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len);
	}
	else
	{
		const AggRowKey rk = slot_key(set, slot);

		put_prefix(k, &rk);
	}
}

static void
add_pair_key(SiftAggGroup *g, AggSet *set, uint32 slot, SiftDistinctKey *k, const AggRowKey *rk, int64 value)
{
	put_prefix(k, rk);
	sift_dkey_i64(k, value);
	sift_distinct_add_dkey(dist_of(g, set), slot, k);
}

bool
group_dist_groups_in_pairs(const SiftAggGroup *g, const AggSet *set)
{
	return false;
}

void
group_dist_add_pair(SiftAggGroup *g, AggSet *set, uint32 slot, SiftDistinctKey *k, const SiftAggSlot64 *s, int64 value)
{
	put_slot_prefix(g, set, k, s);
	sift_dkey_i64(k, value);
	sift_distinct_add_dkey(dist_of(g, set), slot, k);
}

#define add_pair(g, set, slot, k, s, value) group_dist_add_pair((g), (set), (slot), (k), (s), (value))

static void
move_pair(void *arg, uint32 gid, uint64 value)
{
	const MovePairs *to = arg;

	add_pair(to->g, to->set, to->slot, to->k, to->by_gid[gid], (int64) value);
}

/* The pairs of the grouped flat set of the slot to the generic set, which names a group by its bytes and so keeps it when the group table is emptied; the slots of the table say what each group number is */
static void
gflat_move(SiftAggGroup *g, AggSet *set, uint32 slot)
{
	SiftDistinctKey k;
	MovePairs	to = {g, set, slot, &k, slots_by_gid(&set->ht)};

	sift_dkey_init(&k, g->cx);
	sift_du64g_pairs(set->gflat[slot], move_pair, &to);
	sift_dkey_free(&k);
	pfree(to.by_gid);
	group_dist_note_peak(g);
	sift_du64g_free(set->gflat[slot]);
	set->gflat[slot] = NULL;
	set->dist_tier[slot] = DIST_TIER_MOVED;
}

typedef struct CompactPairs
{
	SiftAggGroup *g;
	AggSet	   *set;
	uint32		slot;
	SiftDistinctKey *k;
} CompactPairs;

static void
compact_pair(void *arg, uint32 gid, uint64 value)
{
	const CompactPairs *to = arg;
	AggRowKey	rk;

	group_compact_rowkey(to->set, gid, &rk);
	add_pair_key(to->g, to->set, to->slot, to->k, &rk, (int64) value);
}

/* The grouped flat set of the slot is full while the groups are in the compact table: its pairs, and the batch's from done on, go to the generic set under the bytes of their groups, and the table is flushed when the batch is done */
static void
compact_move(SiftAggGroup *g, AggSet *set, uint32 slot, const AggDistBatch *b, uint32 done, uint32 m)
{
	SiftDistinctKey k;
	CompactPairs to = {g, set, slot, &k};

	sift_dkey_init(&k, g->cx);
	sift_du64g_pairs(set->gflat[slot], compact_pair, &to);
	for (uint32 i = done; i < m; i++)
		compact_pair(&to, b->gid[i], b->val[i]);
	sift_dkey_free(&k);
	group_dist_note_peak(g);
	sift_du64g_free(set->gflat[slot]);
	set->gflat[slot] = NULL;
	set->dist_tier[slot] = DIST_TIER_MOVED;
	group_compact_defer_flush(set);
}

void
group_dist_gflat_flush(SiftAggGroup *g, AggSet *set)
{
	for (int k = 0; set->gflat != NULL && k < g->ndist; k++)
		if (set->gflat[k] != NULL)
			gflat_move(g, set, (uint32) k);
}

/* The grouped flat set of the slot, made when the first pair comes; NULL once its pairs moved to the generic set */
static SiftDu64G *
gflat_of(SiftAggGroup *g, AggSet *set, uint32 slot)
{
	if (set->gflat == NULL)
	{
		set->gflat = MemoryContextAllocZero(g->cx, g->ndist * sizeof(SiftDu64G *));
		set->dist_tier = MemoryContextAllocZero(g->cx, g->ndist * sizeof(AggDistTier));
	}
	if (set->dist_tier[slot] == DIST_TIER_MOVED || (g->dist_done && set->dist != NULL))
		return NULL;
	if (set->gflat[slot] == NULL)
		set->gflat[slot] = sift_du64g_create(g->cx, g->dist_budget / ((uint64) g->nsets * g->ndist));
	return set->gflat[slot];
}

void
group_dist_row_to_dist(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 r, const SiftAggSlot64 *s)
{
	const SiftAggCall *a = &g->spec->agg[j];

	put_slot_prefix(g, set, &g->dkey, s);
	append_row(g, a, j, argvec, r);
	if (g->dist_put != NULL)
		g->dist_put(g->dist_arg, (uint32) (set - g->set), (uint32) g->dslot[j], g->dkey.buf, g->dkey.len);
	else
		sift_distinct_add_dkey(dist_of(g, set), (uint32) g->dslot[j], &g->dkey);
}

#define row_to_dist(g, set, j, argvec, r, s) group_dist_row_to_dist((g), (set), (j), (argvec), (r), (s))

static void
group_dist_dict_rows(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n)
{
	const SiftAggCall *a = &g->spec->agg[j];
	const SiftVec *v = argvec[j];
	const uint32 *codes = v->data;
	const uint32 mask = 2 * SIFT_VEC_LEN - 1;
	uint64		seen[2 * SIFT_VEC_LEN] = {0};

	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];
		uint64		pair;
		uint32		i;

		if (!group_row_takes(g, a, r) || !is_valid(v, r))
			continue;
		pair = ((uint64) g->slots[k]->ext_idx << 32) | ((uint64) codes[r] + 1);
		for (i = sift_aggk_hash1(pair) & mask; seen[i] != 0 && seen[i] != pair; i = (i + 1) & mask)
			;
		if (seen[i] != 0)
			continue;
		seen[i] = pair;
		row_to_dist(g, set, j, argvec, r, g->slots[k]);
	}
}

/* The rows of a batch of the groups of a set, for aggregate j (g->slots[k] is the group of row g->sel[k]): the pairs of the flat kinds go to the grouped flat set a batch at a time, the others one row at a time */
void
group_dist_group_rows(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n)
{
	const SiftAggCall *a = &g->spec->agg[j];
	const bool	flat = g->dist_put == NULL && !dist_by_row(a);
	SiftDu64G  *d = flat ? gflat_of(g, set, (uint32) g->dslot[j]) : NULL;
	AggDistBatch *b = g->dbatch;
	uint32		m = 0,
				done;

	if (!g->gid_direct && a->nxcols == 0 && argvec[j]->type == SVEC_DICT32)
	{
		group_dist_dict_rows(g, set, j, argvec, n);
		return;
	}
	if (flat && !g->gid_direct && group_dist_tiers(g))
	{
		const uint32 slot = (uint32) g->dslot[j];

		if (g->dfused[slot] >= 0)
			group_dist_fused_single(g, set, j, argvec, n);
		else
			group_dist_tiered_rows(g, set, j, argvec, n);
		return;
	}
	if (b == NULL)
		b = g->dbatch = MemoryContextAllocZero(g->cx, sizeof(AggDistBatch));
	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];

		if (!group_row_takes(g, a, r) || (a->nxcols == 0 && !is_valid(argvec[j], r)))
			continue;
		if (d == NULL)
		{
			row_to_dist(g, set, j, argvec, r, g->slots[k]);
			continue;
		}
		b->gid[m] = g->gid_direct ? g->gid[k] : g->slots[k]->ext_idx;
		b->val[m] = (uint64) int_at(argvec[j], r);
		b->row[m++] = k;
	}
	if (m == 0 || (done = sift_du64g_add_batch(d, b->gid, b->val, m)) == m)
		return;
	if (g->gid_direct)
	{
		compact_move(g, set, (uint32) g->dslot[j], b, done, m);
		return;
	}
	gflat_move(g, set, (uint32) g->dslot[j]);
	for (uint32 i = done; i < m; i++)
		row_to_dist(g, set, j, argvec, g->sel[b->row[i]], g->slots[b->row[i]]);
}

void
group_dist_fold_value(SiftAggGroup *g, uint32 slot, const int64 *key, const SiftAggStrIn *str, uint64 nulls, uint64 value, const uint8 *text, uint32 len, bool is_text)
{
	AggSet	   *set = &g->set[0];
	SiftDistinctKey *k = &g->dkey;

	if (set->nk == 0 && !is_text)
	{
		flat_add(g, set, slot, &value, 1);
		return;
	}
	if (set->nk == 0)
		dict_slot_of(g, set, slot)->mixed = true;
	sift_dkey_reset(k);
	if (set->nk > 0)
	{
		SiftInlineKey16 packed;
		uint32		plen;

		sift_hbytes_reset(&g->kbuf);
		if (set->packed)
		{
			sift_pack_key(&set->pack, key, nulls, &packed);
			sift_hbytes_put(&g->kbuf, &packed, sizeof(packed));
		}
		else if (set->wide)
		{
			for (int i = 0; i < set->nk; i++)
				if (!((nulls >> i) & 1))
				{
					if (str[i].p != NULL)
						group_append_key_str(g, str[i].p, str[i].len);
					else
						sift_hbytes_put(&g->kbuf, &key[i], sizeof(key[i]));
				}
		}
		else
		{
			const int64 x = (nulls & 1) ? 0 : key[0];

			sift_hbytes_put(&g->kbuf, &x, sizeof(x));
		}
		plen = sizeof(nulls) + (uint32) g->kbuf.len;
		sift_bytes_put(k, &plen, sizeof(plen));
		sift_bytes_put(k, &nulls, sizeof(nulls));
		sift_bytes_put(k, sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len);
	}
	if (is_text)
		sift_dkey_bytes(k, text, len);
	else
		sift_dkey_i64(k, (int64) value);
	sift_distinct_add_dkey(dist_of(g, set), slot, k);
}

void
group_dist_add(SiftAggGroup *g, AggSet *set, uint32 slot, const void *key, uint32 len)
{
	sift_distinct_add(dist_of(g, set), slot, key, len);
}

void
group_dist_add_dkey(SiftAggGroup *g, AggSet *set, uint32 slot, const SiftDistinctKey *k)
{
	sift_distinct_add_dkey(dist_of(g, set), slot, k);
}

void
group_dist_recycle(SiftAggGroup *g)
{
	g->dist_done = false;
	for (int s = 0; s < g->nsets; s++)
	{
		if (g->set[s].dist != NULL)
			sift_distinct_reset(g->set[s].dist);
		group_dist_tiered_free_set(&g->set[s]);
	}
}

uint64
group_dist_count(SiftAggGroup *g, uint32 k)
{
	AggSet	   *set = &g->set[0];

	if (set->dist == NULL)
		return 0;
	sift_distinct_finish(set->dist);
	return sift_distinct_count(set->dist, k);
}

static void
group_dist_free_set(AggSet *set)
{
	group_dist_note_peak(set->owner);
	if (set->dist != NULL)
	{
		const SiftDistinctStats *st = sift_distinct_stats(set->dist);

		set->owner->dist_spill_puts += st->spilled_records;
		set->owner->dist_spill_bytes += st->spilled_bytes;
		sift_distinct_free(set->dist);
	}
	set->dist = NULL;
	for (int k = 0; set->flat != NULL && k < set->owner->ndist; k++)
		if (set->flat[k] != NULL)
			sift_du64_free(set->flat[k]);
	set->flat = NULL;
	for (int k = 0; set->gflat != NULL && k < set->owner->ndist; k++)
		if (set->gflat[k] != NULL)
			sift_du64g_free(set->gflat[k]);
	set->gflat = NULL;
	group_dist_tiered_free_set(set);
}

typedef struct EmitGroup
{
	AggSet	   *set;
	uint32		off;
	int			dk;
	const SiftAggSlot64 **by_gid;
} EmitGroup;

static void
emit_group(void *arg, uint32 gid, uint64 count)
{
	const EmitGroup *at = arg;
	const SiftSaltedHT *ht = &at->set->ht;

	if (at->set->cmp != NULL)
		group_compact_dist(at->set, at->dk, gid, count);
	else
	{
		uint8	   *state = at->by_gid != NULL ? sift_ht_ext(ht, at->by_gid[gid]) : sift_ht_ext_idx(ht, gid);

		((AggAcc *) (state + at->off))->v0 += count;
	}
}

void
group_dist_finish(SiftAggGroup *g)
{
	group_dist_note_peak(g);
	g->dist_done = true;
	dict_exact(g);
	group_dist_dict_drain(g, dist_finish_add, g);
	for (int s = 0; s < g->nsets; s++)
		group_dist_tiered_finish(g, &g->set[s]);
	for (int s = 0; s < g->nsets; s++)
	{
		AggSet	   *set = &g->set[s];

		const SiftAggSlot64 **by_gid = NULL;

		for (int k = 0; set->gflat != NULL && k < g->ndist; k++)
			if (set->gflat[k] != NULL)
			{
				EmitGroup	at = {.set = set, .off = g->off[g->dagg[k]], .dk = k};

				if (set->ht.inline_ext && set->cmp == NULL && by_gid == NULL)
					by_gid = slots_by_gid(&set->ht);
				at.by_gid = by_gid;
				sift_du64g_groups(set->gflat[k], emit_group, &at);
				group_dist_note_peak(g);
				sift_du64g_free(set->gflat[k]);
				set->gflat[k] = NULL;
			}
		if (by_gid != NULL)
			pfree(by_gid);
		if (set->dist != NULL)
		{
			group_compact_flush(g, set);
			sift_distinct_finish(set->dist);
		}
		if (set->nk == 0)
			for (int k = 0; k < g->ndist; k++)
			{
				if (group_dist_valued(g, (uint32) k) || group_dist_fused_counted(g, set, k))
					continue;
				if (set->dict != NULL && set->dict[k].direct)
					set->plain[g->dagg[k]].v0 = set->dict[k].direct_n;
				else if (set->flat != NULL && set->flat[k] != NULL)
					set->plain[g->dagg[k]].v0 = sift_du64_count(set->flat[k]);
				else if (set->dist != NULL)
					set->plain[g->dagg[k]].v0 = sift_distinct_count(set->dist, (uint32) k);
			}
		group_dist_free_set(set);
	}
}

void
group_dist_free(SiftAggGroup *g)
{
	for (int s = 0; s < g->nsets; s++)
	{
		for (int k = 0; g->set[s].dict != NULL && k < g->ndist; k++)
			if (g->set[s].dict[k].seen != NULL)
				sift_dictseen_free(g->set[s].dict[k].seen);
		group_dist_free_set(&g->set[s]);
	}
	sift_dkey_free(&g->dkey);
	sift_dkey_free(&g->pkey);
}
