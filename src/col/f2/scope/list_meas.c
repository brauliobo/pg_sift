/* check-memory: allow-allocs bounded to rows and elements of one granule */
#include "postgres.h"

#include <math.h>

#include "mb/pg_wchar.h"
#include "miscadmin.h"

#include "col/f2/build/p1_summary.h"
#include "col/f2/cube/span.h"
#include "col/f2/f2.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/store/jsonb_path.h"
#include "table/f2/tbl.h"

static bool
list_group_has_map_key(const SiftF2Store *store, int parent)
{
	for (int k = 0; k < store->ncols; k++)
		if (store->schema->cols[k].parent == parent && sift_f2_def_map_key(&store->schema->cols[k]))
			return true;
	return false;
}

static bool
list_val_bins(const SiftF2Store *store, int val_leaf, double bin_cut[2])
{
	const SiftPreaggDecl *dc = store->spec.preagg_decl;

	for (int b = 0; dc != NULL && b < dc->nbuckets; b++)
		if (dc->bleaf[b] == val_leaf)
		{
			bin_cut[0] = dc->bcut[b][0];
			bin_cut[1] = dc->bcut[b][1];
			return true;
		}
	return false;
}

static bool
list_val_ok(const SiftF2Store *store, int val_leaf, double bin_cut[2])
{
	const SiftColDef *d = &store->schema->cols[val_leaf];

	if (d->parent < 0 || store->schema->cols[d->parent].parent >= 0 ||
		d->kind != SIFT_COLK_SCALAR || (d->flags & SIFT_COLD_LOSSY) ||
		sift_f2_def_map_key(d) || list_group_has_map_key(store, d->parent))
		return false;
	if (d->type != SIFT_COLT_FLOAT4 && d->type != SIFT_COLT_FLOAT8 &&
		(d->type < SIFT_COLT_INT2 || d->type > SIFT_COLT_INT8))
		return false;
	return list_val_bins(store, val_leaf, bin_cut);
}

static bool
list_enum_leaf_ok(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int parent, int leaf)
{
	const SiftColDef *d = &store->schema->cols[leaf];

	return d->parent == parent && d->kind == SIFT_COLK_SCALAR && d->store == SIFT_COLS_STR &&
		!sift_f2_def_map_key(d) && sift_f2s_kept(store, cfg->spec, leaf);
}

bool
sift_f2s_lists_possible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg)
{
	double		cut[2];

	if (cfg->explicit_measures || store->spec.parent == NULL || cfg->shape.nmeas + 2 > SIFT_SCOPE_MEAS_CAP)
		return false;
	for (int v = 0; v < store->ncols; v++)
		if (list_val_ok(store, v, cut) && sift_f2s_kept(store, cfg->spec, v))
			return true;
	return false;
}

bool
sift_f2s_list_reads(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf)
{
	double		cut[2];

	if (store->spec.parent == NULL)
		return false;
	for (int v = 0; v < store->ncols; v++)
	{
		const int	parent = store->schema->cols[v].parent;

		if (!list_val_ok(store, v, cut) || !sift_f2s_kept(store, cfg->spec, v))
			continue;
		if (leaf == v || leaf == parent || list_enum_leaf_ok(store, cfg, parent, leaf))
			return true;
	}
	return false;
}

static void
bind_lists(SiftF2ScopeCfg *cfg, const SiftScopeListMeasures *lists)
{
	cfg->list_meas = lists;
	cfg->list_slot_mask = 0;
	for (int i = 0; i < lists->n; i++)
	{
		const SiftScopeListMeasure *m = &lists->entry[i];

		cfg->meas_leaf[m->avg_slot] = m->val_leaf;
		cfg->shape.float_meas |= UINT32_C(1) << m->avg_slot;
		cfg->list_slot_mask |= UINT32_C(1) << m->avg_slot;
		if (m->has_bins)
		{
			cfg->shape.bin_meas |= UINT32_C(1) << m->avg_slot;
			cfg->bin_cut[m->avg_slot][0] = m->bin_cut[0];
			cfg->bin_cut[m->avg_slot][1] = m->bin_cut[1];
		}
		cfg->shape.nmeas++;

		cfg->meas_leaf[m->cnt_slot] = m->val_leaf;
		cfg->list_slot_mask |= UINT32_C(1) << m->cnt_slot;
		cfg->shape.nmeas++;

		for (int e = 0; e < m->nenums; e++)
		{
			const uint16 slot = m->enums[e].slot;

			cfg->meas_leaf[slot] = m->enums[e].leaf;
			cfg->list_slot_mask |= UINT32_C(1) << slot;
			cfg->shape.nmeas++;
		}
	}
	cfg->dset_filter_meas = sift_dset_filter_pick(cfg->map_meas, lists);
	if (cfg->shape.ndsets > 0 && cfg->dset_filter_meas >= 0)
		cfg->shape.ndsets = 2;
}

bool
sift_f2s_bind_lists(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeListMeasures *lists)
{
	uint16		expect_slot = cfg->shape.nmeas;

	if (lists == NULL || lists->n == 0)
		return true;
	if (lists->n > SIFT_SCOPE_LIST_MAX)
		return false;
	for (int i = 0; i < lists->n; i++)
	{
		const SiftScopeListMeasure *m = &lists->entry[i];
		double		cut[2];

		if (m->val_leaf >= store->ncols || m->parent_leaf != store->schema->cols[m->val_leaf].parent ||
			!list_val_ok(store, m->val_leaf, cut) || !sift_f2s_kept(store, cfg->spec, m->val_leaf))
			return false;
		if (m->avg_slot != expect_slot || m->cnt_slot != expect_slot + 1 ||
			m->cnt_slot + m->nenums >= SIFT_SCOPE_MEAS_CAP || m->nenums > SIFT_SCOPE_LIST_ENUM_MAX)
			return false;
		for (int e = 0; e < m->nenums; e++)
			if (m->enums[e].leaf >= store->ncols || m->enums[e].slot != m->cnt_slot + 1 + e ||
				!list_enum_leaf_ok(store, cfg, m->parent_leaf, m->enums[e].leaf))
				return false;
		expect_slot = (uint16) (m->cnt_slot + 1 + m->nenums);
	}
	bind_lists(cfg, lists);
	return true;
}

bool
sift_f2s_lists_buckets_match(const SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftScopeMeta *meta)
{
	const SiftScopeListMeasures *lists = &meta->list_meas;
	int			slot = base->shape.nmeas + meta->map_meas.n;
	int			i = 0;

	if (store->spec.parent == NULL)
		return lists->n == 0;
	for (int v = 0; v < store->ncols && i < SIFT_SCOPE_LIST_MAX && slot + 2 <= SIFT_SCOPE_MEAS_CAP; v++)
	{
		const SiftScopeListMeasure *m = &lists->entry[i];
		double		cut[2];

		if (!list_val_ok(store, v, cut) || !sift_f2s_kept(store, base->spec, v))
			continue;
		if (i == lists->n || m->val_leaf != v || !m->has_bins || memcmp(cut, m->bin_cut, sizeof(cut)) != 0)
			return false;
		slot += 2 + m->nenums;
		i++;
	}
	return i == lists->n;
}

bool
sift_f2s_lists_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta)
{
	return sift_f2s_bind_lists(cfg, store, &meta->list_meas);
}

typedef struct EnumCand
{
	uint16		leaf;
	uint8		nvals;
	bool		bad;
	bool		exact;
	char		vals[SIFT_PAG_ENUM_SLOTS][SIFT_SCOPE_LIST_VAL_BYTES];
} EnumCand;

static int
enum_cand_cmp(const void *a, const void *b)
{
	const EnumCand *x = a;
	const EnumCand *y = b;

	if (x->nvals != y->nvals)
		return x->nvals < y->nvals ? -1 : 1;
	return x->leaf < y->leaf ? -1 : x->leaf > y->leaf ? 1 : 0;
}

static void
enum_cand_add(EnumCand *c, const char *s, uint32 len)
{
	int			pos;

	if (c->bad)
		return;
	if (len >= SIFT_SCOPE_LIST_VAL_BYTES || (len > 0 && (memchr(s, 0, len) != NULL ||
		pg_encoding_verifymbstr(PG_UTF8, s, (int) len) != (int) len)))
	{
		c->bad = true;
		return;
	}
	pos = c->nvals;
	for (int i = 0; i < c->nvals; i++)
	{
		const uint32 ilen = (uint32) strlen(c->vals[i]);
		const uint32 mlen = Min(ilen, len);
		int			cmp = mlen > 0 ? memcmp(c->vals[i], s, mlen) : 0;

		if (cmp == 0)
			cmp = (ilen > len) - (ilen < len);
		if (cmp == 0)
			return;
		if (cmp > 0)
		{
			pos = i;
			break;
		}
	}
	if (c->nvals >= SIFT_PAG_ENUM_SLOTS)
	{
		c->bad = true;
		return;
	}
	for (int j = c->nvals; j > pos; j--)
		memcpy(c->vals[j], c->vals[j - 1], SIFT_SCOPE_LIST_VAL_BYTES);
	if (len > 0)
		memcpy(c->vals[pos], s, len);
	c->vals[pos][len] = '\0';
	c->nvals++;
}

static void
pack_enum_cands(SiftF2ScopeCfg *cfg, SiftScopeListMeasure *m, EnumCand *cands, int ncands)
{
	qsort(cands, ncands, sizeof(*cands), enum_cand_cmp);
	for (int i = 0; i < ncands; i++)
	{
		const EnumCand *ec = &cands[i];

		if (ec->bad || ec->nvals == 0)
			continue;
		if (m->nenums + ec->nvals > SIFT_SCOPE_LIST_ENUM_MAX)
			continue;
		if (cfg->shape.nmeas + m->nenums + ec->nvals > SIFT_SCOPE_MEAS_CAP)
			continue;
		for (int k = 0; k < ec->nvals; k++)
		{
			SiftScopeListEnum *out = &m->enums[m->nenums];

			out->leaf = ec->leaf;
			out->slot = (uint16) (m->cnt_slot + 1 + m->nenums);
			memcpy(out->val, ec->vals[k], SIFT_SCOPE_LIST_VAL_BYTES);
			if (ec->exact)
				m->enum_complete_mask |= UINT32_C(1) << m->nenums;
			m->nenums++;
		}
	}
}

static SiftScopeListMeasure
list_measure_init(int parent, int val, const SiftF2ScopeCfg *cfg, const double cut[2])
{
	return (SiftScopeListMeasure) {
		.parent_leaf = (uint16) parent,
		.val_leaf = (uint16) val,
		.avg_slot = (uint16) cfg->shape.nmeas,
		.cnt_slot = (uint16) (cfg->shape.nmeas + 1),
		.has_bins = 1,
		.bin_cut = {cut[0], cut[1]}
	};
}

bool
sift_f2s_lists_from_p1(const SiftF2Store *store, const SiftBuildSharedCodecs *codecs, SiftF2ScopeCfg *cfg, SiftScopeListMeasures *lists)
{
	memset(lists, 0, sizeof(*lists));
	if (!sift_f2s_lists_possible(store, cfg))
		return true;
	if (codecs == NULL || codecs->scope_cols == NULL || codecs->ncols != store->ncols)
		return false;
	for (int v = 0; v < store->ncols && lists->n < SIFT_SCOPE_LIST_MAX; v++)
	{
		double		cut[2];
		int			parent;
		EnumCand	cands[16];
		int			ncands = 0;
		SiftScopeListMeasure m;

		if (!list_val_ok(store, v, cut) || !sift_f2s_kept(store, cfg->spec, v))
			continue;
		if (cfg->shape.nmeas + 2 > SIFT_SCOPE_MEAS_CAP)
			break;
		parent = store->schema->cols[v].parent;
		m = list_measure_init(parent, v, cfg, cut);
		cfg->shape.nmeas += 2;
		for (int e = 0; e < store->ncols && ncands < lengthof(cands); e++)
		{
			const SiftP1ScopeCol *kc;
			EnumCand   *ec;

			if (!list_enum_leaf_ok(store, cfg, parent, e))
				continue;
			kc = &codecs->scope_cols[e];
			if (kc->dict_overflow || kc->dict_n == 0 || kc->dict_n > SIFT_PAG_ENUM_SLOTS)
				continue;
			ec = &cands[ncands];
			memset(ec, 0, sizeof(*ec));
			ec->leaf = (uint16) e;
			ec->exact = !kc->has_exc && !codecs->scope_cols[parent].has_exc && !codecs->scope_cols[v].has_exc;
			for (uint32 code = 0; code < kc->dict_n && !ec->bad; code++)
				if (kc->dict_freq[code] > 0)
					enum_cand_add(ec, kc->dict_str[code], kc->dict_len[code]);
			if (!ec->bad && ec->nvals > 0)
				ncands++;
		}
		pack_enum_cands(cfg, &m, cands, ncands);
		cfg->shape.nmeas += m.nenums;
		lists->entry[lists->n++] = m;
	}
	cfg->shape.nmeas -= sift_scope_list_meas_slots(lists);
	bind_lists(cfg, lists);
	return true;
}

static int
phys_direct(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf)
{
	const int	phys = sift_f2s_slot_phys(p, s, leaf);

	return s->map == NULL || s->map->mode[leaf] == SIFT_CMAP_DIRECT ? phys : -1;
}

static void
collect_enum_granules(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftPart *part, int pphys, int ephys, EnumCand *ec)
{
	bool	   *want = palloc0(part->hdr.ncols);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift list enum scan");

	want[pphys] = want[ephys] = true;
	for (uint32 g = 0; g < s->ng && !ec->bad; g++)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		SiftGranuleDesc gd;
		char	   *rec = sift_part_read_granule_cols(p->rel, part, g, want, &gd);
		SiftGranuleView v = sift_granule_open_part(p->rel, part, rec, gd.data_len, &gd);
		int64	   *len = palloc(Max(gd.nrows, 1) * sizeof(int64));
		bool	   *ln = palloc(Max(gd.nrows, 1) * sizeof(bool));
		uint32		n = 0;

		sift_granule_ints(&v, pphys, len, ln);
		for (uint32 r = 0; r < gd.nrows; r++)
			n += ln[r] ? 0U : (uint32) len[r];
		if (n > 0)
		{
			SiftStrCell *cells = palloc(n * sizeof(*cells));

			sift_granule_strs(&v, ephys, cells);
			for (uint32 e = 0; e < n && !ec->bad; e++)
				if (!cells[e].isnull)
					enum_cand_add(ec, cells[e].p, cells[e].len);
		}
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	pfree(want);
}

void
sift_f2s_lists_infer(SiftF2ScopeParts *p, SiftF2ScopeCfg *cfg, SiftScopeListMeasures *lists)
{
	const SiftF2Store *store = p->store;

	memset(lists, 0, sizeof(*lists));
	if (!sift_f2s_lists_possible(store, cfg))
		return;
	for (int v = 0; v < store->ncols && lists->n < SIFT_SCOPE_LIST_MAX; v++)
	{
		double		cut[2];
		int			parent;
		EnumCand	cands[16];
		int			ncands = 0;
		SiftScopeListMeasure m = {0};

		if (!list_val_ok(store, v, cut) || !sift_f2s_kept(store, cfg->spec, v))
			continue;
		if (cfg->shape.nmeas + 2 > SIFT_SCOPE_MEAS_CAP)
			break;
		parent = store->schema->cols[v].parent;
		m = list_measure_init(parent, v, cfg, cut);

		for (int e = 0; e < store->ncols && ncands < lengthof(cands); e++)
		{
			EnumCand   *ec;

			if (!list_enum_leaf_ok(store, cfg, parent, e))
				continue;
			ec = &cands[ncands++];
			memset(ec, 0, sizeof(*ec));
			ec->leaf = (uint16) e;
			ec->exact = true;
		}
		for (int si = 0; si < p->n; si++)
		{
			SiftF2ScopeSlot *s = &p->s[si];
			SiftPart   *part = sift_f2s_slot_part(p, s);
			const int	pphys = phys_direct(p, s, parent);
			const int	vphys = phys_direct(p, s, v);
			const bool	pv_exact = pphys >= 0 && vphys >= 0 &&
				sift_f2s_slot_leaf_exact(p, s, pphys) && sift_f2s_slot_leaf_exact(p, s, vphys);

			for (int ci = 0; ci < ncands; ci++)
			{
				EnumCand   *ec = &cands[ci];
				int			ephys;
				const SiftPartDict *dict;

				if (ec->bad)
					continue;
				ephys = phys_direct(p, s, ec->leaf);
				if (pphys < 0 || ephys < 0)
				{
					ec->bad = true;
					continue;
				}
				if (!pv_exact || !sift_f2s_slot_leaf_exact(p, s, ephys))
					ec->exact = false;
				dict = sift_part_dict_load(p->rel, part, ephys, SIFT_DICT_KIND_STR);
				if (dict != NULL)
				{
					if (dict->n > SIFT_PAG_ENUM_SLOTS)
					{
						ec->bad = true;
						continue;
					}
					for (uint32 c = 0; c < dict->n && !ec->bad; c++)
						enum_cand_add(ec, dict->bytes + dict->off[c], dict->off[c + 1] - dict->off[c]);
				}
				else
					collect_enum_granules(p, s, part, pphys, ephys, ec);
			}
		}
		cfg->shape.nmeas += 2;
		pack_enum_cands(cfg, &m, cands, ncands);
		cfg->shape.nmeas += m.nenums;
		lists->entry[lists->n++] = m;
	}
	cfg->shape.nmeas -= sift_scope_list_meas_slots(lists);
	bind_lists(cfg, lists);
}

static uint32
list_entry_mask(const SiftScopeListMeasure *m)
{
	uint32		em = (UINT32_C(1) << m->avg_slot) | (UINT32_C(1) << m->cnt_slot);

	for (int e = 0; e < m->nenums; e++)
		em |= UINT32_C(1) << m->enums[e].slot;
	return em;
}

void
sift_f2s_lists_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 list_mask, bool *want)
{
	const SiftScopeListMeasures *lists = p->sc->list_meas;

	for (int i = 0; lists != NULL && i < lists->n; i++)
	{
		const SiftScopeListMeasure *m = &lists->entry[i];
		int			pphys, vphys;

		if ((list_mask & list_entry_mask(m)) == 0)
			continue;
		pphys = phys_direct(p, s, m->parent_leaf);
		vphys = phys_direct(p, s, m->val_leaf);
		if (pphys < 0 || vphys < 0)
			continue;
		want[pphys] = want[vphys] = true;
		for (int e = 0; e < m->nenums; e++)
		{
			const int	ephys = phys_direct(p, s, m->enums[e].leaf);

			if (((list_mask >> m->enums[e].slot) & 1) && ephys >= 0)
				want[ephys] = true;
		}
	}
}

typedef struct EnumLeafDec
{
	uint16		leaf;
	int			phys;
	bool		is_code;
	uint32	   *code;
	bool	   *cnull;
	SiftStrCell *cells;
	const uint8 *tags;
	int32		target_code[SIFT_SCOPE_LIST_ENUM_MAX];
} EnumLeafDec;

static int32
find_sorted_code(uint32 n, const uint32 *off, const char *bytes, const char *val)
{
	const uint32 len = (uint32) strlen(val);
	uint32		lo = 0, hi = n;

	while (lo < hi)
	{
		const uint32 mid = (lo + hi) / 2;
		const uint32 size = off[mid + 1] - off[mid];
		int			cmp = memcmp(bytes + off[mid], val, Min(size, len));

		if (cmp == 0)
			cmp = (size > len) - (size < len);
		if (cmp == 0)
			return (int32) mid;
		if (cmp < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return -1;
}

static const uint8 *
read_chunk_tags(const SiftGranuleView *v, int phys, uint32 n)
{
	if ((v->hdr->chunks[phys + 1].flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0)
		return NULL;
	{
		uint8	   *tags = palloc0(Max(n, 1));

		sift_granule_tags(v, phys, tags);
		return tags;
	}
}

static bool
kahan_list_add(double *sum, double *comp, double dv)
{
	double		t;

	if (!isfinite(dv))
		return false;
	t = *sum + dv;
	*comp += fabs(*sum) >= fabs(dv) ? (*sum - t) + dv : (dv - t) + *sum;
	*sum = t;
	return isfinite(*sum) && isfinite(*comp);
}

static uint8 *
init_list_slot(SiftScopeRows *r, uint16 slot)
{
	uint8	   *nl;

	r->meas[slot] = palloc0(Max(r->n, 1) * sizeof(int64));
	nl = palloc(Max(r->n, 1));
	memset(nl, 1, r->n);
	r->meas_null[slot] = nl;
	return nl;
}

static void
mark_list_aside(const SiftScopeListMeasure *m, uint32 list_mask, bool want_avg, bool want_cnt,
				uint8 *avg_nl, uint8 *cnt_nl, uint8 *enum_nl[SIFT_SCOPE_LIST_ENUM_MAX], uint32 off, uint32 n)
{
	if (want_avg)
		memset(avg_nl + off, SIFT_MEAS_ASIDE, n);
	if (want_cnt)
		memset(cnt_nl + off, SIFT_MEAS_ASIDE, n);
	for (int j = 0; j < m->nenums; j++)
		if ((list_mask >> m->enums[j].slot) & 1)
			memset(enum_nl[j] + off, SIFT_MEAS_ASIDE, n);
}

static void
decode_one_list(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v,
				const uint16 *at, uint32 list_mask, const SiftScopeListMeasure *m, SiftScopeRows *r)
{
	const int	pphys = phys_direct(p, s, m->parent_leaf);
	const int	vphys = phys_direct(p, s, m->val_leaf);
	const SiftColStore vstore = p->store->schema->cols[m->val_leaf].store;
	const bool	is_float = (vstore == SIFT_COLS_F4 || vstore == SIFT_COLS_F8);
	const bool	want_avg = ((list_mask >> m->avg_slot) & 1) != 0;
	const bool	want_cnt = ((list_mask >> m->cnt_slot) & 1) != 0;
	const uint32 nr = v->hdr->nrows;
	int64	   *len;
	bool	   *len_null;
	uint32	   *eoff;
	uint32		n;
	const uint8 *ptags;
	const uint8 *vtags = NULL;
	double	   *fvals = NULL;
	int64	   *ivals = NULL;
	bool	   *vnull = NULL;
	EnumLeafDec el[SIFT_SCOPE_LIST_ENUM_MAX];
	int			nel = 0;
	int			el_of_enum[SIFT_SCOPE_LIST_ENUM_MAX];
	uint8	   *avg_nl = want_avg ? init_list_slot(r, m->avg_slot) : NULL;
	uint8	   *cnt_nl = want_cnt ? init_list_slot(r, m->cnt_slot) : NULL;
	uint8	   *enum_nl[SIFT_SCOPE_LIST_ENUM_MAX] = {0};

	for (int e = 0; e < m->nenums; e++)
	{
		el_of_enum[e] = -1;
		if ((list_mask >> m->enums[e].slot) & 1)
			enum_nl[e] = init_list_slot(r, m->enums[e].slot);
	}
	if (pphys < 0 || vphys < 0)
	{
		mark_list_aside(m, list_mask, want_avg, want_cnt, avg_nl, cnt_nl, enum_nl, 0, r->n);
		return;
	}

	len = palloc(Max(nr, 1) * sizeof(int64));
	len_null = palloc(Max(nr, 1) * sizeof(bool));
	sift_granule_ints(v, pphys, len, len_null);
	ptags = read_chunk_tags(v, pphys, nr);

	eoff = palloc((nr + 1) * sizeof(uint32));
	eoff[0] = 0;
	for (uint32 row = 0; row < nr; row++)
		eoff[row + 1] = eoff[row] + (len_null[row] ? 0U : (uint32) len[row]);
	n = eoff[nr];

	if (n > 0)
	{
		vnull = palloc(n * sizeof(bool));
		if (is_float)
		{
			fvals = palloc(n * sizeof(double));
			sift_granule_f8(v, vphys, fvals, vnull);
		}
		else
		{
			ivals = palloc(n * sizeof(int64));
			sift_granule_ints(v, vphys, ivals, vnull);
		}
		vtags = read_chunk_tags(v, vphys, n);

		for (int e = 0; e < m->nenums; e++)
		{
			int		found = -1;
			int		ephys;

			if (!((list_mask >> m->enums[e].slot) & 1))
				continue;
			for (int k = 0; k < nel; k++)
				if (el[k].leaf == m->enums[e].leaf)
				{
					found = k;
					break;
				}
			if (found < 0)
			{
				EnumLeafDec *d;
				SiftGranuleDict gd;

				ephys = phys_direct(p, s, m->enums[e].leaf);
				found = nel++;
				d = &el[found];
				memset(d, 0, sizeof(*d));
				d->leaf = m->enums[e].leaf;
				d->phys = ephys;
				for (int j = 0; j < SIFT_SCOPE_LIST_ENUM_MAX; j++)
					d->target_code[j] = -2;
				if (ephys >= 0)
				{
					d->tags = read_chunk_tags(v, ephys, n);
					d->code = palloc(n * sizeof(uint32));
					d->cnull = palloc(n * sizeof(bool));
					if (sift_granule_str_codes(v, ephys, d->code, d->cnull, &gd))
					{
						const SiftPartDict *pd = gd.part ? sift_part_dict_load(p->rel, sift_f2s_slot_part(p, s), ephys, SIFT_DICT_KIND_STR) : NULL;

						d->is_code = true;
						for (int j = e; j < m->nenums; j++)
							if (m->enums[j].leaf == d->leaf)
								d->target_code[j] = !gd.part ? find_sorted_code(gd.n, gd.off, gd.bytes, m->enums[j].val) :
									pd != NULL ? find_sorted_code(pd->n, pd->off, pd->bytes, m->enums[j].val) : -1;
					}
					else
					{
						d->is_code = false;
						d->cells = palloc(n * sizeof(*d->cells));
						sift_granule_strs(v, ephys, d->cells);
					}
				}
			}
			el_of_enum[e] = found;
		}
	}

	for (uint32 i = 0; i < r->n; i++)
	{
		const uint32 row = at == NULL ? i : at[i];
		bool		aside = (ptags != NULL && ptags[row] != 0);
		uint64		cnt = 0;
		double		sum = 0.0, comp = 0.0;
		uint64		ecnt[SIFT_SCOPE_LIST_ENUM_MAX] = {0};

		for (uint32 e = eoff[row]; !aside && e < eoff[row + 1]; e++)
		{
			if (vtags != NULL && !sift_f2_path_tag_exact(vtags[e]))
			{
				aside = true;
				break;
			}
			for (int k = 0; k < nel; k++)
			{
				if (el[k].phys < 0 || (el[k].tags != NULL && !sift_f2_path_tag_exact(el[k].tags[e])))
				{
					aside = true;
					break;
				}
			}
			if (aside)
				break;
			if (vnull[e])
				continue;
			if (!kahan_list_add(&sum, &comp, is_float ? fvals[e] : (double) ivals[e]))
			{
				aside = true;
				break;
			}
			cnt++;
			for (int j = 0; j < m->nenums; j++)
			{
				const int	k = el_of_enum[j];
				const EnumLeafDec *d;

				if (k < 0)
					continue;
				d = &el[k];
				if (d->is_code)
				{
					if (!d->cnull[e] && d->target_code[j] >= 0 && d->code[e] == (uint32) d->target_code[j])
						ecnt[j]++;
				}
				else
				{
					const uint32 len_j = (uint32) strlen(m->enums[j].val);

					if (!d->cells[e].isnull && d->cells[e].len == len_j &&
						(len_j == 0 || memcmp(d->cells[e].p, m->enums[j].val, len_j) == 0))
						ecnt[j]++;
				}
			}
		}
		if (aside)
			mark_list_aside(m, list_mask, want_avg, want_cnt, avg_nl, cnt_nl, enum_nl, i, 1);
		else if (cnt > 0)
		{
			const double avg = sum / (double) cnt + comp / (double) cnt;

			if (!isfinite(avg))
				mark_list_aside(m, list_mask, want_avg, want_cnt, avg_nl, cnt_nl, enum_nl, i, 1);
			else
			{
				if (want_avg)
				{
					memcpy(&((int64 *) r->meas[m->avg_slot])[i], &avg, sizeof(avg));
					avg_nl[i] = 0;
				}
				if (want_cnt)
				{
					((int64 *) r->meas[m->cnt_slot])[i] = (int64) cnt;
					cnt_nl[i] = 0;
				}
				for (int j = 0; j < m->nenums; j++)
					if ((list_mask >> m->enums[j].slot) & 1)
					{
						((int64 *) r->meas[m->enums[j].slot])[i] = (int64) ecnt[j];
						enum_nl[j][i] = 0;
					}
			}
		}
	}
}

void
sift_f2s_lists_decode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, uint32 list_mask, SiftScopeRows *r)
{
	const SiftScopeListMeasures *lists = p->sc->list_meas;

	for (int i = 0; lists != NULL && i < lists->n; i++)
		if (list_mask & list_entry_mask(&lists->entry[i]))
			decode_one_list(p, s, v, at, list_mask, &lists->entry[i], r);
}

bool
sift_f2s_leaf_path_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf)
{
	const int	phys = phys_direct(p, s, leaf);
	uint32		nexc;
	const SiftVariantExcSummary *exc;

	if (phys < 0)
		return false;
	if (sift_f2s_slot_leaf_exact(p, s, phys))
		return true;
	exc = sift_f2s_slot_exc(p, s, &nexc);
	for (uint32 e = 0; e < nexc; e++)
		if (exc[e].col == phys &&
			!sift_f2_path_granule_exact(p->rel, sift_f2s_slot_part(p, s), sift_f2s_slot_gdir(p, s), &exc[e]))
			return false;
	return true;
}

bool
sift_f2s_list_part_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 list_mask)
{
	const SiftScopeListMeasures *lists = p->sc->list_meas;

	for (int i = 0; lists != NULL && i < lists->n; i++)
	{
		const SiftScopeListMeasure *m = &lists->entry[i];
		int			pphys;

		if ((list_mask & list_entry_mask(m)) == 0)
			continue;
		pphys = phys_direct(p, s, m->parent_leaf);
		if (pphys < 0 || !sift_f2s_slot_leaf_exact(p, s, pphys) || !sift_f2s_leaf_path_exact(p, s, m->val_leaf))
			return false;
		for (int j = 0; j < m->nenums; j++)
			if (((list_mask >> m->enums[j].slot) & 1) && !sift_f2s_leaf_path_exact(p, s, m->enums[j].leaf))
				return false;
	}
	return true;
}

static bool
slab_tag_exact(uint8 tag)
{
	return tag == 0 || tag == SIFT_COLTAG_JNULL;
}

static bool
list_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, const SiftScopeListMeasure *m,
				uint32 want, const SiftScopeSpan *span)
{
	const int	parent = m->parent_leaf;
	const int	val = m->val_leaf;
	const int	tl = p->sc->time_leaf;
	const SiftColStore vstore = p->store->schema->cols[val].store;
	const bool	is_float = (vstore == SIFT_COLS_F4 || vstore == SIFT_COLS_F8);

	if (!sift_rowbuf_is_group(rb, parent))
		return false;
	for (int r = 0; r < rb->n; r++)
	{
		if (!span->all && tl >= 0 && (rb->isnull[tl][r] ||
			!sift_scope_span_has(span, sift_scope_scale_time(rb->i[tl][r], p->sc->time_unit), false)))
			continue;
		if (rb->tag != NULL && rb->tag[parent] != NULL && rb->tag[parent][r] != 0)
			return false;
		for (uint32 e = rb->estart[parent][r]; e < rb->estart[parent][r + 1]; e++)
		{
			if (rb->tag != NULL && rb->tag[val] != NULL && !slab_tag_exact(rb->tag[val][e]))
				return false;
			if (!rb->isnull[val][e] && is_float && !isfinite(rb->f[val][e]))
				return false;
			for (int j = 0; j < m->nenums; j++)
				if (((want >> m->enums[j].slot) & 1) && rb->tag != NULL &&
					rb->tag[m->enums[j].leaf] != NULL && !slab_tag_exact(rb->tag[m->enums[j].leaf][e]))
					return false;
		}
	}
	return true;
}

uint32
sift_f2s_lists_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, uint32 want, const SiftScopeSpan *span)
{
	const SiftScopeListMeasures *lists = p->sc->list_meas;
	uint32		exact = want;

	for (int i = 0; want != 0 && lists != NULL && i < lists->n; i++)
	{
		const uint32 em = list_entry_mask(&lists->entry[i]);

		if ((want & em) != 0 && !list_slab_exact(p, rb, &lists->entry[i], want, span))
			exact &= ~em;
	}
	return exact;
}

void
sift_f2s_list_slab(const SiftF2ScopeParts *p, const SiftRowBuf *rb, int row, int m, int64 *value, uint8 *isnull)
{
	const SiftScopeListMeasures *lists = p->sc->list_meas;
	const SiftScopeListMeasure *lm = NULL;
	int			enum_idx = -1;
	uint32		cnt = 0, ecnt = 0;
	double		sum = 0.0, comp = 0.0;
	bool		is_float = false;

	*value = 0;
	*isnull = 1;
	for (int i = 0; lists != NULL && i < lists->n && lm == NULL; i++)
	{
		const SiftScopeListMeasure *cand = &lists->entry[i];

		if (cand->avg_slot == m || cand->cnt_slot == m)
			lm = cand;
		else
			for (int j = 0; j < cand->nenums; j++)
				if (cand->enums[j].slot == m)
				{
					lm = cand;
					enum_idx = j;
					break;
				}
	}
	if (lm == NULL)
		return;
	if (!sift_rowbuf_is_group(rb, lm->parent_leaf) ||
		(rb->tag != NULL && rb->tag[lm->parent_leaf] != NULL && rb->tag[lm->parent_leaf][row] != 0))
	{
		*isnull = SIFT_MEAS_ASIDE;
		return;
	}
	{
		const SiftColStore vstore = p->store->schema->cols[lm->val_leaf].store;

		is_float = (vstore == SIFT_COLS_F4 || vstore == SIFT_COLS_F8);
	}
	for (uint32 e = rb->estart[lm->parent_leaf][row]; e < rb->estart[lm->parent_leaf][row + 1]; e++)
	{
		if ((rb->tag != NULL && rb->tag[lm->val_leaf] != NULL && !slab_tag_exact(rb->tag[lm->val_leaf][e])) ||
			(enum_idx >= 0 && rb->tag != NULL && rb->tag[lm->enums[enum_idx].leaf] != NULL &&
			 !slab_tag_exact(rb->tag[lm->enums[enum_idx].leaf][e])))
		{
			*isnull = SIFT_MEAS_ASIDE;
			return;
		}
		if (rb->isnull[lm->val_leaf][e])
			continue;
		if (!kahan_list_add(&sum, &comp, is_float ? rb->f[lm->val_leaf][e] : (double) rb->i[lm->val_leaf][e]))
		{
			*isnull = SIFT_MEAS_ASIDE;
			return;
		}
		cnt++;
		if (enum_idx >= 0)
		{
			const SiftScopeListEnum *en = &lm->enums[enum_idx];
			const uint32 len = (uint32) strlen(en->val);

			if (!rb->isnull[en->leaf][e] && rb->slen[en->leaf][e] == len &&
				(len == 0 || memcmp(rb->s[en->leaf][e], en->val, len) == 0))
				ecnt++;
		}
	}
	if (cnt == 0)
		return;
	if ((uint16) m == lm->avg_slot)
	{
		const double avg = sum / (double) cnt + comp / (double) cnt;

		if (!isfinite(avg))
		{
			*isnull = SIFT_MEAS_ASIDE;
			return;
		}
		memcpy(value, &avg, sizeof(avg));
	}
	else if ((uint16) m == lm->cnt_slot)
		*value = (int64) cnt;
	else
		*value = (int64) ecnt;
	*isnull = 0;
}
