/* check-memory: allow-allocs bounded group and distinct tables for a ring slot, and text materialized into the merge batch */
#include "postgres.h"

#include "agg/acc.h"
#include "agg/datum.h"
#include "agg/group/cmp.h"
#include "agg/safety.h"
#include "col/f2/agg/unnest/two_stream_outer.h"
#include "core/hash.h"

#define STREAM_GROUPS SIFT_VEC_LEN
#define STREAM_VALUES (2 * SIFT_VEC_LEN)

typedef struct StreamOuterGroup
{
	const StreamParResult *sample;
	uint64 hash;
	uint16 last[STREAM_MAX_AGGS];
} StreamOuterGroup;

typedef struct StreamOuterDistinct
{
	Datum value;
	uint16 group;
	uint8 agg;
} StreamOuterDistinct;

struct StreamOuterBatch
{
	const StreamOuterPlan *p;
	StreamOuterGroup groups[STREAM_GROUPS];
	uint16 group_at[2 * STREAM_GROUPS];
	StreamOuterDistinct *values;
	uint16 *value_at;
	uint16 ngroups;
	uint16 nvalues;
	uint32 cells;
	bool full;
	AggAcc acc[FLEXIBLE_ARRAY_MEMBER];
};

static bool
int_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

bool
sift_two_stream_outer_plan(StreamOuterPlan *out, const StreamPlan *plan, const TwoDirectInput *inputs, bool disjoint)
{
	const SiftAggSpec *spec = plan->outer;
	const SiftAggSpec *base = plan->base->state->spec;

	if (spec->nkeys == 0 || spec->nsets != 0 || spec->naggs > STREAM_MAX_AGGS || spec->nfilters != 0)
		return false;
	for (int k = 0; k < spec->nkeys; k++)
	{
		const Oid t = spec->key[k].typid;
		const int input = sift_two_fold_direct_attno(inputs, spec->key[k].attno - 1, true) - 1;
		int source = -1;

		if (input < 0 || !agg_coll_det(spec->key[k].collid) ||
			(!int_type(t) && t != DATEOID && t != BOOLOID && t != TIMESTAMPOID && t != TIMESTAMPTZOID &&
			 t != TEXTOID && t != VARCHAROID && t != JSONBOID))
			return false;
		for (int a = 0; a < plan->narms; a++)
		{
			const StreamArm *arm = &plan->arm[a];
			const StreamOutput *v = &arm->out[input];

			out->key[a][k] = -1;
			if (v->constant != NULL)
			{
				if (!v->constant->constisnull)
					return false;
				continue;
			}
			if (v->slot >= arm->state->spec->nkeys)
				return false;
			const int j = arm->key[v->slot];

			if ((source >= 0 && source != j) || base->key[j].typid != t)
				return false;
			out->key[a][k] = source = j;
		}
		if (t == TEXTOID || t == VARCHAROID)
			out->strings |= UINT32_C(1) << k;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];
		const uint32 bit = UINT32_C(1) << j;

		if (a->kind == SAGG_COUNT_STAR)
		{
			out->counts |= bit;
			continue;
		}
		const int attno = sift_two_fold_direct_attno(inputs, a->arg.attno - 1, false);

		if (attno < 0)
			return false;
		if (a->kind == SAGG_COUNT_DISTINCT)
		{
			if (a->nxcols != 0 || !int_type(a->arg.typid))
				return false;
			bool fact_id = disjoint && attno > 0;

			for (int u = 0; fact_id && u < plan->narms; u++)
				fact_id = plan->arm[u].out[attno - 1].slot == plan->arm[u].id;
			if (fact_id)
				out->disjoint |= bit;
			else
				out->distinct |= bit;
		}
		else if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
		{
			if (a->arg.typid == FLOAT8OID)
				out->f64 |= bit;
			else if (!int_type(a->arg.typid))
				return false;
			out->sums |= bit;
		}
		else if (a->kind != SAGG_COUNT)
			return false;
	}
	for (int j = 0; j < base->naggs; j++)
		if (base->agg[j].kind == SAGG_AVG)
			out->averages |= UINT32_C(1) << j;
	out->plan = plan;
	out->inputs = inputs;
	return true;
}

Size
sift_two_stream_outer_size(const StreamOuterPlan *p)
{
	return offsetof(StreamOuterBatch, acc) + STREAM_GROUPS * p->plan->outer->naggs * sizeof(AggAcc) +
		(p->distinct == 0 ? 0 : STREAM_VALUES * (sizeof(StreamOuterDistinct) + 2 * sizeof(uint16)));
}

StreamOuterBatch *
sift_two_stream_outer_new(const StreamOuterPlan *p)
{
	StreamOuterBatch *b = palloc(offsetof(StreamOuterBatch, acc) + STREAM_GROUPS * p->plan->outer->naggs * sizeof(AggAcc));

	b->p = p;
	if (p->distinct != 0)
	{
		b->values = palloc(STREAM_VALUES * sizeof(*b->values));
		b->value_at = palloc(2 * STREAM_VALUES * sizeof(*b->value_at));
	}
	return b;
}

void
sift_two_stream_outer_reset(StreamOuterBatch *b)
{
	memset(b->group_at, 0, sizeof(b->group_at));
	if (b->p->distinct != 0)
		memset(b->value_at, 0, 2 * STREAM_VALUES * sizeof(*b->value_at));
	b->ngroups = b->nvalues = b->cells = 0;
	b->full = false;
}

static bool
outer_key(const StreamOuterPlan *p, const StreamParResult *row, int k, int *col)
{
	*col = p->key[row->arm][k];
	return *col >= 0 && ((row->key_valid >> *col) & 1);
}

static uint64
key_hash(const StreamOuterPlan *p, SiftVec *const *keys, SiftVec *const *words, const StreamParResult *row)
{
	const SiftAggSpec *spec = p->plan->outer;
	uint64 hash = 0;

	for (int k = 0; k < spec->nkeys; k++)
	{
		int j;

		if (!outer_key(p, row, k, &j))
			hash = sift_fold64(hash, SIFT_FIB64);
		else if ((p->strings >> k) & 1)
		{
			const SiftStrRef str = sift_two_stream_string(keys[j], row->row);

			hash = sift_fold64(hash, cmp_str_hash((const char *) str.p, str.len));
		}
		else
			hash = sift_fold64(hash, (uint64) sift_two_stream_word(words[j], spec->key[k].typid, row->row));
	}
	return sift_fmix64(hash);
}

static bool
key_equal(const StreamOuterPlan *p, SiftVec *const *keys, SiftVec *const *words, const StreamParResult *l, const StreamParResult *r)
{
	const SiftAggSpec *spec = p->plan->outer;

	for (int k = 0; k < spec->nkeys; k++)
	{
		int a, b;
		const bool have = outer_key(p, l, k, &a);

		if (have != outer_key(p, r, k, &b))
			return false;
		if (!have)
			continue;
		if ((p->strings >> k) & 1)
		{
			const SiftStrRef x = sift_two_stream_string(keys[a], l->row), y = sift_two_stream_string(keys[b], r->row);

			if (x.len != y.len || memcmp(x.p, y.p, x.len) != 0)
				return false;
		}
		else if (sift_two_stream_word(words[a], spec->key[k].typid, l->row) !=
				 sift_two_stream_word(words[b], spec->key[k].typid, r->row))
			return false;
	}
	return true;
}

static int
group_index(StreamOuterBatch *b, SiftVec *const *keys, SiftVec *const *words, const StreamParResult *row)
{
	const uint64 hash = key_hash(b->p, keys, words, row);
	const uint32 mask = lengthof(b->group_at) - 1;
	uint32 at = (uint32) hash & mask;

	while (b->group_at[at] != 0)
	{
		const int i = b->group_at[at] - 1;
		const StreamOuterGroup *g = &b->groups[i];

		if (g->hash == hash && key_equal(b->p, keys, words, g->sample, row))
			return i;
		at = (at + 1) & mask;
	}
	if (b->ngroups == STREAM_GROUPS)
		return -1;
	const int naggs = b->p->plan->outer->naggs;
	const uint16 i = b->ngroups++;

	b->group_at[at] = i + 1;
	b->groups[i] = (StreamOuterGroup) {.sample = row,.hash = hash};
	memset(&b->acc[i * naggs], 0, naggs * sizeof(AggAcc));
	return i;
}

static bool
save_distinct(StreamOuterBatch *b, int group, int agg, Datum value)
{
	const uint32 mask = 2 * STREAM_VALUES - 1;
	uint32 at = (uint32) sift_fmix64(sift_fold64(group * STREAM_MAX_AGGS + agg, value)) & mask;

	while (b->value_at[at] != 0)
	{
		const StreamOuterDistinct *d = &b->values[b->value_at[at] - 1];

		if (d->group == group && d->agg == agg && d->value == value)
			return true;
		at = (at + 1) & mask;
	}
	if (b->nvalues == STREAM_VALUES)
		return false;
	b->values[b->nvalues++] = (StreamOuterDistinct) {.value = value,.group = group,.agg = agg};
	b->value_at[at] = b->nvalues;
	return true;
}

static void
output_values(const StreamOuterPlan *p, SiftVec *const *words, const StreamParResult *row, Datum *values, bool *nulls)
{
	const StreamArm *arm = &p->plan->arm[row->arm];
	const int nkeys = arm->state->spec->nkeys;

	for (int i = 0; i < p->plan->nout; i++)
	{
		const StreamOutput *v = &arm->out[i];

		if (v->constant != NULL)
		{
			nulls[i] = v->constant->constisnull;
			values[i] = v->constant->constvalue;
		}
		else if (v->slot < nkeys)
		{
			const int k = arm->key[v->slot];
			const Oid t = p->plan->base->state->spec->key[k].typid;

			nulls[i] = ((row->key_valid >> k) & 1) == 0;
			if (!nulls[i] && int_type(t))
				values[i] = Int64GetDatum(sift_two_stream_word(words[k], t, row->row));
		}
		else
		{
			const int j = v->slot - nkeys;

			nulls[i] = ((row->agg_valid >> j) & 1) == 0;
			values[i] = ((p->averages >> j) & 1) ? Float8GetDatum(row->agg[j].avg) : Int64GetDatum(row->agg[j].count);
		}
	}
}

void
sift_two_stream_outer_add(StreamOuterBatch *b, SiftVec *const *keys, SiftVec *const *words, const StreamParResult *row, uint16 fact)
{
	const StreamOuterPlan *p = b->p;
	const SiftAggSpec *spec = p->plan->outer;
	Datum values[SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS] = {0};
	bool nulls[SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];

	if (b->full)
		return;
	const int group = group_index(b, keys, words, row);

	if (group < 0)
	{
		b->full = true;
		return;
	}
	b->cells++;
	AggAcc *acc = &b->acc[group * spec->naggs];

	output_values(p, words, row, values, nulls);
	for (int j = 0; j < spec->naggs; j++)
	{
		const uint32 bit = UINT32_C(1) << j;
		Datum v;

		if ((p->counts & bit) != 0)
			acc[j].n++;
		else if (sift_two_fold_direct_value(p->inputs, spec->agg[j].arg.attno - 1, values, nulls, &v))
		{
			if ((p->disjoint & bit) != 0)
			{
				uint16 *last = &b->groups[group].last[j];

				acc[j].v0 += *last != fact;
				*last = fact;
			}
			else if ((p->distinct & bit) != 0)
				b->full |= !save_distinct(b, group, j, v);
			else
			{
				if ((p->f64 & bit) != 0)
					fsum_add(&acc[j], DatumGetFloat8(v));
				else if ((p->sums & bit) != 0)
				{
					SiftI128 sum = acc_i128(&acc[j]);
					const Oid t = spec->agg[j].arg.typid;
					const int64 x = t == INT2OID ? DatumGetInt16(v) : t == INT4OID ? DatumGetInt32(v) : DatumGetInt64(v);

					sift_i128_add(&sum, sift_i128_of_i64(x));
					acc_set_i128(&acc[j], sum);
				}
				acc[j].n++;
			}
		}
	}
}

typedef struct OuterRead
{
	const StreamOuterBatch *b;
	SiftVec *const *keys;
	const uint16 *indices;
} OuterRead;

static void
read_outer(void *arg, uint16 row, TwoPartialKey *keys, Datum *distinct)
{
	const OuterRead *r = arg;
	const StreamOuterBatch *b = r->b;
	const StreamOuterPlan *p = b->p;
	const SiftAggSpec *s = p->plan->outer;
	const StreamOuterDistinct *d = r->indices == NULL ? NULL : &b->values[r->indices[row]];
	const StreamParResult *sample = b->groups[d == NULL ? row : d->group].sample;

	for (int k = 0; k < s->nkeys; k++)
	{
		int j;

		keys[k].isnull = !outer_key(p, sample, k, &j);
		if (keys[k].isnull)
			continue;
		if ((p->strings >> k) & 1)
		{
			const SiftStrRef str = sift_two_stream_string(r->keys[j], sample->row);

			keys[k].text = sift_vstr_make((const char *) str.p, str.len);
		}
		else
			keys[k].datum = sift_agg_native_datum(r->keys[j], sample->row, s->key[k].typid, 0);
	}
	if (d != NULL)
		*distinct = d->value;
}

bool
sift_two_stream_outer_emit(TwoFold *fold, const StreamOuterBatch *b, SiftVec *const *keys)
{
	if (b->full)
		return false;
	const StreamOuterPlan *p = b->p;
	const SiftAggSpec *s = p->plan->outer;
	OuterRead reader = {.b = b,.keys = keys};
	uint16 indices[SIFT_VEC_LEN];

	sift_two_fold_merge(fold, s, b->acc, b->ngroups, -1, b->cells, read_outer, &reader);
	reader.indices = indices;
	for (uint32 m = p->distinct; m != 0; m &= m - 1)
	{
		const int j = __builtin_ctz(m);
		uint16 n = 0;

		for (uint16 i = 0; i < b->nvalues; i++)
			if (b->values[i].agg == j)
			{
				Assert(n < lengthof(indices));
				indices[n++] = i;
				if (n == SIFT_VEC_LEN)
				{
					sift_two_fold_merge(fold, s, NULL, n, j, 0, read_outer, &reader);
					n = 0;
				}
			}
		sift_two_fold_merge(fold, s, NULL, n, j, 0, read_outer, &reader);
	}
	return true;
}
