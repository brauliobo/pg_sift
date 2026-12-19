/*
 * col/f2/lookup/raw_cube.c - Format 2.4 lookup-independent intermediate cubes
 * (SEC_LOOKUP_RAW_CUBE, 0x021C).
 */
#include "postgres.h"
#include "core/bounds.h"

#include "common/hashfn.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/raw_cube_int.h"
#include "col/f2/preagg/cube_dims.h"
#include "col/f2/preagg/image.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/merge.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/preagg/v2_compact.h"
#include "col/f2/preagg/v2_compat.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/memtrack.h"
#include "core/sift.h"
#include "core/span.h"
#include "core/steps.h"

struct SiftLookupRawCubeBuild
{
	MemoryContext cx;
	MemoryContext gcx;
	SiftDerivedListHdr h;
	SiftPreaggPlan out_plan;
	SiftPreaggPlan raw_plan;
	RawCubeMap	map[SIFT_PREAGG_MAX_CUBES];
	int			base_ncols;
	int			n_raw;
	HTAB	   *dict[2];
	SiftPartBuf dict_entries[2];
	uint64		dict_bytes[2];
	SiftPreaggBudget budget;
	SiftPreaggBuild *pa;
	SiftPreaggPart source_view;
	bool		skip;
};

static uint32
lookup_dkey_hash(const void *key, Size size)
{
	return ((const SiftLookupDictKey *) key)->hash;
}

static int
lookup_dkey_cmp(const void *left, const void *right, Size size)
{
	const SiftLookupDictKey *a = (const SiftLookupDictKey *) left;
	const SiftLookupDictKey *b = (const SiftLookupDictKey *) right;

	if (a->len != b->len)
		return a->len < b->len ? -1 : 1;
	return a->len == 0 ? 0 : memcmp(a->p, b->p, a->len);
}

HTAB *
sift_lookup_dict_create(MemoryContext cx, const char *name)
{
	HASHCTL		ctl = {
		.keysize = sizeof(SiftLookupDictKey),
		.entrysize = sizeof(SiftLookupDictEntry),
		.hcxt = cx,
		.hash = lookup_dkey_hash,
		.match = lookup_dkey_cmp
	};

	return hash_create(name, 128, &ctl, HASH_ELEM | HASH_CONTEXT | HASH_FUNCTION | HASH_COMPARE);
}

bool
sift_lookup_dict_intern(HTAB *ht, SiftPartBuf *entries, uint64 *dict_bytes,
						MemoryContext cx, const char *p, uint32 len,
						uint32 hash, uint32 *code_out)
{
	SiftLookupDictKey dkey = {.p = p, .len = len, .hash = hash};
	SiftLookupDictEntry *d = hash_search(ht, &dkey, HASH_FIND, NULL);

	if (d == NULL)
	{
		uint64		bytes = (uint64) len + sizeof(uint32);
		MemoryContext old;
		char	   *copy;

		if (*dict_bytes + bytes > DERIVED_DICT_BYTES)
			return false;
		d = hash_search(ht, &dkey, HASH_ENTER, NULL);
		d->code = hash_get_num_entries(ht) - 1;
		*dict_bytes += bytes;
		old = MemoryContextSwitchTo(cx);
		copy = palloc(len + 1);
		if (len > 0)
			memcpy(copy, p, len);
		copy[len] = '\0';
		d->key.p = copy;
		sift_part_buf_append(entries, &d, sizeof(d));
		MemoryContextSwitchTo(old);
	}
	*code_out = d->code;
	return true;
}

static bool
raw_dict_intern(SiftLookupRawCubeBuild *rc, int i, const char *p, uint32 len, uint32 *code_out)
{
	if (!sift_lookup_dict_intern(rc->dict[i], &rc->dict_entries[i], &rc->dict_bytes[i],
								 rc->cx, p, len, sift_derived_str_hash(p, len), code_out))
	{
		rc->skip = true;
		return false;
	}
	return true;
}

bool
sift_lookup_raw_eligible(const SiftPreaggPlan *plan, const SiftDerivedListHdr *h, bool force_f24)
{
	if (plan == NULL || h == NULL || plan->ncubes <= 0 || h->raw_key_leaf[0] < 0)
		return false;
	for (int k = 0; k < plan->ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &plan->cube[k];
		SiftPreaggCubeDesc tmp;
		RawCubeMap	m;

		if (cd->ndistinct > 0 || cd->nsketches > 0)
			return false;
		if ((cd->flags & SIFT_PCUBE_PER_FACT) && !force_f24 && sift_format_version < SIFT_F2_FMT_2_4)
			return false;
		if (!sift_raw_cube_map_build(cd, h, plan->ncols, &tmp, &m))
			return false;
	}
	return true;
}

SiftLookupRawCubeBuild *
sift_lookup_raw_begin(MemoryContext cx, const SiftPreaggPlan *out_plan,
					  const SiftDerivedListHdr *h, uint32 ng, uint64 cap, bool force_f24)
{
	MemoryContext old;
	SiftLookupRawCubeBuild *rc;
	int			n_raw = h->raw_key_leaf[1] >= 0 ? 2 : 1;

	if (!sift_lookup_raw_eligible(out_plan, h, force_f24))
		return NULL;
	old = MemoryContextSwitchTo(cx);
	rc = palloc0(sizeof(*rc));
	rc->cx = cx;
	rc->gcx = sift_mem_allocset_create(cx, "sift raw cube granule");
	rc->h = *h;
	rc->out_plan = *out_plan;
	rc->base_ncols = out_plan->ncols;
	rc->n_raw = n_raw;
	rc->raw_plan = *out_plan;
	rc->raw_plan.ncols = out_plan->ncols + n_raw;
	rc->raw_plan.ncubes = 0;
	rc->raw_plan.exempt = 0;
	for (int k = 0; k < out_plan->ncubes; k++)
	{
		SiftPreaggCubeDesc cand;
		RawCubeMap	m;
		const bool	is_exempt = (out_plan->exempt & (UINT64_C(1) << k)) != 0;
		int			matched = -1;

		(void) sift_raw_cube_map_build(&out_plan->cube[k], h, out_plan->ncols, &cand, &m);
		rc->map[k] = m;
		for (int j = 0; j < rc->raw_plan.ncubes; j++)
		{
			SiftPreaggCubeDesc *ex = &rc->raw_plan.cube[j];
			const bool	per_fact = (cand.flags & SIFT_PCUBE_PER_FACT) != 0;

			if (!sift_raw_cube_same_payload(&cand, ex))
				continue;
			if ((!per_fact || cand.ndims == ex->ndims) && sift_preagg_cube_dims_subset(&cand, ex))
			{
				if (cand.max_groups_per_gran > ex->max_groups_per_gran)
					ex->max_groups_per_gran = cand.max_groups_per_gran;
				if (is_exempt)
					rc->raw_plan.exempt |= UINT64_C(1) << j;
				matched = j;
				break;
			}
			if (!per_fact && sift_preagg_cube_dims_subset(ex, &cand))
			{
				if (ex->max_groups_per_gran > cand.max_groups_per_gran)
					cand.max_groups_per_gran = ex->max_groups_per_gran;
				*ex = cand;
				if (is_exempt)
					rc->raw_plan.exempt |= UINT64_C(1) << j;
				matched = j;
				break;
			}
		}
		if (matched < 0)
		{
			int			j = rc->raw_plan.ncubes++;

			rc->raw_plan.cube[j] = cand;
			if (is_exempt)
				rc->raw_plan.exempt |= UINT64_C(1) << j;
		}
	}
	{
		SIFT_FIXED_WALK(raw_w, (uint64) n_raw);

		for (int i = 0; i < n_raw; i++)
		{
			SIFT_WALK_STEP(raw_w);
			rc->dict[i] = sift_lookup_dict_create(cx, "sift raw cube dict");
		}
	}
	rc->budget = (SiftPreaggBudget) {.slack = SIFT_PAG_BUDGET_SLACK, .cap = cap};
	rc->pa = sift_preagg_v2_begin(&rc->raw_plan, ng, &rc->budget);
	MemoryContextSwitchTo(old);
	return rc;
}

bool
sift_lookup_elem_str(const SiftColIn *c, const SiftDictEnc *dict, uint32 e, const char **p, uint32 *len)
{
	if ((c->isnull && c->isnull[e]) || (c->tag && c->tag[e] == SIFT_COLTAG_JNULL))
	{
		*p = NULL;
		*len = 0;
		return false;
	}
	if (c->dcode)
	{
		uint32		code = c->dcode[e];

		*p = dict->p[code];
		*len = dict->len[code];
		return true;
	}
	*p = c->s[e];
	*len = c->slen[e];
	return true;
}

bool
sift_lookup_raw_add(SiftLookupRawCubeBuild *rc, uint32 g,
					const SiftColIn *cols, const SiftDictEnc *const *dicts,
					int nrows, const bool *selected, uint64 bytes)
{
	MemoryContext old;
	SiftColIn  *all;
	const SiftDictEnc **adict;
	const SiftColIn *list;
	uint32		base;
	uint32		n;
	bool		ok = true;

	if (rc == NULL || rc->skip)
		return false;
	old = MemoryContextSwitchTo(rc->gcx);
	list = &cols[rc->h.list_group1 - 1];
	for (int c = 0; c < rc->base_ncols; c++)
		if (cols[c].eoff != NULL && cols[c].group1 == rc->h.list_group1)
		{
			list = &cols[c];
			break;
		}
	base = list->eoff[0];
	n = list->eoff[nrows] - base;
	all = palloc_array(SiftColIn, rc->raw_plan.ncols);
	adict = palloc0_array(const SiftDictEnc *, rc->raw_plan.ncols);
	memcpy(all, cols, rc->base_ncols * sizeof(*all));
	if (dicts != NULL)
		memcpy(adict, dicts, rc->base_ncols * sizeof(*adict));
	{
		SIFT_FIXED_WALK(raw_w, (uint64) rc->n_raw);

		for (int i = 0; i < rc->n_raw; i++)
		{
			int			rleaf = rc->h.raw_key_leaf[i];
			uint32	   *code = palloc0_array(uint32, Max(n, 1));
			bool	   *null = palloc_array(bool, Max(n, 1));
			SIFT_DISJOINT_WALK(elem_w, (uint64) n);

			SIFT_WALK_STEP(raw_w);
			for (uint32 e = 0; e < n; e++)
			{
				const char *p = NULL;
				uint32		plen = 0;

				SIFT_WALK_STEP(elem_w);

			if (!sift_lookup_elem_str(&cols[rleaf], dicts ? dicts[rleaf] : NULL, e, &p, &plen))
				null[e] = true;
			else
			{
				null[e] = false;
				if (!raw_dict_intern(rc, i, p, plen, &code[e]))
				{
					ok = false;
					break;
				}
			}
		}
		if (!ok)
			break;
		all[rc->base_ncols + i] = (SiftColIn) {
			.kind = SIFT_CELL_STR, .group1 = rc->h.list_group1,
			.dcode = code, .isnull = null
		};
	}
	}
	if (ok && rc->h.bypass_leaf >= 0)
	{
		const SiftColIn *flag = &cols[rc->h.bypass_leaf];
		/* check-memory: allow bounded to one granule */
		bool	   *bnull = palloc_array(bool, Max(nrows, 1));
		/* check-memory: allow bounded to one granule */
		int64	   *bval = palloc0_array(int64, Max(nrows, 1));

		for (int row = 0; row < nrows; row++)
		{
			uint8		tag = flag->tag ? flag->tag[row] : 0;
			bool		bypass = sift_key_row_present(flag->isnull && flag->isnull[row], tag);

			bnull[row] = !bypass;
			bval[row] = bypass ? 1 : 0;
		}
		all[rc->h.bypass_leaf] = (SiftColIn) {.kind = SIFT_CELL_INT, .i = bval, .isnull = bnull};
	}
	if (ok)
	{
		sift_preagg_v2_grow(rc->pa, g + 1);
		ok = sift_preagg_v2_add_selected(rc->pa, g, all, nrows, adict, selected, bytes);
	}
	if (!ok)
		rc->skip = true;
	MemoryContextSwitchTo(old);
	MemoryContextReset(rc->gcx);
	return ok;
}

void
sift_lookup_raw_skip_granule(SiftLookupRawCubeBuild *rc, uint32 g)
{
	if (rc != NULL && !rc->skip && rc->pa != NULL)
		sift_preagg_v2_skip_granule(rc->pa, g);
}

void
sift_lookup_raw_abort(SiftLookupRawCubeBuild *rc)
{
	if (rc != NULL)
		rc->skip = true;
}

uint64
sift_lookup_raw_used(const SiftLookupRawCubeBuild *rc)
{
	if (rc == NULL || rc->skip)
		return 0;
	return rc->budget.used_exempt + rc->budget.used[0] + rc->budget.used[1] +
		rc->dict_bytes[0] + rc->dict_bytes[1];
}

typedef struct RawCopyCtx
{
	SiftLookupRawCubeBuild *dst;
	const SiftLookupRawCubePart *src;
} RawCopyCtx;

static bool
raw_copy_key(void *arg, int leaf, int64 *key)
{
	const RawCopyCtx *c = (const RawCopyCtx *) arg;
	int			slot;
	const SiftPartDict *dict;
	uint32		code;
	uint32		off;
	uint32		len;

	if (leaf < SIFT_DERIVED_LEAF_BASE)
		return true;
	slot = leaf - SIFT_DERIVED_LEAF_BASE;
	if (slot < 0 || slot >= c->dst->n_raw)
		return false;
	dict = &c->src->dict[slot];
	if ((uint64) *key >= dict->n)
		return false;
	off = dict->off[*key];
	len = dict->off[*key + 1] - off;
	if (!raw_dict_intern(c->dst, slot, dict->bytes + off, len, &code))
		return false;
	*key = code;
	return true;
}

/* the copied cells of a granule keep the dimensions of the stored cube: put them in the order of the cube of this build */
static void
order_copied_dims(SiftPreaggBuild *pa, uint32 slot, int8 (*dim_from)[SIFT_PREAGG_MAX_DIMS])
{
	SIFT_FIXED_WALK(cubes, pa->plan.ncubes);

	sift_phase_visit(sift_resource_id(col_lookup_raw_copy, order_copied_dims_visits, count));
	for (int k = 0; k < pa->plan.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pa->plan.cube[k];
		const uint32 size = sift_pag_cell_size(cd);
		SIFT_DISJOINT_WALK(cells, (uint64) (pa->first[k][slot + 1] - pa->first[k][slot]));

		SIFT_WALK_STEP(cubes);
		for (uint32 i = pa->first[k][slot]; i < pa->first[k][slot + 1]; i++)
		{
			SiftPreaggGroupHdr *gh = (SiftPreaggGroupHdr *) (pa->cells[k].data + (uint64) i * size);
			const SiftPreaggGroupHdr stored = *gh;
			SIFT_FIXED_WALK(dims, cd->ndims);

			SIFT_WALK_STEP(cells);
			gh->dim_null_mask = 0;
			for (int d = 0; d < cd->ndims; d++)
			{
				SIFT_WALK_STEP(dims);
				gh->keys[d] = stored.keys[dim_from[k][d]];
				if (stored.dim_null_mask & (1U << dim_from[k][d]))
					gh->dim_null_mask |= 1U << d;
			}
		}
	}
}

bool
sift_lookup_raw_copy_granule(SiftLookupRawCubeBuild *rc, const SiftDerivedListPart *src,
							 uint32 g, uint32 slot, const SiftGranuleDesc *gd)
{
	RawCopyCtx	c;
	int8		dim_from[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_DIMS];

	const SiftLookupRawCubePart *rcp;

	if (rc == NULL || rc->skip)
		return false;
	rcp = sift_derived_list_raw_cube(src);
	if (rcp == NULL)
	{
		rc->skip = true;
		return false;
	}
	sift_phase_visit(sift_resource_id(col_lookup_raw_copy, copy_granule_visits, count));
	c = (RawCopyCtx) {.dst = rc, .src = rcp};
	if (!sift_raw_cube_source_view(&rc->raw_plan, rc->base_ncols, rc->n_raw, rcp->preagg, &rc->source_view, dim_from) ||
		!sift_preagg_v2_copy_granule(rc->pa, src->source, &rc->source_view,
									 rcp->pa_sec, g, slot, gd, raw_copy_key, &c))
	{
		rc->skip = true;
		return false;
	}
	order_copied_dims(rc->pa, slot, dim_from);
	return true;
}

static int
lookup_dict_cmp(const void *a, const void *b)
{
	const SiftLookupDictEntry *x = *(SiftLookupDictEntry *const *) a;
	const SiftLookupDictEntry *y = *(SiftLookupDictEntry *const *) b;
	uint32		mlen = Min(x->key.len, y->key.len);
	int			cmp = mlen ? memcmp(x->key.p, y->key.p, mlen) : 0;

	if (cmp != 0)
		return cmp;
	return (x->key.len > y->key.len) - (x->key.len < y->key.len);
}

uint32 *
sift_lookup_dict_write(SiftPartBuf *dict, SiftPartBuf *out)
{
	uint32		n = dict->len / sizeof(SiftLookupDictEntry *);
	SiftLookupDictEntry **entries = (SiftLookupDictEntry **) dict->data;
	uint32	   *rank = palloc_array(uint32, Max(n, 1));
	uint32		off = 0;

	if (n > 1)
		qsort(entries, n, sizeof(*entries), lookup_dict_cmp);
	sift_part_buf_append(out, &n, sizeof(n));
	sift_part_buf_append(out, &off, sizeof(off));
	for (uint32 i = 0; i < n; i++)
	{
		off += entries[i]->key.len;
		rank[entries[i]->code] = i;
		sift_part_buf_append(out, &off, sizeof(off));
	}
	for (uint32 i = 0; i < n; i++)
		if (entries[i]->key.len > 0)
			sift_part_buf_append(out, entries[i]->key.p, entries[i]->key.len);
	return rank;
}

int
sift_lookup_raw_cell_cmp(const void *a, const void *b)
{
	const SiftPreaggGroupHdr *x = (const SiftPreaggGroupHdr *) a;
	const SiftPreaggGroupHdr *y = (const SiftPreaggGroupHdr *) b;

	if (x->dim_null_mask != y->dim_null_mask)
		return x->dim_null_mask < y->dim_null_mask ? -1 : 1;
	for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
		if (x->keys[d] != y->keys[d])
			return x->keys[d] < y->keys[d] ? -1 : 1;
	return 0;
}

static void
raw_virtualize(SiftLookupRawCubeBuild *rc, uint32 ng, uint32 **rank)
{
	SiftPreaggBuild *pa = rc->pa;

	sift_preagg_v2_grow(pa, ng);
	for (int c = 0; c < pa->plan.ncubes; c++)
	{
		SiftPreaggCubeDesc *cd = &pa->plan.cube[c];
		const uint32 *dir = pa->first[c];
		uint32		cell = sift_pag_cell_size(cd);
		char	   *cells = pa->cells[c].data;

		for (int d = 0; d < cd->ndims; d++)
		{
			int			i = (int) cd->dim_leaf[d] - rc->base_ncols;

			if (i < 0 || i >= rc->n_raw)
				continue;
			cd->dim_leaf[d] = SIFT_DERIVED_LEAF(i);
			for (uint32 k = 0; k < dir[ng]; k++)
			{
				SiftPreaggGroupHdr *gh = (SiftPreaggGroupHdr *) (cells + (uint64) k * cell);

				if (!(gh->dim_null_mask & (1U << d)))
					gh->keys[d] = rank[i][gh->keys[d]];
			}
		}
		for (uint32 g = 0; g < ng; g++)
		{
			if (dir[g + 1] > dir[g] + 1)
			{
				/* check-complexity: allow qsort-in-loop: each granule is a separate run of at most 8192 cells */
				qsort(cells + (uint64) dir[g] * cell, dir[g + 1] - dir[g], cell, sift_lookup_raw_cell_cmp);
			}
		}
	}
}

void *
sift_lookup_raw_finish(SiftLookupRawCubeBuild *rc, uint32 ng,
					   const SiftDictEnc *const *images, uint64 *len_out)
{
	SiftPartBuf out = {0};
	uint64		pa_len = 0;
	void	   *pa;
	uint32	   *rank[2] = {NULL, NULL};
	SiftLookupRawHdr hdr = {0};

	*len_out = 0;
	if (rc == NULL || rc->skip || rc->pa == NULL || ng == 0)
		return NULL;
	if (images != NULL && !sift_preagg_v2_remap_images(rc->pa, ng, images))
		return NULL;
	hdr.magic = SIFT_LOOKUP_RAW_MAGIC;
	hdr.version = SIFT_LOOKUP_RAW_VERSION;
	hdr.ngranules = ng;
	hdr.ncubes = (uint16) rc->raw_plan.ncubes;
	hdr.n_raw = (uint16) rc->n_raw;
	sift_part_buf_append(&out, &hdr, sizeof(hdr));
	{
		SIFT_FIXED_WALK(raw_w, (uint64) rc->n_raw);

		for (int i = 0; i < rc->n_raw; i++)
		{
			SIFT_WALK_STEP(raw_w);
			sift_part_buf_pad8(&out);
			hdr.dict_off[i] = (uint32) out.len;
			rank[i] = sift_lookup_dict_write(&rc->dict_entries[i], &out);
			hdr.dict_len[i] = (uint32) (out.len - hdr.dict_off[i]);
		}
	}
	raw_virtualize(rc, ng, rank);
	for (int i = 0; i < rc->n_raw; i++)
		if (rank[i] != NULL)
			pfree(rank[i]);
	pa = sift_preagg_v2_finish_ng(rc->pa, ng, &pa_len);
	if (pa == NULL)
	{
		if (out.data != NULL)
			pfree(out.data);
		return NULL;
	}
	sift_part_buf_pad8(&out);
	hdr.preagg_off = (uint32) out.len;
	hdr.preagg_len = (uint32) pa_len;
	sift_part_buf_append(&out, pa, pa_len);
	memcpy(out.data, &hdr, sizeof(hdr));
	pfree(pa);
	*len_out = out.len;
	return out.data;
}

bool
sift_lookup_dict_decode(char *data, uint32 len, int out_idx, bool check_sorted, SiftPartDict *dict)
{
	uint32		n;
	uint64		head;
	uint32	   *off;
	char	   *str;

	if (len < 2 * sizeof(uint32))
		return false;
	memcpy(&n, data, sizeof(n));
	head = ((uint64) n + 2) * sizeof(uint32);
	if (head > len)
		return false;
	off = (uint32 *) (data + sizeof(n));
	str = data + head;
	if (off[0] != 0 || off[n] != len - head)
		return false;
	{
		SIFT_LINEAR_WALK(dict_w, (uint64) n);

		for (uint32 i = 0; i < n; i++)
		{
			SIFT_WALK_STEP(dict_w);
			if (off[i + 1] < off[i] || off[i + 1] > off[n])
				return false;
			if (check_sorted && i > 0)
			{
				uint32		a = off[i] - off[i - 1],
							b = off[i + 1] - off[i];
				int			cmp = memcmp(str + off[i - 1], str + off[i], Min(a, b));

				if (cmp > 0 || (cmp == 0 && a >= b))
					return false;
			}
		}
	}
	*dict = (SiftPartDict) {
		.col = SIFT_DERIVED_LEAF(out_idx), .kind = SIFT_DICT_KIND_STR,
		.n = n, .off = off, .bytes = str
	};
	return true;
}

const char *
sift_lookup_raw_decode(const void *sec, uint64 len, int ncols,
					   SiftLookupRawHdr *h, SiftPartDict *dict)
{
	const char *data = (const char *) sec;
	uint64		end = sizeof(*h);

	(void) ncols;
	if (len < sizeof(*h))
		return "the lookup raw cube header is truncated";
	memcpy(h, data, sizeof(*h));
	if (h->magic != SIFT_LOOKUP_RAW_MAGIC || h->version != SIFT_LOOKUP_RAW_VERSION ||
		h->flags != 0 || h->n_raw < 1 || h->n_raw > 2)
		return "the lookup raw cube header has invalid fields";
	if (h->preagg_off < sizeof(*h) || h->preagg_off % MAXIMUM_ALIGNOF != 0 ||
		!sift_range_within(h->preagg_off, h->preagg_len, len) ||
		(uint64) h->preagg_off + h->preagg_len != len)
		return "the lookup raw cube embedded pre-aggregate lies outside the section";
	{
		SIFT_FIXED_WALK(raw_w, (uint64) h->n_raw);

		for (int i = 0; i < h->n_raw; i++)
		{
			SIFT_WALK_STEP(raw_w);
			if (h->dict_off[i] < end || h->dict_off[i] % sizeof(uint32) != 0 ||
				!sift_range_within(h->dict_off[i], h->dict_len[i], h->preagg_off) ||
				!sift_lookup_dict_decode((char *) data + h->dict_off[i], h->dict_len[i], i, false, &dict[i]))
				return "a lookup raw cube dictionary is invalid";
			end = (uint64) h->dict_off[i] + h->dict_len[i];
		}
	}
	return NULL;
}

SiftLookupRawCubePart *
sift_lookup_raw_open(Relation rel, const SiftPart *part, MemoryContext cx)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_LOOKUP_RAW_CUBE);
	MemoryContext old;
	SiftLookupRawCubePart *rcp;
	uint64		len = 0;
	char	   *data;
	const char *err;

	if (sec == NULL)
		return NULL;
	SIFT_PREAGG_STAT_ADD(raw_cube_reads, 1);
	old = MemoryContextSwitchTo(cx);
	data = sift_part_read_section(rel, part, SEC_LOOKUP_RAW_CUBE, &len);
	rcp = palloc0(sizeof(*rcp));
	err = sift_lookup_raw_decode(data, len, part->hdr.ncols, &rcp->hdr, rcp->dict);
	if (err != NULL)
	{
		MemoryContextSwitchTo(old);
		return NULL;
	}
	rcp->preagg = sift_preagg_part_open_embedded(rel, part, SEC_LOOKUP_RAW_CUBE,
												 rcp->hdr.preagg_off, rcp->hdr.preagg_len,
												 rcp->hdr.n_raw);
	rcp->pa_sec = data + rcp->hdr.preagg_off;
	rcp->pa_len = rcp->hdr.preagg_len;
	MemoryContextSwitchTo(old);
	return rcp;
}
