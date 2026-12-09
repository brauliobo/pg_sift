/*
 * col/f2/scope/added_keys.c - the key set that prunes the L0 slabs and the parts the summary does not name: by time_leaf, or by the members of the keys
 */
/* check-memory: allow-allocs the owned members of a pair map, at most SIFT_F2S_OWN_IN_MAX */
#include "postgres.h"

#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"

#define SIFT_F2S_OWN_IN_MAX			65536U

/* The read has added parts, L0 slabs, pending deletes or unsettled parts to prune by the members of the keys: a clean read loads no pairs for it */
static bool
added_or_pending(const SiftF2ScopeParts *p, const SiftManifestRead *mr)
{
	if (p->nadd > 0)
		return true;
	for (int k = 0; k < mr->n; k++)
	{
		const SiftPartTailView *tv = sift_f2s_tail(p, k);

		if ((tv != NULL ? tv->l0_head : sift_part_l0_head(p->rel, &mr->entries[k])) != InvalidBlockNumber)
			return true;
	}
	return sift_f2s_pend_need_mask(p, mr);
}

/* The members of the keys a full pair map names: their values while SIFT_F2S_OWN_IN_MAX or fewer, their bounds always */
typedef struct OwnedMembers
{
	SiftColValue *vals;
	uint32		n;
	uint32		cap;
	int64		lo;
	int64		hi;
} OwnedMembers;

static void
owned_members(SiftF2ScopeParts *p, const SiftScopePairMap *pm, OwnedMembers *own)
{
	for (uint32 i = 0; i < pm->nmembers; i++)
	{
		const int64 m = pm->member_ids[i];

		if (!sift_f2s_owns_any(p, m, p->fkeys, p->nfkeys))
			continue;
		own->lo = Min(own->lo, m);
		own->hi = Max(own->hi, m);
		if (own->n == own->cap && own->cap < SIFT_F2S_OWN_IN_MAX)
		{
			const uint32 cap = own->cap == 0 ? 64 : own->cap * 2;

			own->vals = own->vals == NULL ? palloc(cap * sizeof(SiftColValue)) : repalloc(own->vals, cap * sizeof(SiftColValue));
			own->cap = cap;
		}
		if (own->n < own->cap)
			own->vals[own->n] = (SiftColValue) {.v.i = m};
		own->n++;
	}
}

/* The predicates on the member leaf that keep the owned members: their IN list, or past SIFT_F2S_OWN_IN_MAX of them the range they span */
static int
owned_preds(const SiftF2ScopeParts *p, const OwnedMembers *own, SiftColPred *preds, SiftColValue *vals)
{
	const int	leaf = p->sc->member_leaf;

	if (own->n <= SIFT_F2S_OWN_IN_MAX)
	{
		preds[0] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IN,.nvals = (int) own->n,.vals = own->vals};
		return 1;
	}
	vals[0] = (SiftColValue) {.v.i = own->lo};
	vals[1] = (SiftColValue) {.v.i = own->hi};
	preds[0] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[0]};
	preds[1] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[1]};
	return 2;
}

bool
sift_f2s_added_keyset(SiftF2ScopeParts *p, const SiftManifestRead *mr, const SiftF2Rel *f, SiftF2KeySet *ks, bool *empty)
{
	SiftColPred preds[2];
	SiftColValue vals[2];
	int			np = 0;

	*empty = false;
	if (f->nkey == 0)
		return false;
	if (!p->added_span.all && p->sc->time_leaf >= 0 && f->key_cols[0] == p->sc->time_leaf)
	{
		const int64 unit = Max(p->sc->time_unit, 1);

		if (sift_scope_span_empty(p->added_span))
		{
			*empty = true;
			return false;
		}
		if (p->added_span.lo > PG_INT64_MIN)
		{
			int64		lo = p->added_span.lo / unit;

			if (p->added_span.lo % unit != 0 && p->added_span.lo < 0)
				lo--;
			vals[np] = (SiftColValue) {.v.i = lo};
			preds[np] = (SiftColPred) {.col = p->sc->time_leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[np]};
			np++;
		}
		if (!p->added_span.hi_open)
		{
			int64		hi = p->added_span.hi / unit;

			if (p->added_span.hi % unit > 0)
				hi++;
			vals[np] = (SiftColValue) {.v.i = hi - 1};
			preds[np] = (SiftColPred) {.col = p->sc->time_leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[np]};
			np++;
		}
		if (np == 0)
			return false;
		if (!sift_f2_key_set(p->rel, f, preds, np, ks))
		{
			*empty = true;
			return false;
		}
		return true;
	}
	if (f->key_cols[0] == p->sc->member_leaf && p->nfkeys > 0 && p->nchanged == 0 && p->sc->mem == NULL)
	{
		const SiftScopePairMap *pm = added_or_pending(p, mr) ? sift_f2s_pairs(p) : p->pm;
		OwnedMembers own = {.lo = PG_INT64_MAX,.hi = PG_INT64_MIN};
		bool		any;

		if (pm == NULL || pm->probe != NULL || pm->base != NULL)
			return false;
		owned_members(p, pm, &own);
		any = own.n > 0 && sift_f2_key_set(p->rel, f, preds, owned_preds(p, &own, preds, vals), ks);
		if (own.vals != NULL)
			pfree(own.vals);
		*empty = !any;
		return any;
	}
	return false;
}
