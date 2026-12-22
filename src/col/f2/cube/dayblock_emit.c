/*
 * col/f2/cube/dayblock_emit.c - streaming section writers for SEC_SCOPE_L2_YEAR,
 * SEC_SCOPE_DAYBLOCKS, and SEC_SCOPE_EXCL. Payloads stream directly to SiftScopeWrite
 * with 64-bit offsets and huge directory arrays; untouched keys copy raw bytes verbatim.
 * Portable (core/host.h only).
 */
/* check-memory: allow-allocs section arrays follow keys and active months of one summary */
#include "core/host.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/wire.h"

static void *
dir_grow_huge(MemoryContext mcxt, void *p, uint32 *cap, Size elem_size, uint32 init_cap)
{
	*cap = *cap == 0 ? init_cap : *cap * 2;
	/* check-memory: allow summary section directory follows keys and active periods */
	return p == NULL ? MemoryContextAllocHuge(mcxt, (Size) *cap * elem_size) :
		repalloc_huge(p, (Size) *cap * elem_size);	/* check-memory: allow summary section directory follows keys and active periods */
}

static uint32
stream_cube(SiftScopeWrite *out, const SiftScopeCubeAcc *cube, SiftOptWriters *opt)
{
	StringInfoData cb;
	uint32		len;

	initStringInfo(&cb);
	sift_scube_write_ex(&cb, cube, opt, sift_ext_top2_key_min(cube->row_count));
	len = (uint32) cb.len;
	sift_scope_write(out, cb.data, (uint64) len);
	pfree(cb.data);
	return len;
}

static uint32
copy_or_rebind_cube(SiftScopeWrite *out, const SiftScopeMeta *m, const SiftScopeSection *sec,
					uint64 off, uint32 len, SiftOptWriters *opt)
{
	if (len == 0)
		return 0;
	if ((opt == NULL && m->dset_streams.len == 0 && m->lazy_groups.len == 0) ||
		(opt != NULL && opt->base_src == m))
	{
		sift_scope_stream_range(out, sec, off, len);
		return len;
	}
	{
		StringInfoData cb;
		uint32		out_len;

		initStringInfo(&cb);
		sift_opt_rebind_cube(&cb, m, sec, off, len, opt);
		out_len = (uint32) cb.len;
		if (out_len == len)
		{
			char	   *owned = NULL;
			const char *prev = sift_scope_bytes_view(sec, off, len, &owned);
			const bool	same = memcmp(prev, cb.data, len) == 0;

			if (owned != NULL)
				pfree(owned);
			if (same)
				sift_scope_stream_range(out, sec, off, len);
			else
				sift_scope_write(out, cb.data, (uint64) out_len);
		}
		else
			sift_scope_write(out, cb.data, (uint64) out_len);
		pfree(cb.data);
		return out_len;
	}
}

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

StaticAssertDecl(offsetof(SiftScopeYearCell, key_ord) == 0 && offsetof(SiftScopeDayBlockEntry, key_ord) == 0 && offsetof(SiftScopeExclKey, key_ord) == 0,
				 "the year cells, the day blocks and the excluded keys start with their key_ord");

static uint32
record_key_ord(const SiftScopeSection *s, uint64 at)
{
	uint32		key_ord;

	sift_scope_bytes_read(s, at, sizeof(key_ord), &key_ord);
	return key_ord;
}

/* The first of the cnt records of size bytes at off in s, ascending by the key_ord they start with, whose key_ord is not below key_ord */
static uint32
first_of_key(const SiftScopeSection *s, uint64 off, uint32 cnt, Size size, uint32 key_ord)
{
	uint32		lo = 0,
				hi = cnt;

	SIFT_BISECT(uint32, m, lo, hi, record_key_ord(s, off + (uint64) m * size) < key_ord);
	return lo;
}

/* The day blocks of old_ord among the cnt at off in s, streamed to out and appended to the directory as new_ord's */
static void
copy_dayblock_run(const SiftScopeSection *s, uint64 off, uint32 cnt, uint32 old_ord, uint32 new_ord, SiftScopeWrite *out, uint64 base,
				  SiftScopeDayBlockEntry **entries, uint32 *ne, uint32 *cap, MemoryContext dir_mcxt)
{
	for (uint32 i = first_of_key(s, off, cnt, sizeof(SiftScopeDayBlockEntry), old_ord); i < cnt; i++)
	{
		SiftScopeDayBlockEntry e;
		uint64		at;

		sift_scope_bytes_read(s, off + (uint64) i * sizeof(e), sizeof(e), &e);
		if (e.key_ord != old_ord)
			break;
		at = out->len - base;
		sift_scope_stream_range(out, s, e.off, e.len);
		e.key_ord = new_ord;
		e.off = at;
		if (*ne == *cap)
			*entries = dir_grow_huge(dir_mcxt, *entries, cap, sizeof(**entries), 64);
		(*entries)[(*ne)++] = e;
	}
}

static void
copy_year_from_meta(const SiftScopeMeta *m, uint32 old_ord, uint32 new_ord, SiftScopeWrite *out, uint64 base,
					SiftScopeYearCell **cells, uint32 *nc, uint32 *cap, MemoryContext dir_mcxt, SiftOptWriters *opt)
{
	uint32		cnt;
	uint64		pool,
				off;

	if (m->l2_year.len == 0 || !read_sec_footer(&m->l2_year, &cnt, &pool, sizeof(SiftScopeYearCell), &off) || cnt == 0)
		return;
	for (uint32 i = first_of_key(&m->l2_year, off, cnt, sizeof(SiftScopeYearCell), old_ord); i < cnt; i++)
	{
		SiftScopeYearCell cell;
		uint64		at;
		uint32		clen;

		sift_scope_bytes_read(&m->l2_year, off + (uint64) i * sizeof(cell), sizeof(cell), &cell);
		if (cell.key_ord != old_ord)
			break;
		at = out->len - base;
		clen = copy_or_rebind_cube(out, m, &m->l2_year, cell.cube_off, cell.cube_len, opt);
		if (*nc == *cap)
			*cells = dir_grow_huge(dir_mcxt, *cells, cap, sizeof(**cells), 64);
		(*cells)[(*nc)++] = (SiftScopeYearCell) {.key_ord = new_ord, .year = cell.year, .cube_off = at, .cube_len = clen};
	}
}

void
sift_emit_years_key(uint32 key_ord, const SiftKeyRec *r, SiftScopeWrite *out, uint64 base,
					SiftScopeYearCell **cells, uint32 *nc, uint32 *cap, MemoryContext dir_mcxt, SiftOptWriters *opt)
{
	const SiftScopeYearTable *yt = r->l2_years;

	if (yt == NULL)
	{
		if (r->from != NULL && r->root.nmonths > 1)
			copy_year_from_meta(r->from, r->from_ord, key_ord, out, base, cells, nc, cap, dir_mcxt, opt);
		return;
	}
	for (uint32 j = 0; j < yt->n; j++)
	{
		uint64		at = out->len - base;
		uint32		clen = stream_cube(out, &yt->e[j].cube, opt);

		if (*nc == *cap)
			*cells = dir_grow_huge(dir_mcxt, *cells, cap, sizeof(**cells), 64);
		(*cells)[(*nc)++] = (SiftScopeYearCell) {.key_ord = key_ord, .year = yt->e[j].year, .cube_off = at, .cube_len = clen};
	}
}

/* The end of a section of cubes: the n records of dir (elem bytes each, freed here) after the pool of cubes from base, then the count and the pool's length */
static void
write_dir_tail(SiftScopeWrite *out, uint64 base, void *dir, uint32 n, Size elem)
{
	const uint32 f[2] = {n, 0};
	uint64		pool;

	sift_scope_write_pad(out);
	pool = out->len - base;
	if (n > 0)
		sift_scope_write(out, dir, (uint64) n * elem);
	sift_scope_write(out, f, sizeof(f));
	sift_scope_write(out, &pool, sizeof(pool));
	if (dir != NULL)
		pfree(dir);
}

void
sift_emit_years(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs)
{
	const uint64 base = out->len;
	SiftScopeYearCell *cells = NULL;
	uint32		nc = 0,
				cap = 0;

	for (uint32 i = 0; i < nrecs; i++)
		sift_emit_years_key(i, &recs[i], out, base, &cells, &nc, &cap, CurrentMemoryContext, NULL);
	write_dir_tail(out, base, cells, nc, sizeof(*cells));
}

static void
pack_day_table(uint32 key_ord, const SiftScopeDayTable *dt, SiftScopeWrite *out, uint64 base,
			   SiftScopeDayBlockEntry **entries, uint32 *ne, uint32 *cap, MemoryContext dir_mcxt)
{
	uint32		i = 0;

	if (dt == NULL || dt->n == 0)
		return;
	sift_sday_sort(dt);
	if (!sift_test_scope_force_dense)
	{
		StringInfoData kp_buf;
		SiftScopeDayBlockEntry kp_entry;

		initStringInfo(&kp_buf);
		if (sift_dayblock_pack_key(key_ord, dt, &kp_buf, &kp_entry))
		{
			StringInfoData pm_buf;
			SiftScopeWrite pm_wr = {.append = sift_scope_write_flat, .arg = &pm_buf};
			SiftScopeDayBlockEntry *pm_entries = NULL;
			uint32		pm_n = 0,
						pm_cap = 0,
						k = 0;
			uint64		kp_cost,
						pm_cost;

			initStringInfo(&pm_buf);
			while (k < dt->n)
			{
				int32		mid = sift_scope_month_of(sift_scope_day_start(dt->e[k].day_id));
				uint32		j = k + 1;
				SiftScopeDayBlockEntry e;

				while (j < dt->n && sift_scope_month_of(sift_scope_day_start(dt->e[j].day_id)) == mid)
					j++;
				if (pm_n == pm_cap)
					pm_entries = dir_grow_huge(CurrentMemoryContext, pm_entries, &pm_cap, sizeof(*pm_entries), 16);
				sift_dayblock_pack_month(key_ord, mid, dt, k, j - k, &pm_wr, 0, &e);
				pm_entries[pm_n++] = e;
				k = j;
			}
			kp_cost = sizeof(SiftScopeDayBlockEntry) + (uint64) kp_buf.len;
			pm_cost = (uint64) pm_n * sizeof(SiftScopeDayBlockEntry) + (uint64) pm_buf.len;
			if (kp_cost < pm_cost)
			{
				if (*ne == *cap)
					*entries = dir_grow_huge(dir_mcxt, *entries, cap, sizeof(**entries), 64);
				kp_entry.off = out->len - base;
				sift_scope_write(out, kp_buf.data, (uint64) kp_buf.len);
				(*entries)[(*ne)++] = kp_entry;
			}
			else
			{
				const uint64 at = out->len - base;

				if (pm_buf.len > 0)
					sift_scope_write(out, pm_buf.data, (uint64) pm_buf.len);
				for (uint32 m = 0; m < pm_n; m++)
				{
					if (*ne == *cap)
						*entries = dir_grow_huge(dir_mcxt, *entries, cap, sizeof(**entries), 64);
					pm_entries[m].off += at;
					(*entries)[(*ne)++] = pm_entries[m];
				}
			}
			if (pm_entries != NULL)
				pfree(pm_entries);
			pfree(pm_buf.data);
			pfree(kp_buf.data);
			return;
		}
		pfree(kp_buf.data);
	}
	while (i < dt->n)
	{
		int32		mid = sift_scope_month_of(sift_scope_day_start(dt->e[i].day_id));
		uint32		j = i + 1;
		SiftScopeDayBlockEntry e;

		while (j < dt->n && sift_scope_month_of(sift_scope_day_start(dt->e[j].day_id)) == mid)
			j++;
		if (*ne == *cap)
			*entries = dir_grow_huge(dir_mcxt, *entries, cap, sizeof(**entries), 64);
		sift_dayblock_pack_month(key_ord, mid, dt, i, j - i, out, base, &e);
		(*entries)[(*ne)++] = e;
		i = j;
	}
}

static void
copy_dayblocks_from_meta(const SiftScopeMeta *m, uint32 old_ord, uint32 new_ord, SiftScopeWrite *out, uint64 base,
						 SiftScopeDayBlockEntry **entries, uint32 *ne, uint32 *cap, MemoryContext dir_mcxt)
{
	uint32		cnt;
	uint64		pool,
				off;

	if (m->dayblocks.len == 0 || !read_sec_footer(&m->dayblocks, &cnt, &pool, sizeof(SiftScopeDayBlockEntry), &off) || cnt == 0)
		return;
	copy_dayblock_run(&m->dayblocks, off, cnt, old_ord, new_ord, out, base, entries, ne, cap, dir_mcxt);
}

void
sift_emit_dayblocks_key(uint32 key_ord, const SiftKeyRec *r, SiftScopeWrite *out, uint64 base,
						SiftScopeDayBlockEntry **entries, uint32 *ne, uint32 *cap, MemoryContext dir_mcxt)
{
	if (r->l2_days != NULL)
		pack_day_table(key_ord, r->l2_days, out, base, entries, ne, cap, dir_mcxt);
	else if (r->from != NULL)
		copy_dayblocks_from_meta(r->from, r->from_ord, key_ord, out, base, entries, ne, cap, dir_mcxt);
}

void
sift_emit_dayblocks(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs)
{
	const uint64 base = out->len;
	SiftScopeDayBlockEntry *entries = NULL;
	uint32		ne = 0,
				cap = 0;

	for (uint32 i = 0; i < nrecs; i++)
		sift_emit_dayblocks_key(i, &recs[i], out, base, &entries, &ne, &cap, CurrentMemoryContext);
	write_dir_tail(out, base, entries, ne, sizeof(*entries));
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
copy_excl_from_meta(const SiftScopeMeta *m, uint32 old_ord, uint32 new_ord, SiftScopeWrite *out, uint64 base,
					SiftScopeExclKey **keys, uint32 *nk, uint32 *ck,
					SiftScopeYearCell **years, uint32 *ny, uint32 *cy,
					SiftScopeExclMonthCell **months, uint32 *nm, uint32 *cm,
					SiftScopeDayBlockEntry **dbs, uint32 *ndb, uint32 *cdb, MemoryContext dir_mcxt,
					SiftOptWriters *opt)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	uint32		at_key;

	if (m->excl.len == 0 || !excl_footer_read(&m->excl, &ft) || ft.nkeys == 0)
		return;
	at_key = first_of_key(&m->excl, ft.keys_off, ft.nkeys, sizeof(ek), old_ord);
	if (at_key == ft.nkeys)
		return;
	sift_scope_bytes_read(&m->excl, ft.keys_off + (uint64) at_key * sizeof(ek), sizeof(ek), &ek);
	if (ek.key_ord != old_ord)
		return;
	{
		uint64		at = out->len - base;
		uint32		y_base = *ny,
					m_base = *nm;

		ek.all_len = copy_or_rebind_cube(out, m, &m->excl, ek.all_off, ek.all_len, opt);
		ek.all_off = at;

		for (uint32 j = 0; j < ek.nyears; j++)
		{
			SiftScopeYearCell yc;

			sift_scope_bytes_read(&m->excl, ft.years_off + (uint64) (ek.year_dir_off + j) * sizeof(yc), sizeof(yc), &yc);
			at = out->len - base;
			yc.cube_len = copy_or_rebind_cube(out, m, &m->excl, yc.cube_off, yc.cube_len, opt);
			yc.key_ord = new_ord;
			yc.cube_off = at;
			if (*ny == *cy)
				*years = dir_grow_huge(dir_mcxt, *years, cy, sizeof(**years), 32);
			(*years)[(*ny)++] = yc;
		}
		ek.year_dir_off = y_base;

		for (uint32 j = 0; j < ek.nmonths; j++)
		{
			SiftScopeExclMonthCell mc;

			sift_scope_bytes_read(&m->excl, ft.months_off + (uint64) (ek.month_dir_off + j) * sizeof(mc), sizeof(mc), &mc);
			at = out->len - base;
			mc.cube_len = copy_or_rebind_cube(out, m, &m->excl, mc.cube_off, mc.cube_len, opt);
			mc.cube_off = at;
			if (*nm == *cm)
				*months = dir_grow_huge(dir_mcxt, *months, cm, sizeof(**months), 64);
			(*months)[(*nm)++] = mc;
		}
		ek.month_dir_off = m_base;
		ek.key_ord = new_ord;

		copy_dayblock_run(&m->excl, ft.dayblocks_off, ft.ndayblocks, old_ord, new_ord, out, base, dbs, ndb, cdb, dir_mcxt);
		if (*nk == *ck)
			*keys = dir_grow_huge(dir_mcxt, *keys, ck, sizeof(**keys), 32);
		(*keys)[(*nk)++] = ek;
	}
}

void
sift_emit_excl_key(uint32 key_ord, const SiftKeyRec *r, SiftScopeWrite *out, uint64 base,
				   SiftScopeExclKey **keys, uint32 *nk, uint32 *ck,
				   SiftScopeYearCell **years, uint32 *ny, uint32 *cy,
				   SiftScopeExclMonthCell **months, uint32 *nm, uint32 *cm,
				   SiftScopeDayBlockEntry **dbs, uint32 *ndb, uint32 *cdb, MemoryContext dir_mcxt,
				   SiftOptWriters *opt)
{
	SiftScopeExclKey ek = {.key_ord = key_ord};

	if (r->excl == NULL && r->from != NULL)
	{
		copy_excl_from_meta(r->from, r->from_ord, key_ord, out, base,
							keys, nk, ck, years, ny, cy, months, nm, cm, dbs, ndb, cdb, dir_mcxt, opt);
		return;
	}
	if (r->excl == NULL || r->excl->all.row_count == 0)
		return;
	if ((r->root.flags & SIFT_L2_PART_LOCAL) != 0)
	{
		if ((r->excl->ring_excl_mask[0] | r->excl->ring_excl_mask[1] |
			 r->excl->ring_excl_mask[2] | r->excl->ring_excl_mask[3]) == 0)
			return;
		memcpy(ek.ring_excl_mask, r->excl->ring_excl_mask, sizeof(ek.ring_excl_mask));
		if (*nk == *ck)
			*keys = dir_grow_huge(dir_mcxt, *keys, ck, sizeof(**keys), 32);
		(*keys)[(*nk)++] = ek;
		return;
	}
	if (r->excl->years.n > UINT16_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary excluded years count %u exceeds %u limit", r->excl->years.n, UINT16_MAX),
						errhint("Narrow the timestamp range of excluded rows per scope key.")));
	if (r->excl->months.n > UINT16_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary excluded months count %u exceeds %u limit", r->excl->months.n, UINT16_MAX),
						errhint("Narrow the timestamp range of excluded rows per scope key.")));
	ek.all_off = out->len - base;
	ek.all_len = stream_cube(out, &r->excl->all, opt);

	ek.year_dir_off = *ny;
	ek.nyears = (uint16) r->excl->years.n;
	for (uint32 j = 0; j < r->excl->years.n; j++)
	{
		uint64		at = out->len - base;
		uint32		clen = stream_cube(out, &r->excl->years.e[j].cube, opt);

		if (*ny == *cy)
			*years = dir_grow_huge(dir_mcxt, *years, cy, sizeof(**years), 32);
		(*years)[(*ny)++] = (SiftScopeYearCell) {.key_ord = key_ord, .year = r->excl->years.e[j].year, .cube_off = at, .cube_len = clen};
	}

	sift_smonth_sort(&r->excl->months);
	ek.month_dir_off = *nm;
	ek.nmonths = (uint16) r->excl->months.n;
	for (uint32 j = 0; j < r->excl->months.n; j++)
	{
		uint64		at = out->len - base;
		uint32		clen = stream_cube(out, &r->excl->months.e[j].cube, opt);

		if (*nm == *cm)
			*months = dir_grow_huge(dir_mcxt, *months, cm, sizeof(**months), 64);
		(*months)[(*nm)++] = (SiftScopeExclMonthCell) {.month_id = r->excl->months.e[j].month_id, .cube_len = clen, .cube_off = at};
	}
	pack_day_table(key_ord, &r->excl->days, out, base, dbs, ndb, cdb, dir_mcxt);
	memcpy(ek.ring_excl_mask, r->excl->ring_excl_mask, sizeof(ek.ring_excl_mask));
	if (*nk == *ck)
		*keys = dir_grow_huge(dir_mcxt, *keys, ck, sizeof(**keys), 32);
	(*keys)[(*nk)++] = ek;
}

void
sift_emit_excl(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs)
{
	const uint64 base = out->len;
	SiftScopeExclKey *keys = NULL;
	SiftScopeYearCell *years = NULL;
	SiftScopeExclMonthCell *months = NULL;
	SiftScopeDayBlockEntry *dbs = NULL;
	uint32		nk = 0, ck = 0,
				ny = 0, cy = 0,
				nm = 0, cm = 0,
				ndb = 0, cdb = 0;
	SiftScopeExclFooter ft = {0};

	for (uint32 i = 0; i < nrecs; i++)
		sift_emit_excl_key(i, &recs[i], out, base,
						   &keys, &nk, &ck, &years, &ny, &cy, &months, &nm, &cm, &dbs, &ndb, &cdb, CurrentMemoryContext, NULL);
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
	if (keys != NULL)
		pfree(keys);
	if (years != NULL)
		pfree(years);
	if (months != NULL)
		pfree(months);
	if (dbs != NULL)
		pfree(dbs);
}
