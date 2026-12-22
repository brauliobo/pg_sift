/* check-memory: allow-allocs bounded partial segments freed on close */
#include "postgres.h"

#include <stdlib.h>

#include "utils/memutils.h"

#include "agg/acc.h"
#include "agg/datum.h"
#include "agg/group/cmp.h"
#include "agg/safety.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/agg/unnest/two_stream_outer.h"
#include "core/hash.h"

#define STREAM_GROUPS SIFT_VEC_LEN
#define STREAM_VALUES (2 * SIFT_VEC_LEN)

enum { STREAM_OUTER_AGGS = 32 };	/* matches the 32-bit agg masks in StreamOuterPlan */

typedef struct StreamOuterGroup
{
	int64		key[SIFT_AGG_MAX_KEYS];
	uint32		key_valid;
	uint64		hash;
	uint16		last[STREAM_OUTER_AGGS];
} StreamOuterGroup;

typedef struct StreamOuterDistinct
{
	Datum		value;
	uint16		group;
	uint8		agg;
} StreamOuterDistinct;

typedef struct StreamOuterSeg
{
	StreamOuterGroup *groups;
	AggAcc	   *acc;
	StreamOuterDistinct *values;
	uint16		ngroups;
	uint16		nvalues;
	uint32		cells;
} StreamOuterSeg;

struct StreamOuterBatch
{
	const StreamOuterPlan *p;
	StreamOuterGroup groups[STREAM_GROUPS];
	uint16		group_at[2 * STREAM_GROUPS];
	StreamOuterDistinct *values;
	uint16	   *value_at;
	uint64	   *spine_matched;
	uint32		spine_words;
	StreamOuterSeg *segs;
	uint32		nsegs;
	uint32		segs_alloc;
	uint32		segs_cap;
	uint64		seg_bytes;
	uint64		seg_budget;
	uint16		ngroups;
	uint16		nvalues;
	uint32		cells;
	bool		full;
	AggAcc		acc[FLEXIBLE_ARRAY_MEMBER];
};

bool
sift_two_stream_outer_plan(StreamOuterPlan *out, const StreamPlan *plan, const TwoDirectInput *inputs,
						   TwoFold *fold, TwoHash *spine, const List *spine_keys,
						   SiftAggGenKeys *codes, uint32 coded, bool disjoint)
{
	const SiftAggSpec *spec = plan->outer;
	const SiftAggSpec *base = plan->base->state->spec;
	bool		mixed_nonfixed_const = false;

	if (spec->nkeys == 0 || spec->nsets != 0 || spec->naggs > STREAM_OUTER_AGGS || spec->nfilters != 0 ||
		!sift_two_fold_empty(fold))
		return false;
	for (int k = 0; k < spec->nkeys; k++)
	{
		const Oid	t = spec->key[k].typid;
		const int	att = spec->key[k].attno - 1;
		int			source = -1;
		bool		has_var = false;
		bool		has_const = false;

		if (!agg_coll_det(spec->key[k].collid) ||
			(!sift_two_stream_outer_fixed_type(t) && t != TEXTOID && t != VARCHAROID && t != JSONBOID))
			return false;
		if (t == TEXTOID || t == VARCHAROID)
			out->strings |= UINT32_C(1) << k;
		else if (t == JSONBOID)
			out->jsonb |= UINT32_C(1) << k;
		out->key_source[k] = -1;

		if (sift_two_fold_direct_spine(inputs, att))
		{
			if (spine == NULL)
				return false;
			out->spine_keys |= UINT32_C(1) << k;
			for (int a = 0; a < plan->narms; a++)
				out->key[a][k] = STREAM_OUTER_KEY_SPINE;
			continue;
		}
		{
			const Const *oc = sift_two_fold_direct_const(inputs, att);

			if (oc != NULL)
			{
				const int64 w = oc->constisnull ? 0 :
					(sift_two_stream_outer_fixed_type(t) ?
					 sift_two_stream_outer_datum_word(t, oc->constvalue) :
					 sift_two_stream_outer_add_lit(out, t, oc->constvalue));

				for (int a = 0; a < plan->narms; a++)
				{
					out->key[a][k] = oc->constisnull ? STREAM_OUTER_KEY_NULL : STREAM_OUTER_KEY_CONST;
					out->const_word[a][k] = w;
				}
				continue;
			}
		}
		const int	input = sift_two_fold_direct_attno(inputs, att, true) - 1;

		if (input < 0)
			return false;
		for (int a = 0; a < plan->narms; a++)
		{
			const StreamArm *arm = &plan->arm[a];
			const StreamOutput *v = &arm->out[input];

			out->key[a][k] = STREAM_OUTER_KEY_NULL;
			if (v->constant != NULL)
			{
				if (v->constant->constisnull)
					continue;
				if (v->constant->consttype != t &&
					!(sift_two_stream_outer_int_type(v->constant->consttype) && sift_two_stream_outer_int_type(t)))
					return false;
				out->key[a][k] = STREAM_OUTER_KEY_CONST;
				out->const_word[a][k] = sift_two_stream_outer_fixed_type(t) ?
					sift_two_stream_outer_datum_word(v->constant->consttype, v->constant->constvalue) :
					sift_two_stream_outer_add_lit(out, t, v->constant->constvalue);
				has_const = true;
				continue;
			}
			if (v->slot >= arm->state->spec->nkeys)
				return false;
			const int	j = arm->key[v->slot];

			if ((source >= 0 && source != j) || base->key[j].typid != t)
				return false;
			out->key[a][k] = (int8) (source = j);
			out->key_source[k] = (int8) j;
			has_var = true;
		}
		if (has_var && has_const && !sift_two_stream_outer_fixed_type(t))
			mixed_nonfixed_const = true;
	}
	if (spine != NULL && !sift_two_stream_spine_build(out, plan, inputs, fold, spine, spine_keys, codes, coded))
		return false;
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];
		const uint32 bit = UINT32_C(1) << j;

		if (a->kind == SAGG_COUNT_STAR)
		{
			out->counts |= bit;
			continue;
		}
		const int	attno = sift_two_fold_direct_attno(inputs, a->arg.attno - 1, false);

		if (attno < 0)
			return false;
		if (a->kind == SAGG_COUNT_DISTINCT)
		{
			if (a->nxcols != 0 || !sift_two_stream_outer_int_type(a->arg.typid))
				return false;
			bool		fact_id = disjoint && !mixed_nonfixed_const && attno > 0;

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
			else if (!sift_two_stream_outer_int_type(a->arg.typid))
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
	const Size	spine_bytes = p->spine != NULL && p->spine->nrows > 0 ?
		(((Size) p->spine->nrows + 63) / 64) * sizeof(uint64) : 0;

	return offsetof(StreamOuterBatch, acc) + STREAM_GROUPS * p->plan->outer->naggs * sizeof(AggAcc) +
		(p->distinct == 0 ? 0 : STREAM_VALUES * (sizeof(StreamOuterDistinct) + 2 * sizeof(uint16))) + spine_bytes;
}

StreamOuterBatch *
sift_two_stream_outer_new(const StreamOuterPlan *p, uint64 seg_budget)
{
	StreamOuterBatch *b = palloc0(offsetof(StreamOuterBatch, acc) + STREAM_GROUPS * p->plan->outer->naggs * sizeof(AggAcc));

	b->p = p;
	b->seg_budget = seg_budget;
	if (p->distinct != 0)
	{
		b->values = palloc(STREAM_VALUES * sizeof(*b->values));
		b->value_at = palloc0(2 * STREAM_VALUES * sizeof(*b->value_at));
	}
	if (p->spine != NULL && p->spine->nrows > 0)
	{
		b->spine_words = (p->spine->nrows + 63) / 64;
		b->spine_matched = palloc0((Size) b->spine_words * sizeof(uint64));
	}
	{
		const int	naggs = p->plan->outer->naggs;
		const bool	has_dist = p->distinct != 0;
		const Size	gbytes = (Size) STREAM_GROUPS * sizeof(StreamOuterGroup);
		const Size	abytes = (Size) STREAM_GROUPS * naggs * sizeof(AggAcc);
		const Size	vbytes = has_dist ? (Size) STREAM_VALUES * sizeof(StreamOuterDistinct) : 0;
		const Size	need = gbytes + abytes + vbytes;
		const uint32 max_segs = need > 0 && seg_budget >= need ? (uint32) Min(seg_budget / need, (uint64) 4) : 0;

		if (max_segs > 0)
		{
			b->segs = palloc0((Size) max_segs * sizeof(*b->segs));
			b->segs_cap = max_segs;
			for (uint32 i = 0; i < max_segs; i++)
			{
				b->segs[i].groups = palloc(gbytes);
				b->segs[i].acc = palloc(abytes);
				b->segs[i].values = has_dist ? palloc(vbytes) : NULL;
			}
			b->segs_alloc = max_segs;
			b->seg_bytes = (uint64) max_segs * need;
		}
	}
	return b;
}

void
sift_two_stream_outer_free(StreamOuterBatch *b)
{
	if (b == NULL)
		return;
	b->segs = NULL;
	b->nsegs = b->segs_alloc = b->segs_cap = 0;
}

static void
reset_active_table(StreamOuterBatch *b)
{
	memset(b->group_at, 0, sizeof(b->group_at));
	if (b->p->distinct != 0)
		memset(b->value_at, 0, 2 * STREAM_VALUES * sizeof(*b->value_at));
	b->ngroups = b->nvalues = b->cells = 0;
}

void
sift_two_stream_outer_reset(StreamOuterBatch *b)
{
	reset_active_table(b);
	b->nsegs = 0;
	b->full = false;
	if (b->spine_words > 0)
		memset(b->spine_matched, 0, (Size) b->spine_words * sizeof(uint64));
}

bool
sift_two_stream_outer_can_fit(const StreamOuterBatch *b, uint32 est_cells)
{
	if (b->ngroups == 0)
		return true;
	if ((uint32) b->ngroups + est_cells > STREAM_GROUPS)
		return false;
	if (b->p->distinct != 0 &&
		(uint64) b->nvalues + (uint64) est_cells * (uint64) b->p->plan->outer->naggs > STREAM_VALUES)
		return false;
	return true;
}

bool
sift_two_stream_outer_full(const StreamOuterBatch *b)
{
	return b->full;
}

static bool
seal_segment(StreamOuterBatch *b)
{
	const int	naggs = b->p->plan->outer->naggs;
	const bool	has_dist = b->p->distinct != 0;

	if (b->ngroups == 0)
		return true;
	if (b->nsegs == b->segs_alloc)
		return false;
	StreamOuterSeg *seg = &b->segs[b->nsegs];

	memcpy(seg->groups, b->groups, (size_t) b->ngroups * sizeof(StreamOuterGroup));
	memcpy(seg->acc, b->acc, (size_t) b->ngroups * naggs * sizeof(AggAcc));
	if (has_dist && b->nvalues > 0)
		memcpy(seg->values, b->values, (size_t) b->nvalues * sizeof(StreamOuterDistinct));
	seg->ngroups = b->ngroups;
	seg->nvalues = b->nvalues;
	seg->cells = b->cells;
	b->nsegs++;
	reset_active_table(b);
	return true;
}

void
sift_two_stream_outer_begin_fact(StreamOuterBatch *b, uint32 est_cells)
{
	if (b->full || b->p->disjoint == 0 || b->ngroups == 0)
		return;
	if ((uint32) b->ngroups + est_cells > STREAM_GROUPS)
	{
		if (!seal_segment(b))
			b->full = true;
	}
}

static uint64
key_hash_words(int nkeys, const int64 *vals, uint32 valid)
{
	uint64		hash = 0;

	for (int k = 0; k < nkeys; k++)
		hash = sift_fold64(hash, ((valid >> k) & 1) ? (uint64) vals[k] : SIFT_FIB64);
	return sift_fmix64(hash);
}

static bool
key_equal_words(const StreamOuterGroup *g, const int64 *vals, uint32 valid)
{
	return g->key_valid == valid && sift_two_stream_words_eq(g->key, vals, valid);
}

static int
group_index(StreamOuterBatch *b, const int64 *vals, uint32 valid)
{
	const int	nkeys = b->p->plan->outer->nkeys;
	const uint64 hash = key_hash_words(nkeys, vals, valid);
	const uint32 mask = lengthof(b->group_at) - 1;
	uint32		at = (uint32) hash & mask;

	while (b->group_at[at] != 0)
	{
		const int	i = b->group_at[at] - 1;
		const StreamOuterGroup *g = &b->groups[i];

		if (g->hash == hash && key_equal_words(g, vals, valid))
			return i;
		at = (at + 1) & mask;
	}
	if (b->ngroups == STREAM_GROUPS)
	{
		if (b->p->disjoint != 0 || !seal_segment(b))
			return -1;
		at = (uint32) hash & mask;
	}
	{
		const int	naggs = b->p->plan->outer->naggs;
		const uint16 i = b->ngroups++;
		StreamOuterGroup *g = &b->groups[i];

		b->group_at[at] = i + 1;
		g->key_valid = valid;
		g->hash = hash;
		memset(g->last, 0, sizeof(g->last));
		for (uint32 m = valid; m != 0; m &= m - 1)
		{
			const int	k = __builtin_ctz(m);

			g->key[k] = vals[k];
		}
		memset(&b->acc[i * naggs], 0, naggs * sizeof(AggAcc));
		return i;
	}
}

static bool
save_distinct(StreamOuterBatch *b, int group, int agg, Datum value)
{
	const uint32 mask = 2 * STREAM_VALUES - 1;
	uint32		at = (uint32) sift_fmix64(sift_fold64(group * STREAM_OUTER_AGGS + agg, value)) & mask;

	while (b->value_at[at] != 0)
	{
		const StreamOuterDistinct *d = &b->values[b->value_at[at] - 1];

		if (d->group == group && d->agg == agg && d->value == value)
			return true;
		at = (at + 1) & mask;
	}
	if (b->nvalues == STREAM_VALUES)
		return false;
	b->values[b->nvalues++] = (StreamOuterDistinct) {.value = value,.group = (uint16) group,.agg = (uint8) agg};
	b->value_at[at] = b->nvalues;
	return true;
}

static void
add_common(StreamOuterBatch *b, uint8 arm_idx, SiftVec *const *words, uint16 row,
		   const int64 *direct_words, uint32 key_valid, const StreamParValue *agg_vals, uint32 agg_valid, uint16 fact)
{
	const StreamOuterPlan *p = b->p;
	const SiftAggSpec *spec = p->plan->outer;
	const StreamArm *arm = &p->plan->arm[arm_idx];
	const int	nkeys_arm = arm->state->spec->nkeys;
	int64		okey[SIFT_AGG_MAX_KEYS];
	uint32		ovalid = 0;
	int64		srow = -1;
	Datum		values[SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS] = {0};
	bool		nulls[SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];

	if (b->full)
		return;
	if (p->spine != NULL)
	{
		srow = sift_two_stream_spine_probe(p, arm_idx, words, row, direct_words, key_valid);
		if (srow < 0)
			return;
		b->spine_matched[srow >> 6] |= UINT64CONST(1) << (srow & 63);
	}
	for (int k = 0; k < spec->nkeys; k++)
	{
		const int8	src = p->key[arm_idx][k];

		if (src == STREAM_OUTER_KEY_NULL)
			continue;
		if (src == STREAM_OUTER_KEY_CONST)
		{
			okey[k] = p->const_word[arm_idx][k];
			ovalid |= UINT32_C(1) << k;
		}
		else if (src == STREAM_OUTER_KEY_SPINE)
		{
			const int	ps = p->spine->proj_slot[k];

			if ((p->spine->proj_valid[srow] >> ps) & 1)
			{
				okey[k] = p->spine->proj_keys[(Size) srow * p->spine->nproj + ps];
				ovalid |= UINT32_C(1) << k;
			}
		}
		else if ((key_valid >> src) & 1)
		{
			const Oid	type = (((p->strings | p->jsonb) >> k) & 1) ? INT8OID : spec->key[k].typid;

			okey[k] = direct_words != NULL ? direct_words[src] : sift_two_stream_word(words[src], type, row);
			ovalid |= UINT32_C(1) << k;
		}
	}
	int			group = group_index(b, okey, ovalid);

	if (group < 0)
	{
		b->full = true;
		return;
	}
	for (int i = 0; i < p->plan->nout; i++)
	{
		const StreamOutput *v = &arm->out[i];

		if (v->constant != NULL)
		{
			nulls[i] = v->constant->constisnull;
			values[i] = v->constant->constvalue;
		}
		else if (v->slot < nkeys_arm)
		{
			const int	k = arm->key[v->slot];
			const Oid	t = p->plan->base->state->spec->key[k].typid;

			nulls[i] = ((key_valid >> k) & 1) == 0;
			if (!nulls[i] && sift_two_stream_outer_int_type(t))
				values[i] = Int64GetDatum(direct_words != NULL ? direct_words[k] : sift_two_stream_word(words[k], t, row));
		}
		else
		{
			const int	j = v->slot - nkeys_arm;

			nulls[i] = ((agg_valid >> j) & 1) == 0;
			values[i] = ((p->averages >> j) & 1) ? Float8GetDatum(agg_vals[j].avg) : Int64GetDatum(agg_vals[j].count);
		}
	}
	if (p->distinct != 0 && b->nvalues + spec->naggs > STREAM_VALUES && b->ngroups > 0 && p->disjoint == 0)
	{
		if (!seal_segment(b))
		{
			b->full = true;
			return;
		}
		group = group_index(b, okey, ovalid);
		if (group < 0)
		{
			b->full = true;
			return;
		}
	}
	b->cells++;
	AggAcc	   *acc = &b->acc[group * spec->naggs];

	for (int j = 0; j < spec->naggs; j++)
	{
		const uint32 bit = UINT32_C(1) << j;
		Datum		v;

		if ((p->counts & bit) != 0)
			acc[j].n++;
		else if (sift_two_fold_direct_value(p->inputs, spec->agg[j].arg.attno - 1, values, nulls, &v))
		{
			if ((p->disjoint & bit) != 0)
			{
				uint16	   *last = &b->groups[group].last[j];

				acc[j].v0 += *last != fact;
				*last = fact;
			}
			else if ((p->distinct & bit) != 0)
			{
				if (!save_distinct(b, group, j, v))
					b->full = true;
			}
			else
			{
				if ((p->f64 & bit) != 0)
					fsum_add(&acc[j], DatumGetFloat8(v), sift_agg_nan_op(&spec->agg[j]));
				else if ((p->sums & bit) != 0)
				{
					SiftI128	sum = acc_i128(&acc[j]);
					const Oid	t = spec->agg[j].arg.typid;
					const int64 x = t == INT2OID ? DatumGetInt16(v) : t == INT4OID ? DatumGetInt32(v) : DatumGetInt64(v);

					sift_i128_add(&sum, sift_i128_of_i64(x));
					acc_set_i128(&acc[j], sum);
				}
				acc[j].n++;
			}
		}
	}
}

void
sift_two_stream_outer_add(StreamOuterBatch *b, SiftVec *const *words, const StreamParResult *row, uint16 fact)
{
	add_common(b, row->arm, words, row->row, NULL, row->key_valid, row->agg, row->agg_valid, fact);
}

void
sift_two_stream_outer_add_words(StreamOuterBatch *b, const StreamParContResult *row, uint16 fact)
{
	add_common(b, row->arm, NULL, 0, row->key, row->key_valid, row->agg, row->agg_valid, fact);
}

static void
build_key_vecs(const StreamOuterPlan *p, const StreamOuterGroup *groups, const uint16 *gidx, uint16 n,
			   const SiftAggGenKeys *codes, SiftVec *kvecs, SiftVec **kptrs,
			   void *kbufs[SIFT_AGG_MAX_KEYS], uint64 kvalid[SIFT_AGG_MAX_KEYS][SIFT_VEC_WORDS])
{
	const SiftAggSpec *s = p->plan->outer;

	for (int k = 0; k < s->nkeys; k++)
	{
		const Oid	t = s->key[k].typid;
		const SiftVecType vt = sift_agg_vec_type_of(t);
		const int8	src = p->key_source[k];
		bool		all_valid = true;

		memset(kvalid[k], 0, sizeof(kvalid[k]));
		for (uint16 r = 0; r < n; r++)
		{
			const StreamOuterGroup *g = &groups[gidx != NULL ? gidx[r] : r];

			if (((g->key_valid >> k) & 1) == 0)
			{
				all_valid = false;
				continue;
			}
			kvalid[k][r >> 6] |= UINT64CONST(1) << (r & 63);
			{
				const int64 w = g->key[k];

				switch (vt)
				{
					case SVEC_I32:
						((int32 *) kbufs[k])[r] = (int32) w;
						break;
					case SVEC_BOOL:
						((uint8 *) kbufs[k])[r] = w != 0;
						break;
					case SVEC_STRVIEW:
						if (w < 0)
							((SiftStrView *) kbufs[k])[r] = p->lit_sv[(uint32) (-w - 1)];
						else
						{
							const Datum d = sift_agg_genkeys_datum(codes, src, w);
							const text *str = DatumGetTextPP(d);

							((SiftStrView *) kbufs[k])[r] = sift_vstr_make(VARDATA_ANY(str), VARSIZE_ANY_EXHDR(str));
						}
						break;
					case SVEC_DATUM:
						((Datum *) kbufs[k])[r] = w < 0 ? p->lit_datum[(uint32) (-w - 1)] :
							sift_agg_genkeys_datum(codes, src, w);
						break;
					default:
						((int64 *) kbufs[k])[r] = w;
						break;
				}
			}
		}
		kvecs[k] = (SiftVec) {
			.data = kbufs[k],
			.valid = all_valid ? NULL : kvalid[k],
			.len = n,
			.all_valid = all_valid,
			.dense = true,
			.type = vt,
			.typid = vt == SVEC_DATUM ? t : InvalidOid,
			.typlen = vt == SVEC_DATUM ? -1 : 0,
			.typbyval = false
		};
		kptrs[k] = &kvecs[k];
	}
}

static void
emit_table(TwoFold *fold, const StreamOuterPlan *p, const StreamOuterGroup *groups, const AggAcc *acc,
		   uint16 ngroups, uint32 cells, const StreamOuterDistinct *values, uint16 nvalues,
		   const SiftAggGenKeys *codes)
{
	const SiftAggSpec *s = p->plan->outer;
	SiftVec		kvecs[SIFT_AGG_MAX_KEYS];
	SiftVec	   *kptrs[SIFT_AGG_MAX_KEYS];
	uint64		kvalid[SIFT_AGG_MAX_KEYS][SIFT_VEC_WORDS];
	void	   *kbufs[SIFT_AGG_MAX_KEYS];
	int64		dbuf[SIFT_VEC_LEN] pg_attribute_aligned(SIFT_VEC_ALIGN);
	uint16		gidx[SIFT_VEC_LEN];
	Datum		dvals[SIFT_VEC_LEN];

	if (ngroups == 0)
		return;
	for (int k = 0; k < s->nkeys; k++)
	{
		const SiftVecType vt = sift_agg_vec_type_of(s->key[k].typid);

		kbufs[k] = palloc_aligned((Size) SIFT_VEC_LEN * sift_vec_cell_size(vt) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	}
	build_key_vecs(p, groups, NULL, ngroups, codes, kvecs, kptrs, kbufs, kvalid);
	sift_two_fold_merge_vecs(fold, kptrs, acc, ngroups, -1, NULL, cells);
	for (uint32 m = p->distinct; m != 0; m &= m - 1)
	{
		const int	j = __builtin_ctz(m);
		const Oid	dt = s->agg[j].arg.typid;
		const SiftVecType dvt = sift_agg_vec_type_of(dt);
		uint16		n = 0;

		for (uint16 i = 0; i < nvalues; i++)
		{
			if (values[i].agg == j)
			{
				gidx[n] = values[i].group;
				dvals[n] = values[i].value;
				n++;
			}
			if (n > 0 && (n == SIFT_VEC_LEN || i + 1 == nvalues))
			{
				SiftVec		dv = {.data = dbuf,.len = n,.all_valid = true,.dense = true,.type = dvt};

				for (uint16 r = 0; r < n; r++)
					if (dvt == SVEC_I32)
						((int32 *) dbuf)[r] = (int32) sift_two_stream_outer_datum_word(dt, dvals[r]);
					else
						dbuf[r] = sift_two_stream_outer_datum_word(dt, dvals[r]);
				build_key_vecs(p, groups, gidx, n, codes, kvecs, kptrs, kbufs, kvalid);
				sift_two_fold_merge_vecs(fold, kptrs, NULL, n, j, &dv, 0);
				n = 0;
			}
		}
	}
	for (int k = 0; k < s->nkeys; k++)
		pfree(kbufs[k]);
}

bool
sift_two_stream_outer_emit(TwoFold *fold, const StreamOuterBatch *b, const SiftAggGenKeys *codes, uint32 coded)
{
	const StreamOuterPlan *p = b->p;

	(void) coded;
	if (b->full)
		return false;
	if (p->spine != NULL && sift_two_hash_left(p->spine_hash))
	{
		for (uint32 w = 0; w < b->spine_words; w++)
		{
			uint64		bits = b->spine_matched[w];

			while (bits != 0)
			{
				const int	bit = __builtin_ctzll(bits);

				sift_two_hash_mark_matched(p->spine_hash, (int64) w * 64 + bit);
				bits &= bits - 1;
			}
		}
	}
	for (uint32 s = 0; s < b->nsegs; s++)
	{
		const StreamOuterSeg *seg = &b->segs[s];

		emit_table(fold, p, seg->groups, seg->acc, seg->ngroups, seg->cells, seg->values, seg->nvalues, codes);
	}
	emit_table(fold, p, b->groups, b->acc, b->ngroups, b->cells, b->values, b->nvalues, codes);
	return true;
}

bool
sift_f2_unnest_apply_two_cov_mask(UnRun *u, const SiftF2ExtBatch *b, int words)
{
	const SiftTwoGranCov *e;
	const SiftVec *dv;
	uint64		any = 0;

	if (u->two_cov == NULL || b->part == NULL || u->cov_date_col < 0)
		return true;
	if (!u->cov_cache_valid || u->cov_cache_gen != b->part->part_gen || u->cov_cache_g != b->granule)
	{
		u->cov_cache_gen = b->part->part_gen;
		u->cov_cache_g = b->granule;
		u->cov_cache_entry = sift_two_cov_find(u->two_cov, b->part->part_gen, b->granule);
		u->cov_cache_valid = true;
	}
	e = u->cov_cache_entry;
	if (e == NULL || e->whole_granule || e->nmonths == 0)
		return e == NULL || !e->whole_granule ||
			(e->arm_mask & u->two_cov->all_arms_mask) != u->two_cov->all_arms_mask;
	dv = &b->col[u->pcol[u->cov_date_col]];
	for (int w = 0; w < words; w++)
	{
		uint64		bits = u->bs.mask[w];

		for (uint64 m = bits; m != 0; m &= m - 1)
		{
			const uint32 r = (uint32) (w * 64 + __builtin_ctzll(m));
			int64		d;

			if (!sift_vec_valid_at(dv, r))
				continue;
			d = dv->type == SVEC_I32 ? (int64) ((const int32 *) dv->data)[r]
				: ((const int64 *) dv->data)[r];
			for (uint32 i = 0; i < e->nmonths; i++)
				if (d >= e->day_lo[i] && d <= e->day_hi[i])
				{
					bits &= ~(UINT64CONST(1) << (r & 63));
					break;
				}
		}
		u->bs.mask[w] = bits;
		any |= bits;
	}
	return any != 0;
}
