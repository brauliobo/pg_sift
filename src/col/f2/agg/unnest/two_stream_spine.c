/* check-memory: allow-allocs prebound unique-spine hash table and projected keys scoped to scan_cx */
#include "postgres.h"

#include "utils/datum.h"
#include "utils/memutils.h"

#include "agg/safety.h"
#include "col/f2/agg/unnest/two_stream_outer.h"
#include "core/hash.h"
#include "core/popcount.h"

bool
sift_two_stream_outer_int_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

bool
sift_two_stream_outer_fixed_type(Oid t)
{
	return sift_two_stream_outer_int_type(t) || t == DATEOID || t == BOOLOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID;
}

int64
sift_two_stream_outer_datum_word(Oid t, Datum d)
{
	switch (t)
	{
		case INT2OID:
			return DatumGetInt16(d);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(d);
		case BOOLOID:
			return DatumGetBool(d) ? 1 : 0;
		default:
			return DatumGetInt64(d);
	}
}

int64
sift_two_stream_outer_add_lit(StreamOuterPlan *out, Oid t, Datum d)
{
	const bool	is_str = (t == TEXTOID || t == VARCHAROID);
	SiftStrView sv = {0};
	Datum		copied = 0;

	if (is_str)
	{
		struct varlena *v = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
		const int	len = VARSIZE_ANY_EXHDR(v);
		const char *ptr = VARDATA_ANY(v);

		for (uint32 i = 0; i < out->nlits; i++)
			if (out->lit_sv[i].len == (uint32) len &&
				(len == 0 || memcmp(sift_vstr_bytes(&out->lit_sv[i]), ptr, (size_t) len) == 0))
				return -(int64) (i + 1);
		char	   *copy = palloc(Max(len, 1));

		if (len > 0)
			memcpy(copy, ptr, (size_t) len);
		sv = sift_vstr_make(copy, (uint32) len);
		copied = datumCopy(d, false, -1);
	}
	else
		copied = datumCopy(d, false, -1);

	if (out->nlits == out->lits_cap)
	{
		const uint32 ncap = out->lits_cap == 0 ? 16 : out->lits_cap * 2;
		SiftStrView *nsv = palloc_aligned((Size) ncap * sizeof(*nsv), SIFT_VEC_ALIGN, 0);

		if (out->lit_sv != NULL)
		{
			memcpy(nsv, out->lit_sv, (Size) out->nlits * sizeof(*nsv));
			pfree(out->lit_sv);
		}
		out->lit_sv = nsv;
		out->lit_datum = out->lit_datum == NULL ?
			palloc((Size) ncap * sizeof(*out->lit_datum)) :
			repalloc(out->lit_datum, (Size) ncap * sizeof(*out->lit_datum));
		out->lits_cap = ncap;
	}
	{
		const uint32 idx = out->nlits++;

		out->lit_sv[idx] = sv;
		out->lit_datum[idx] = copied;
		return -(int64) (idx + 1);
	}
}

static uint64
spine_key_hash(int nskeys, const int64 *vals, uint32 valid)
{
	uint64		h = sift_two_stream_mix64(valid);

	for (int s = 0; s < nskeys; s++)
		h = sift_fold64(h, ((valid >> s) & 1) ? (uint64) vals[s] : SIFT_FIB64);
	return sift_fmix64(h);
}

bool
sift_two_stream_spine_build(StreamOuterPlan *out, const StreamPlan *plan, const TwoDirectInput *inputs,
							TwoFold *fold, TwoHash *spine, const List *spine_keys,
							SiftAggGenKeys *codes, uint32 coded)
{
	const SiftAggSpec *spec = plan->outer;
	const SiftAggSpec *base = plan->base->state->spec;
	const int	nskeys = list_length(spine_keys);
	const int64 nrows64 = sift_two_hash_nrows(spine);
	int			var_key[SIFT_AGG_MAX_KEYS];

	if (sift_two_hash_spilled(spine) || !sift_two_hash_unique_keys(spine) || sift_two_hash_has_match(spine) ||
		nskeys <= 0 || nskeys > SIFT_AGG_MAX_KEYS || nskeys != sift_two_hash_nkeys(spine) || nrows64 > UINT32_MAX / 2)
		return false;

	StreamSpineMap *sm = palloc0(sizeof(*sm));

	sm->nskeys = nskeys;
	sm->nrows = (uint32) nrows64;
	for (int s = 0; s < nskeys; s++)
	{
		const Var  *v = list_nth_node(Var, spine_keys, s);
		const int	att = v->varattno - 1;
		const Oid	ct = v->vartype;
		const Oid	st = sift_two_hash_spine_typid(spine, s);
		const bool	fixed = sift_two_stream_outer_fixed_type(ct) && sift_two_stream_outer_fixed_type(st) &&
			(ct == st || (sift_two_stream_outer_int_type(ct) && sift_two_stream_outer_int_type(st)));
		const bool	str = !fixed && (ct == TEXTOID || ct == VARCHAROID) && st == ct &&
			agg_coll_det(sift_two_hash_collid(spine, s));

		var_key[s] = -1;
		if (!fixed && !str)
			return false;
		if (sift_two_hash_null_safe(spine, s))
			sm->null_safe |= UINT32_C(1) << s;
		for (int a = 0; a < plan->narms; a++)
		{
			const StreamArm *arm = &plan->arm[a];
			const StreamOutput *o = &arm->out[att];

			if (o->constant != NULL)
			{
				if (o->constant->constisnull)
					sm->src[a][s] = STREAM_OUTER_KEY_NULL;
				else
				{
					sm->src[a][s] = STREAM_OUTER_KEY_CONST;
					if (fixed)
						sm->src_const[a][s] = sift_two_stream_outer_datum_word(ct, o->constant->constvalue);
				}
			}
			else if (o->slot >= 0 && o->slot < arm->state->spec->nkeys)
			{
				const int	j = arm->key[o->slot];

				if (fixed)
				{
					if (!sift_two_stream_outer_fixed_type(base->key[j].typid))
						return false;
				}
				else
				{
					if (base->key[j].typid != ct || codes == NULL || ((coded >> j) & 1) == 0 ||
						!agg_coll_det(base->key[j].collid) || (var_key[s] >= 0 && var_key[s] != j))
						return false;
					var_key[s] = j;
					sm->coded_keys |= UINT32_C(1) << s;
				}
				sm->src[a][s] = (int8) j;
			}
			else
				return false;
		}
		if (str)
		{
			for (int a = 0; a < plan->narms; a++)
			{
				const StreamOutput *o = &plan->arm[a].out[att];

				if (sm->src[a][s] == STREAM_OUTER_KEY_CONST)
					sm->src_const[a][s] = var_key[s] >= 0 ?
						sift_agg_genkeys_intern(codes, var_key[s], o->constant->constvalue) :
						sift_two_stream_outer_add_lit(out, ct, o->constant->constvalue);
			}
		}
	}
	sm->nproj = 0;
	for (int k = 0; k < spec->nkeys; k++)
		sm->proj_slot[k] = ((out->spine_keys >> k) & 1) ? (int8) (sm->nproj++) : -1;

	if (sm->nrows > 0)
	{
		uint32		ht_cap = 16;

		while (ht_cap < sm->nrows * 2)
			ht_cap <<= 1;
		sm->ht_mask = ht_cap - 1;
		sm->ht = palloc0((Size) ht_cap * sizeof(uint32));
		sm->join_keys = palloc((Size) sm->nrows * nskeys * sizeof(int64));
		sm->join_valid = palloc0((Size) sm->nrows * sizeof(uint32));
		if (sm->nproj > 0)
		{
			sm->proj_keys = palloc0((Size) sm->nrows * sm->nproj * sizeof(int64));
			sm->proj_valid = palloc0((Size) sm->nrows * sizeof(uint32));
		}
		for (uint32 r = 0; r < sm->nrows; r++)
		{
			const Datum *rkeys = NULL;
			const bool *rnulls = NULL;
			TupleTableSlot *slot = sift_two_hash_row_at(spine, r, &rkeys, &rnulls);
			int64	   *jk = &sm->join_keys[(Size) r * nskeys];
			uint32		jv = 0;
			bool		can_match = true;

			for (int s = 0; s < nskeys; s++)
			{
				if (rnulls[s])
				{
					jk[s] = 0;
					if (!((sm->null_safe >> s) & 1))
						can_match = false;
				}
				else
				{
					const Oid	st = sift_two_hash_spine_typid(spine, s);

					jk[s] = sift_two_stream_outer_fixed_type(st) ?
						sift_two_stream_outer_datum_word(st, rkeys[s]) :
						var_key[s] >= 0 ? sift_agg_genkeys_intern(codes, var_key[s], rkeys[s]) :
						sift_two_stream_outer_add_lit(out, st, rkeys[s]);
					jv |= UINT32_C(1) << s;
				}
			}
			sm->join_valid[r] = jv;
			if (can_match)
			{
				uint32		at = (uint32) spine_key_hash(nskeys, jk, jv) & sm->ht_mask;

				while (sm->ht[at] != 0)
					at = (at + 1) & sm->ht_mask;
				sm->ht[at] = r + 1;
			}
			for (int k = 0; k < spec->nkeys; k++)
			{
				const int	ps = sm->proj_slot[k];
				Datum		d;

				if (ps < 0)
					continue;
				if (sift_two_fold_eval_spine(fold, inputs, spec->key[k].attno - 1, slot, &d))
				{
					const Oid	t = spec->key[k].typid;

					sm->proj_valid[r] |= UINT32_C(1) << ps;
					sm->proj_keys[(Size) r * sm->nproj + ps] = sift_two_stream_outer_fixed_type(t) ?
						sift_two_stream_outer_datum_word(t, d) : sift_two_stream_outer_add_lit(out, t, d);
				}
			}
		}
	}
	out->spine = sm;
	out->spine_hash = spine;
	return true;
}

int64
sift_two_stream_spine_probe(const StreamOuterPlan *p, uint8 arm, SiftVec *const *words, uint16 row,
							const int64 *direct_words, uint32 key_valid)
{
	const StreamSpineMap *sm = p->spine;
	const SiftAggSpec *base = p->plan->base->state->spec;
	int64		svals[SIFT_AGG_MAX_KEYS];
	uint32		svalid = 0;

	if (sm->nrows == 0)
		return -1;
	for (int s = 0; s < sm->nskeys; s++)
	{
		const int8	src = sm->src[arm][s];

		if (src == STREAM_OUTER_KEY_NULL)
		{
			svals[s] = 0;
			if (!((sm->null_safe >> s) & 1))
				return -1;
		}
		else if (src == STREAM_OUTER_KEY_CONST)
		{
			svals[s] = sm->src_const[arm][s];
			svalid |= UINT32_C(1) << s;
		}
		else if (((key_valid >> src) & 1) == 0)
		{
			svals[s] = 0;
			if (!((sm->null_safe >> s) & 1))
				return -1;
		}
		else
		{
			const Oid	t = ((sm->coded_keys >> s) & 1) ? INT8OID : base->key[src].typid;

			svals[s] = direct_words != NULL ? direct_words[src] :
				sift_two_stream_word(words[src], t, row);
			svalid |= UINT32_C(1) << s;
		}
	}
	{
		uint32		at = (uint32) spine_key_hash(sm->nskeys, svals, svalid) & sm->ht_mask;

		while (sm->ht[at] != 0)
		{
			const uint32 r = sm->ht[at] - 1;

			if (sm->join_valid[r] == svalid)
			{
				const int64 *jk = &sm->join_keys[(Size) r * sm->nskeys];
				bool		eq = true;

				for (int s = 0; s < sm->nskeys; s++)
					if (((svalid >> s) & 1) && jk[s] != svals[s])
					{
						eq = false;
						break;
					}
				if (eq)
					return (int64) r;
			}
			at = (at + 1) & sm->ht_mask;
		}
	}
	return -1;
}

void
sift_two_stream_build_rollup_dag(StreamPlan *plan)
{
	bool		placed[32] = {0};

	plan->nroots = 0;
	plan->nchildren = 0;
	for (int a = 0; a < plan->narms; a++)
	{
		const uint32 ma = plan->arm[a].key_mask;
		const uint32 na = plan->arm[a].notnull;
		const int	ba = (int) sift_pc64((uint64) ma);
		int			best = -1;
		int			best_bits = 64;

		for (int p = 0; p < plan->narms; p++)
		{
			const uint32 mp = plan->arm[p].key_mask;
			const uint32 np = plan->arm[p].notnull;
			const uint32 extra_nn = na & ~np;
			const int	bp = (int) sift_pc64((uint64) mp);

			if (p == a || (ma & mp) != ma || (np & na) != np || (extra_nn & mp) != extra_nn)
				continue;
			if (bp < ba || (bp == ba && p > a))
				continue;
			if (bp < best_bits)
			{
				best = p;
				best_bits = bp;
			}
		}
		plan->rollup_parent[a] = (int8) best;
		if (best < 0)
		{
			plan->roots[plan->nroots++] = (uint8) a;
			placed[a] = true;
		}
	}
	while (plan->nroots + plan->nchildren < plan->narms)
	{
		for (int a = 0; a < plan->narms; a++)
		{
			if (!placed[a] && placed[plan->rollup_parent[a]])
			{
				plan->children[plan->nchildren++] = (uint8) a;
				placed[a] = true;
			}
		}
	}
}
