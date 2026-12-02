/*
 * col/f2/cube/dayblock_emit.c - section writers and readers for SEC_SCOPE_L2_YEAR,
 * SEC_SCOPE_DAYBLOCKS, and SEC_SCOPE_EXCL. Untouched keys copy raw bytes verbatim.
 * Portable (core/host.h only).
 */
/* check-memory: allow-allocs section arrays follow keys and active months of one summary */
#include "core/host.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

static bool
read_sec_footer(const SiftScopeSection *s, uint32 *count, uint64 *pool, uint64 rec_size, uint64 *recs_off)
{
	uint32		f[2];

	if (s->len < 16)
		return false;
	sift_scope_bytes_read(s, s->len - 16, 8, f);
	sift_scope_bytes_read(s, s->len - 8, 8, pool);
	*count = f[0];
	if ((uint64) f[0] * rec_size + 16 > s->len || *pool > s->len)
		return false;
	*recs_off = s->len - 16 - (uint64) f[0] * rec_size;
	return *recs_off >= *pool;
}

static void
copy_year_from_meta(const SiftScopeMeta *m, uint32 old_ord, uint32 new_ord, StringInfo cubes,
					SiftScopeYearCell **cells, uint32 *nc, uint32 *cap)
{
	uint32		cnt,
				lo = 0,
				hi;
	uint64		pool,
				off;

	if (m->l2_year.len == 0 || !read_sec_footer(&m->l2_year, &cnt, &pool, sizeof(SiftScopeYearCell), &off) || cnt == 0)
		return;
	hi = cnt;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftScopeYearCell cell;

		sift_scope_bytes_read(&m->l2_year, off + (uint64) mid * sizeof(cell), sizeof(cell), &cell);
		if (cell.key_ord < old_ord)
			lo = mid + 1;
		else
			hi = mid;
	}
	for (uint32 i = lo; i < cnt; i++)
	{
		SiftScopeYearCell cell;
		uint32		at;

		sift_scope_bytes_read(&m->l2_year, off + (uint64) i * sizeof(cell), sizeof(cell), &cell);
		if (cell.key_ord != old_ord)
			break;
		at = cubes->len;
		sift_scope_bytes_append(cubes, &m->l2_year, cell.cube_off, cell.cube_len);
		if (*nc == *cap)
		{
			*cap = *cap == 0 ? 64 : *cap * 2;
			*cells = *cells == NULL ? palloc(*cap * sizeof(**cells)) : repalloc(*cells, *cap * sizeof(**cells));
		}
		(*cells)[(*nc)++] = (SiftScopeYearCell) {new_ord, cell.year, at, cell.cube_len};
	}
}

void
sift_emit_years(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs)
{
	StringInfoData cubes;
	SiftScopeYearCell *cells = NULL;
	uint32		nc = 0,
				cap = 0;
	uint64		pool;
	uint32		f[2];

	initStringInfo(&cubes);
	for (uint32 i = 0; i < nrecs; i++)
	{
		const SiftScopeYearTable *yt = recs[i].l2_years;

		if (yt == NULL)
		{
			if (recs[i].from != NULL)
				copy_year_from_meta(recs[i].from, recs[i].from_ord, i, &cubes, &cells, &nc, &cap);
			continue;
		}
		for (uint32 j = 0; j < yt->n; j++)
		{
			uint32		at = cubes.len;

			sift_scube_write(&cubes, &yt->e[j].cube);
			if (nc == cap)
			{
				cap = cap == 0 ? 64 : cap * 2;
				cells = cells == NULL ? palloc(cap * sizeof(*cells)) : repalloc(cells, cap * sizeof(*cells));
			}
			cells[nc++] = (SiftScopeYearCell) {i, yt->e[j].year, at, cubes.len - at};
		}
	}
	sift_scope_write(out, cubes.data, cubes.len);
	sift_scope_write_pad(out);
	pool = cubes.len + ((8 - (cubes.len & 7)) & 7);
	if (nc > 0)
		sift_scope_write(out, cells, (uint64) nc * sizeof(*cells));
	f[0] = nc;
	f[1] = 0;
	sift_scope_write(out, f, sizeof(f));
	sift_scope_write(out, &pool, sizeof(pool));
	pfree(cubes.data);
	if (cells != NULL)
		pfree(cells);
}

static void
pack_day_table(uint32 key_ord, const SiftScopeDayTable *dt, StringInfo payload,
			   SiftScopeDayBlockEntry **entries, uint32 *ne, uint32 *cap)
{
	uint32		i = 0;

	if (dt == NULL || dt->n == 0)
		return;
	sift_sday_sort(dt);
	while (i < dt->n)
	{
		int32		mid = sift_scope_month_of(sift_scope_day_start(dt->e[i].day_id));
		uint32		j = i + 1;
		SiftScopeDayBlockEntry e;

		while (j < dt->n && sift_scope_month_of(sift_scope_day_start(dt->e[j].day_id)) == mid)
			j++;
		if (*ne == *cap)
		{
			*cap = *cap == 0 ? 64 : *cap * 2;
			/* check-memory: allow dayblock directory follows keys and active months of summary */
			*entries = *entries == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) *cap * sizeof(**entries)) :
				repalloc_huge(*entries, (Size) *cap * sizeof(**entries));	/* check-memory: allow bounded by summary keys and months */
		}
		sift_dayblock_pack_month(key_ord, mid, dt, i, j - i, payload, &e);
		(*entries)[(*ne)++] = e;
		i = j;
	}
}

static void
copy_dayblocks_from_meta(const SiftScopeMeta *m, uint32 old_ord, uint32 new_ord, StringInfo payload,
						 SiftScopeDayBlockEntry **entries, uint32 *ne, uint32 *cap)
{
	uint32		cnt,
				lo = 0,
				hi;
	uint64		pool,
				off;

	if (m->dayblocks.len == 0 || !read_sec_footer(&m->dayblocks, &cnt, &pool, sizeof(SiftScopeDayBlockEntry), &off) || cnt == 0)
		return;
	hi = cnt;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftScopeDayBlockEntry e;

		sift_scope_bytes_read(&m->dayblocks, off + (uint64) mid * sizeof(e), sizeof(e), &e);
		if (e.key_ord < old_ord)
			lo = mid + 1;
		else
			hi = mid;
	}
	for (uint32 i = lo; i < cnt; i++)
	{
		SiftScopeDayBlockEntry e;
		uint32		at;

		sift_scope_bytes_read(&m->dayblocks, off + (uint64) i * sizeof(e), sizeof(e), &e);
		if (e.key_ord != old_ord)
			break;
		at = payload->len;
		sift_scope_bytes_append(payload, &m->dayblocks, e.off, e.len);
		e.key_ord = new_ord;
		e.off = at;
		if (*ne == *cap)
		{
			*cap = *cap == 0 ? 64 : *cap * 2;
			/* check-memory: allow dayblock directory follows keys and active months of summary */
			*entries = *entries == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) *cap * sizeof(**entries)) :
				repalloc_huge(*entries, (Size) *cap * sizeof(**entries));	/* check-memory: allow bounded by summary keys and months */
		}
		(*entries)[(*ne)++] = e;
	}
}

void
sift_emit_dayblocks(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs)
{
	StringInfoData payload;
	SiftScopeDayBlockEntry *entries = NULL;
	uint32		ne = 0,
				cap = 0;
	uint64		pool;
	uint32		f[2];

	initStringInfo(&payload);
	for (uint32 i = 0; i < nrecs; i++)
	{
		if (recs[i].l2_days != NULL)
			pack_day_table(i, recs[i].l2_days, &payload, &entries, &ne, &cap);
		else if (recs[i].from != NULL)
			copy_dayblocks_from_meta(recs[i].from, recs[i].from_ord, i, &payload, &entries, &ne, &cap);
	}
	sift_scope_write(out, payload.data, payload.len);
	sift_scope_write_pad(out);
	pool = payload.len + ((8 - (payload.len & 7)) & 7);
	if (ne > 0)
		sift_scope_write(out, entries, (uint64) ne * sizeof(*entries));
	f[0] = ne;
	f[1] = 0;
	sift_scope_write(out, f, sizeof(f));
	sift_scope_write(out, &pool, sizeof(pool));
	pfree(payload.data);
	if (entries != NULL)
		pfree(entries);
}

static bool
excl_footer_read(const SiftScopeSection *s, SiftScopeExclFooter *ft)
{
	if (s->len < sizeof(*ft))
		return false;
	sift_scope_bytes_read(s, s->len - sizeof(*ft), sizeof(*ft), ft);
	return ft->keys_off <= s->len && ft->years_off <= s->len && ft->months_off <= s->len && ft->dayblocks_off <= s->len;
}

static void
copy_excl_from_meta(const SiftScopeMeta *m, uint32 old_ord, uint32 new_ord, StringInfo blobs,
					SiftScopeExclKey **keys, uint32 *nk, uint32 *ck,
					SiftScopeYearCell **years, uint32 *ny, uint32 *cy,
					SiftScopeMonthCell **months, uint32 *nm, uint32 *cm,
					SiftScopeDayBlockEntry **dbs, uint32 *ndb, uint32 *cdb)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	uint32		lo = 0,
				hi;
	bool		found = false;

	if (m->excl.len == 0 || !excl_footer_read(&m->excl, &ft) || ft.nkeys == 0)
		return;
	hi = ft.nkeys;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		sift_scope_bytes_read(&m->excl, ft.keys_off + (uint64) mid * sizeof(ek), sizeof(ek), &ek);
		if (ek.key_ord == old_ord)
		{
			found = true;
			break;
		}
		if (ek.key_ord < old_ord)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (!found)
		return;
	{
		uint32		at = blobs->len;
		uint32		y_base = *ny,
					m_base = *nm;

		sift_scope_bytes_append(blobs, &m->excl, ek.all_off, ek.all_len);
		ek.all_off = at;

		for (uint32 j = 0; j < ek.nyears; j++)
		{
			SiftScopeYearCell yc;

			sift_scope_bytes_read(&m->excl, ft.years_off + (uint64) (ek.year_dir_off + j) * sizeof(yc), sizeof(yc), &yc);
			at = blobs->len;
			sift_scope_bytes_append(blobs, &m->excl, yc.cube_off, yc.cube_len);
			yc.key_ord = new_ord;
			yc.cube_off = at;
			if (*ny == *cy)
			{
				*cy = *cy == 0 ? 32 : *cy * 2;
				*years = *years == NULL ? palloc(*cy * sizeof(**years)) : repalloc(*years, *cy * sizeof(**years));
			}
			(*years)[(*ny)++] = yc;
		}
		ek.year_dir_off = y_base;

		for (uint32 j = 0; j < ek.nmonths; j++)
		{
			SiftScopeMonthCell mc;

			sift_scope_bytes_read(&m->excl, ft.months_off + (uint64) (ek.month_dir_off + j) * sizeof(mc), sizeof(mc), &mc);
			at = blobs->len;
			sift_scope_bytes_append(blobs, &m->excl, mc.cube_off, mc.cube_len);
			mc.cube_off = at;
			if (*nm == *cm)
			{
				*cm = *cm == 0 ? 64 : *cm * 2;
				*months = *months == NULL ? palloc(*cm * sizeof(**months)) : repalloc(*months, *cm * sizeof(**months));
			}
			(*months)[(*nm)++] = mc;
		}
		ek.month_dir_off = m_base;
		ek.key_ord = new_ord;

		/* Copy dayblocks for old_ord */
		lo = 0;
		hi = ft.ndayblocks;
		while (lo < hi)
		{
			uint32		mid = lo + (hi - lo) / 2;
			SiftScopeDayBlockEntry db;

			sift_scope_bytes_read(&m->excl, ft.dayblocks_off + (uint64) mid * sizeof(db), sizeof(db), &db);
			if (db.key_ord < old_ord)
				lo = mid + 1;
			else
				hi = mid;
		}
		for (uint32 j = lo; j < ft.ndayblocks; j++)
		{
			SiftScopeDayBlockEntry db;

			sift_scope_bytes_read(&m->excl, ft.dayblocks_off + (uint64) j * sizeof(db), sizeof(db), &db);
			if (db.key_ord != old_ord)
				break;
			at = blobs->len;
			sift_scope_bytes_append(blobs, &m->excl, db.off, db.len);
			db.key_ord = new_ord;
			db.off = at;
			if (*ndb == *cdb)
			{
				*cdb = *cdb == 0 ? 64 : *cdb * 2;
				/* check-memory: allow excluded dayblock directory follows keys and active months */
				*dbs = *dbs == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) *cdb * sizeof(**dbs)) :
					repalloc_huge(*dbs, (Size) *cdb * sizeof(**dbs));	/* check-memory: allow bounded by summary keys and months */
			}
			(*dbs)[(*ndb)++] = db;
		}
		if (*nk == *ck)
		{
			*ck = *ck == 0 ? 32 : *ck * 2;
			*keys = *keys == NULL ? palloc(*ck * sizeof(**keys)) : repalloc(*keys, *ck * sizeof(**keys));
		}
		(*keys)[(*nk)++] = ek;
	}
}

void
sift_emit_excl(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs)
{
	const uint64 base = out->len;
	StringInfoData blobs;
	SiftScopeExclKey *keys = NULL;
	SiftScopeYearCell *years = NULL;
	SiftScopeMonthCell *months = NULL;
	SiftScopeDayBlockEntry *dbs = NULL;
	uint32		nk = 0, ck = 0,
				ny = 0, cy = 0,
				nm = 0, cm = 0,
				ndb = 0, cdb = 0;
	SiftScopeExclFooter ft = {0};

	initStringInfo(&blobs);
	for (uint32 i = 0; i < nrecs; i++)
	{
		SiftKeyRec *r = &recs[i];
		SiftScopeExclKey ek = {.key_ord = i};

		if (!r->has_excl && r->from != NULL)
		{
			copy_excl_from_meta(r->from, r->from_ord, i, &blobs, &keys, &nk, &ck, &years, &ny, &cy, &months, &nm, &cm, &dbs, &ndb, &cdb);
			continue;
		}
		if (!r->has_excl || r->excl_all.row_count == 0)
			continue;
		ek.all_off = blobs.len;
		sift_scube_write(&blobs, &r->excl_all);
		ek.all_len = blobs.len - ek.all_off;

		ek.year_dir_off = ny;
		ek.nyears = (uint16) r->excl_years.n;
		for (uint32 j = 0; j < r->excl_years.n; j++)
		{
			uint32		at = blobs.len;

			sift_scube_write(&blobs, &r->excl_years.e[j].cube);
			if (ny == cy)
			{
				cy = cy == 0 ? 32 : cy * 2;
				years = years == NULL ? palloc(cy * sizeof(*years)) : repalloc(years, cy * sizeof(*years));
			}
			years[ny++] = (SiftScopeYearCell) {i, r->excl_years.e[j].year, at, blobs.len - at};
		}

		sift_smonth_sort(&r->excl_months);
		ek.month_dir_off = nm;
		ek.nmonths = (uint16) r->excl_months.n;
		for (uint32 j = 0; j < r->excl_months.n; j++)
		{
			uint32		at = blobs.len;

			sift_scube_write(&blobs, &r->excl_months.e[j].cube);
			if (nm == cm)
			{
				cm = cm == 0 ? 64 : cm * 2;
				months = months == NULL ? palloc(cm * sizeof(*months)) : repalloc(months, cm * sizeof(*months));
			}
			months[nm++] = (SiftScopeMonthCell) {r->excl_months.e[j].month_id, at, blobs.len - at};
		}
		pack_day_table(i, &r->excl_days, &blobs, &dbs, &ndb, &cdb);
		memcpy(ek.ring_excl_mask, r->ring_excl_mask, sizeof(ek.ring_excl_mask));
		if (nk == ck)
		{
			ck = ck == 0 ? 32 : ck * 2;
			keys = keys == NULL ? palloc(ck * sizeof(*keys)) : repalloc(keys, ck * sizeof(*keys));
		}
		keys[nk++] = ek;
	}
	sift_scope_write(out, blobs.data, blobs.len);
	sift_scope_write_pad(out);
	ft.nkeys = nk;
	ft.nyears = ny;
	ft.nmonths = nm;
	ft.ndayblocks = ndb;
	ft.keys_off = out->len - base;
	if (nk > 0)
		sift_scope_write(out, keys, (uint64) nk * sizeof(*keys));
	sift_scope_write_pad(out);
	ft.years_off = out->len - base;
	if (ny > 0)
		sift_scope_write(out, years, (uint64) ny * sizeof(*years));
	sift_scope_write_pad(out);
	ft.months_off = out->len - base;
	if (nm > 0)
		sift_scope_write(out, months, (uint64) nm * sizeof(*months));
	sift_scope_write_pad(out);
	ft.dayblocks_off = out->len - base;
	if (ndb > 0)
		sift_scope_write(out, dbs, (uint64) ndb * sizeof(*dbs));
	sift_scope_write_pad(out);
	sift_scope_write(out, &ft, sizeof(ft));
	pfree(blobs.data);
	if (keys != NULL)
		pfree(keys);
	if (years != NULL)
		pfree(years);
	if (months != NULL)
		pfree(months);
	if (dbs != NULL)
		pfree(dbs);
}
