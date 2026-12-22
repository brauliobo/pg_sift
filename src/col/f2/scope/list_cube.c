/*
 * col/f2/scope/list_cube.c - detect shredded array groups in base sift_col
 * schema and build Format 2.5 SEC_SCOPE_LIST_CUBE during scope index builds.
 */
/* check-memory: allow-allocs bounded to rows and elements of one granule */
#include "postgres.h"

#include "miscadmin.h"

#include "col/f2/cube/list_cube.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/list_cube.h"
#include "col/f2/store/jsonb_path.h"
#include "core/memtrack.h"

static bool
group_has_map_key(const SiftF2Store *store, int parent)
{
	for (int k = 0; k < store->ncols; k++)
		if (store->schema->cols[k].parent == parent && sift_f2_def_map_key(&store->schema->cols[k]))
			return true;
	return false;
}

static bool
is_num_leaf(const SiftColDef *d)
{
	return d->kind == SIFT_COLK_SCALAR && !(d->flags & SIFT_COLD_LOSSY) &&
		(d->type == SIFT_COLT_FLOAT4 || d->type == SIFT_COLT_FLOAT8 ||
		 (d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8));
}

static bool
is_str_leaf(const SiftColDef *d)
{
	return d->kind == SIFT_COLK_SCALAR && !(d->flags & SIFT_COLD_LOSSY) &&
		d->store == SIFT_COLS_STR && !sift_f2_def_map_key(d);
}

uint16
sift_f2s_list_cube_detect(const SiftF2Store *store, const SiftF2ScopeCfg *cfg,
						  SiftScopeListCubeGroup *groups)
{
	uint16		ng = 0;

	if (store == NULL || store->schema == NULL || cfg == NULL || cfg->time_leaf < 0 ||
		cfg->mem != NULL)
		return 0;
	if (store->schema->cols[cfg->member_leaf].store != SIFT_COLS_INT)
		return 0;
	for (int p = 0; p < store->ncols && ng < SIFT_SLC_MAX_GROUPS; p++)
	{
		const SiftColDef *pd = &store->schema->cols[p];
		SiftScopeListCubeGroup g;

		if (pd->kind != SIFT_COLK_GROUP || pd->parent >= 0 ||
			!sift_f2s_kept(store, cfg->spec, p) || group_has_map_key(store, p))
			continue;
		memset(&g, 0, sizeof(g));
		g.parent_leaf = (uint16) p;
		g.complete = 1;
		for (int c = 0; c < store->ncols; c++)
		{
			const SiftColDef *cd = &store->schema->cols[c];

			if (cd->parent != p || !sift_f2s_kept(store, cfg->spec, c))
				continue;
			if (is_str_leaf(cd) && g.nstr < SIFT_SLC_MAX_STR)
				g.str_leaf[g.nstr++] = (uint16) c;
			else if (is_num_leaf(cd) && g.nval < SIFT_SLC_MAX_VAL)
			{
				g.val_is_float[g.nval] = (cd->store == SIFT_COLS_F4 || cd->store == SIFT_COLS_F8) ? 1 : 0;
				g.val_leaf[g.nval++] = (uint16) c;
			}
		}
		if (g.nstr > 0 && ng < SIFT_SLC_MAX_GROUPS)
			groups[ng++] = g;
	}
	return ng;
}

static uint8 *
read_tags_opt(const SiftGranuleView *v, int phys, uint32 n)
{
	uint8	   *tags;

	if ((v->hdr->chunks[phys + 1].flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0)
		return NULL;
	tags = palloc0(Max(n, 1));
	sift_granule_tags(v, phys, tags);
	return tags;
}

static bool
tags_all_exact(const uint8 *tags, uint32 n)
{
	if (tags == NULL)
		return true;
	for (uint32 i = 0; i < n; i++)
		if (!sift_f2_path_tag_exact(tags[i]))
			return false;
	return true;
}

static void
scan_granule_group(SiftScopeListCubeBuilder *lcb, uint8 gi, const SiftScopeListCubeGroup *g,
				   SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v,
				   uint32 nr, const int64 *members, const bool *mnull,
				   const int64 *times, const bool *tnull, const uint8 *excluded,
				   uint32 key_shard_id, uint32 key_shard_n)
{
	const int	pphys = sift_f2s_slot_phys(p, s, g->parent_leaf);
	int			sphys[SIFT_SLC_MAX_STR];
	int			vphys[SIFT_SLC_MAX_VAL];
	int64	   *len;
	bool	   *len_null;
	uint32	   *eoff;
	uint32		ne;
	uint8	   *ptags;
	SiftStrCell *scells[SIFT_SLC_MAX_STR] = {0};
	uint8	   *stags[SIFT_SLC_MAX_STR] = {0};
	double	   *vfvals[SIFT_SLC_MAX_VAL] = {0};
	int64	   *vivals[SIFT_SLC_MAX_VAL] = {0};
	bool	   *vnull[SIFT_SLC_MAX_VAL] = {0};
	uint8	   *vtags[SIFT_SLC_MAX_VAL] = {0};

	if (pphys < 0)
	{
		sift_slc_builder_invalidate(lcb, gi);
		return;
	}
	for (int j = 0; j < g->nstr; j++)
	{
		sphys[j] = sift_f2s_slot_phys(p, s, g->str_leaf[j]);
		if (sphys[j] < 0)
		{
			sift_slc_builder_invalidate(lcb, gi);
			return;
		}
	}
	for (int j = 0; j < g->nval; j++)
	{
		vphys[j] = sift_f2s_slot_phys(p, s, g->val_leaf[j]);
		if (vphys[j] < 0)
		{
			sift_slc_builder_invalidate(lcb, gi);
			return;
		}
	}

	len = palloc(Max(nr, 1) * sizeof(int64));
	len_null = palloc(Max(nr, 1) * sizeof(bool));
	sift_granule_ints(v, pphys, len, len_null);
	ptags = read_tags_opt(v, pphys, nr);
	if (!tags_all_exact(ptags, nr))
	{
		sift_slc_builder_invalidate(lcb, gi);
		return;
	}

	eoff = palloc((nr + 1) * sizeof(uint32));
	eoff[0] = 0;
	for (uint32 row = 0; row < nr; row++)
		eoff[row + 1] = eoff[row] + (len_null[row] ? 0U : (uint32) len[row]);
	ne = eoff[nr];
	if (ne == 0)
		return;

	for (int j = 0; j < g->nstr; j++)
	{
		scells[j] = palloc(ne * sizeof(SiftStrCell));
		sift_granule_strs(v, sphys[j], scells[j]);
		stags[j] = read_tags_opt(v, sphys[j], ne);
		if (!tags_all_exact(stags[j], ne))
		{
			sift_slc_builder_invalidate(lcb, gi);
			return;
		}
	}
	for (int j = 0; j < g->nval; j++)
	{
		vnull[j] = palloc(ne * sizeof(bool));
		if (g->val_is_float[j])
		{
			vfvals[j] = palloc(ne * sizeof(double));
			sift_granule_f8(v, vphys[j], vfvals[j], vnull[j]);
		}
		else
		{
			vivals[j] = palloc(ne * sizeof(int64));
			sift_granule_ints(v, vphys[j], vivals[j], vnull[j]);
		}
		vtags[j] = read_tags_opt(v, vphys[j], ne);
		if (!tags_all_exact(vtags[j], ne))
		{
			sift_slc_builder_invalidate(lcb, gi);
			return;
		}
	}

	for (uint32 row = 0; row < nr; row++)
	{
		uint32		e0 = eoff[row];
		uint32		e1 = eoff[row + 1];
		int32		month;
		SiftScopeOwners it;
		uint32		ord;

		if (e0 == e1 || mnull[row] || tnull[row] || (excluded != NULL && excluded[row]))
			continue;
		month = sift_scope_month_of(sift_scope_scale_time(times[row], p->sc->time_unit));
		it = sift_spm_owners(p->pm, members[row]);
		while (sift_spm_next(&it, &ord))
		{
			int64		sk;

			if (key_shard_n > 1 && (ord % key_shard_n) != key_shard_id)
				continue;
			sk = sift_spm_key_of(p->pm, ord);
			for (uint32 e = e0; e < e1; e++)
			{
				const char *sptr[SIFT_SLC_MAX_STR] = {0};
				uint32		slen[SIFT_SLC_MAX_STR] = {0};
				bool		snull[SIFT_SLC_MAX_STR] = {0};
				double		vv[SIFT_SLC_MAX_VAL] = {0};
				bool		vn[SIFT_SLC_MAX_VAL] = {0};

				for (int j = 0; j < g->nstr; j++)
				{
					snull[j] = scells[j][e].isnull;
					if (!snull[j])
					{
						sptr[j] = scells[j][e].p;
						slen[j] = scells[j][e].len;
					}
				}
				for (int j = 0; j < g->nval; j++)
				{
					vn[j] = vnull[j][e];
					if (!vn[j])
						vv[j] = g->val_is_float[j] ? vfvals[j][e] : (double) vivals[j][e];
				}
				sift_slc_builder_add(lcb, gi, sk, month, sptr, slen, snull, vv, vn);
			}
		}
	}
}

static bool
sift_f2s_list_cube_build(SiftScopeCursor *scan, int excl_leaf,
						 uint32 first, uint32 end,
						 uint32 key_shard_id, uint32 key_shard_n,
						 StringInfo out)
{
	SiftScopeListCubeGroup groups[SIFT_SLC_MAX_GROUPS];
	uint16		ng;
	SiftScopeListCubeBuilder *lcb;
	MemoryContext gcx;
	uint32		i;
	bool		ok;

	if (scan == NULL || scan->pm == NULL || first >= end)
		return false;
	ng = sift_f2s_list_cube_detect(scan->store, scan->cfg, groups);
	if (ng == 0)
		return false;

	lcb = sift_slc_builder_new(groups, ng);
	gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope list cube granule");
	sift_f2s_cursor_begin_pass(scan);
	i = first == 0 ? 0 : sift_f2s_cursor_find(scan, first);

	for (uint32 g = first; g < end; i++)
	{
		SiftF2ScopeParts *p = sift_f2s_cursor_part(scan, i);
		SiftF2ScopeSlot *s = p->s;
		const uint32 limit = Min(end, s->base + s->ng);
		const SiftPart *part = sift_f2s_slot_part(p, s);
		const int	mphys = sift_f2s_slot_phys(p, s, scan->cfg->member_leaf);
		const int	tphys = sift_f2s_slot_phys(p, s, scan->cfg->time_leaf);
		const int	ephys = excl_leaf >= 0 ? sift_f2s_slot_phys(p, s, excl_leaf) : -1;

		p->excl_leaf = excl_leaf;
		s->end = limit - s->base;
		if (mphys < 0 || tphys < 0)
		{
			g = limit;
			continue;
		}
		for (uint32 gi = g - s->base; gi < limit - s->base; gi++)
		{
			MemoryContext old = MemoryContextSwitchTo(gcx);
			bool	   *want = palloc0(part->hdr.ncols);
			SiftF2sGranView gv;
			uint32		nr;
			int64	   *members;
			bool	   *mnull;
			int64	   *times;
			bool	   *tnull;
			SiftScopeRows rows = {0};

			CHECK_FOR_INTERRUPTS();
			want[mphys] = true;
			want[tphys] = true;
			if (ephys >= 0)
				want[ephys] = true;
			if (p->predicate != NULL)
				sift_f2s_predicate_want(p, s, want);
			for (uint16 k = 0; k < ng; k++)
			{
				int			pp = sift_f2s_slot_phys(p, s, groups[k].parent_leaf);

				if (pp >= 0)
					want[pp] = true;
				for (int j = 0; j < groups[k].nstr; j++)
				{
					int			sp = sift_f2s_slot_phys(p, s, groups[k].str_leaf[j]);

					if (sp >= 0)
						want[sp] = true;
				}
				for (int j = 0; j < groups[k].nval; j++)
				{
					int			vp = sift_f2s_slot_phys(p, s, groups[k].val_leaf[j]);

					if (vp >= 0)
						want[vp] = true;
				}
			}

			sift_f2s_view_open(&gv, p, s, gi, want, false, false, mphys, ephys);
			sift_f2s_view_project_all(&gv);
			nr = gv.gd.nrows;
			if (nr > 0)
			{
				members = palloc(nr * sizeof(int64));
				mnull = palloc(nr * sizeof(bool));
				times = palloc(nr * sizeof(int64));
				tnull = palloc(nr * sizeof(bool));
				sift_granule_ints(&gv.v, mphys, members, mnull);
				sift_granule_ints(&gv.v, tphys, times, tnull);

				rows.n = nr;
				if (ephys >= 0)
				{
					int64	   *ev = palloc(nr * sizeof(int64));
					bool	   *enl = palloc(nr * sizeof(bool));
					uint8	   *ex = palloc(nr);

					sift_granule_ints(&gv.v, ephys, ev, enl);
					for (uint32 r = 0; r < nr; r++)
						ex[r] = !enl[r];
					rows.excluded = ex;
				}
				sift_f2s_exclude_absorbed(p, s, gi, NULL, nr, &rows);
				if (p->predicate == NULL || sift_f2s_predicate_filter(p, s, &gv.v, NULL, &rows))
				{
					for (uint16 k = 0; k < ng; k++)
						scan_granule_group(lcb, (uint8) k, &groups[k], p, s, &gv.v, nr,
										   members, mnull, times, tnull, rows.excluded,
										   key_shard_id, key_shard_n);
				}
			}
			MemoryContextSwitchTo(old);
			MemoryContextReset(gcx);
		}
		g = limit;
	}

	sift_f2s_cursor_close(scan);
	MemoryContextDelete(gcx);
	ok = sift_slc_builder_finish(lcb, out);
	sift_slc_builder_free(lcb);
	return ok;
}

void
sift_f2s_list_cube_attach(SiftScopeCursor *scan, SiftScopeBuild *b, bool legacy_f2,
						  int excl_leaf, uint32 first, uint32 end,
						  uint32 key_shard_id, uint32 key_shard_n, StringInfo buf)
{
	if (legacy_f2)
		return;
	initStringInfo(buf);
	if (sift_f2s_list_cube_build(scan, excl_leaf, first, end, key_shard_id, key_shard_n, buf))
		sift_scope_build_set_list_cube(b, buf->data, (uint64) buf->len);
}

bool
sift_f2_scope_list_cube_clean(const SiftF2Scope *sc)
{
	const SiftF2ScopeParts *p;

	if (sc == NULL || sc->meta.list_cube.len == 0 || sc->nchanged > 0)
		return false;
	p = sc->source.arg;
	if (p == NULL)
		return false;
	if (p->added != NULL || p->any_dirty || p->has_replacements || p->nkey_edits > 0)
		return false;
	if (p->meta_dual_excl && !p->meta_excl_covered)
		return false;
	return true;
}

void
sift_f2s_list_cube_layout(const SiftScopeMeta *meta, SiftF2ScopeLayout *out)
{
	SiftScopeListCubeHdr lch;
	SiftScopeListCubeGroup lcg[SIFT_SLC_MAX_GROUPS];

	out->nlist_cubes = 0;
	if ((meta->hdr.flags & SIFT_SMETA_LIST_CUBE) == 0 || meta->list_cube.len == 0)
		return;
	if (!sift_slc_read_header(&meta->list_cube, &lch, lcg))
		return;
	out->nlist_cubes = (uint8) Min(lch.ngroups, (uint16) SIFT_SCOPE_LAYOUT_LIST_CUBES);
	for (uint8 g = 0; g < out->nlist_cubes; g++)
	{
		out->list_cubes[g].parent_leaf = lcg[g].parent_leaf;
		out->list_cubes[g].nstr = lcg[g].nstr;
		out->list_cubes[g].nval = lcg[g].nval;
		out->list_cubes[g].complete = lcg[g].complete;
		memcpy(out->list_cubes[g].str_leaf, lcg[g].str_leaf, sizeof(lcg[g].str_leaf));
		memcpy(out->list_cubes[g].val_leaf, lcg[g].val_leaf, sizeof(lcg[g].val_leaf));
		memcpy(out->list_cubes[g].val_is_float, lcg[g].val_is_float, sizeof(lcg[g].val_is_float));
	}
}
