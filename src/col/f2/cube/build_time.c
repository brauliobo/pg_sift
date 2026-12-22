#include "core/host.h"
#include "core/bounds.h"
#include "core/cmp.h"
#include "storage/fd.h"
#include "col/f2/cube/build_int.h"
#include "core/tempfile.h"
#include "col/f2/cube/emit_stream.h"

typedef struct TimeCell
{
	uint64		off;
	uint32		len;
	int32		month;
	int32		day;
	bool		is_day;
	bool		excl;
} TimeCell;

static int
time_cell_cmp(const void *a, const void *b)
{
	const TimeCell *x = a, *y = b;

	if (x->excl != y->excl)
		return x->excl ? 1 : -1;
	if (x->month != y->month)
		return x->month < y->month ? -1 : 1;
	return sift_cmp_u64(&x->off, &y->off);
}

static void
save_time(TimeRuns *t, SiftScopeMonthTable *months, SiftScopeDayTable *days, bool excl)
{
	StringInfoData buf;

	sift_phase_visit(sift_resource_id(scope_build_windows, save_time_visits, count));
	initStringInfo(&buf);
	for (uint32 i = 0; i < months->n + days->n; i++)
	{
		TimeCell	cell = {.off = t->cubes.len, .excl = excl, .is_day = i >= months->n};

		resetStringInfo(&buf);
		if (cell.is_day)
		{
			uint32		j = i - months->n;

			cell.day = days->e[j].day_id;
			cell.month = sift_scope_month_of(sift_scope_day_start(cell.day));
			sift_sday_write_cube(days, j, &buf);
		}
		else
		{
			cell.month = months->e[i].month_id;
			sift_scube_write(&buf, &months->e[i].cube);
		}
		cell.len = buf.len;
		sift_scpool_append(&t->cubes, buf.data, cell.len);
		sift_scsort_put(&t->order, &cell);
	}
	pfree(buf.data);
	sift_smonth_free(months);
	sift_sday_free(days);
}

void
sift_sbld_time_cut(SiftScopeBuild *b, KeyAcc *k, bool finish)
{
	TimeRuns   *t = &b->end_work.time;
	Size		used = sift_smonth_bytes(&k->l2_months) + sift_sday_bytes(&k->l2_days);
	Size		key_used = used + sift_scube_bytes(&k->l2_all);

	if (k->excl != NULL)
	{
		const Size	excl_time = sift_smonth_bytes(&k->excl->months) + sift_sday_bytes(&k->excl->days);

		used += excl_time;
		key_used += excl_time + sift_scube_bytes(&k->excl->all);
	}
	if ((used == 0 || (used <= b->budget / 2 && key_used <= b->budget * 3 / 4)) &&
		(!finish || t->order.n == 0))
		return;
	if (t->order.n == 0)
	{
		sift_scsort_init(&t->order, CurrentMemoryContext, b->pool_budget, sizeof(TimeCell), time_cell_cmp, false);
		sift_scpool_init_blk(&t->cubes, CurrentMemoryContext, sift_sbld_temp_pool_limit(b->budget / 4), SIFT_SCOPE_SPILL_BLK, 1);
		sift_scpool_attach_budget(&t->cubes, b->pool_budget);
	}
	save_time(t, &k->l2_months, &k->l2_days, false);
	if (k->excl != NULL)
		save_time(t, &k->excl->months, &k->excl->days, true);
}

static uint32
write_cube(SiftScopeWrite *out, SiftScopeCubeAcc *cube)
{
	StringInfoData buf;
	uint32		len;

	initStringInfo(&buf);
	sift_scube_write(&buf, cube);
	len = buf.len;
	sift_scope_write(out, buf.data, len);
	pfree(buf.data);
	return len;
}

typedef struct TimeOutput
{
	SiftEmitStreamStitch st;
	SiftScopeWrite block;
	SiftScopePool *directory;
	SiftScopeL2Root *root;
	SiftScopeExclKey excl;
	SiftScopeYearEntry year;
	bool		have_year;
} TimeOutput;

static void
end_year(TimeOutput *out, bool excl)
{
	SiftEmitStreamStitch *st = &out->st;
	SiftScopeWrite *wr = excl ? st->excl_wr : st->year_wr;
	SiftScopeYearCell cell = {.key_ord = *st->nkeys, .year = out->year.year, .cube_off = wr->len};

	if (!out->have_year)
		return;
	if (excl || out->root->nmonths > 1)
	{
		cell.cube_len = write_cube(wr, &out->year.cube);
		sift_scpool_append(excl ? st->excl_year_pool : st->year_desc_pool, &cell, sizeof(cell));
		if (excl)
		{
			out->excl.nyears++;
			(*st->nexcl_years)++;
		}
		else
			(*st->nyears)++;
	}
	sift_scube_free(&out->year.cube);
	out->have_year = false;
}

static void
end_month(TimeOutput *out, bool excl, int32 month, SiftScopeCubeAcc *cube, SiftScopeDayTable *days)
{
	SiftEmitStreamStitch *st = &out->st;

	if (cube->row_count > 0)
	{
		int32		year = sift_scope_year_of(month);
		uint16	   *n = excl ? &out->excl.nmonths : &out->root->nmonths;

		if (*n == UINT16_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope summary month count exceeds %u limit", UINT16_MAX),
							errhint("Narrow the timestamp range per scope key.")));
		(*n)++;
		if (out->have_year && year != out->year.year)
			end_year(out, excl);
		if (!out->have_year)
		{
			out->year.year = year;
			sift_scube_init(&out->year.cube, cube->shape);
			out->have_year = true;
		}
		sift_scube_merge(&out->year.cube, cube, NULL);
		if (excl)
		{
			SiftScopeExclMonthCell cell = {.month_id = month, .cube_off = st->excl_wr->len};

			cell.cube_len = write_cube(st->excl_wr, cube);
			sift_scpool_append(st->excl_month_pool, &cell, sizeof(cell));
			(*st->nexcl_months)++;
		}
		else
		{
			SiftScopeMonthCell cell = {.month_id = month, .cube_off = out->block.len};

			cell.cube_len = write_cube(&out->block, cube);
			sift_scpool_append(out->directory, &cell, sizeof(cell));
		}
	}
	if (days->n > 0)
	{
		SiftScopeDayBlockEntry entry;

		sift_sday_sort(days);
		sift_dayblock_pack_month(*st->nkeys, month, days, 0, days->n, excl ? st->excl_wr : st->day_wr, 0, &entry);
		sift_scpool_append(excl ? st->excl_db_pool : st->day_desc_pool, &entry, sizeof(entry));
		(*(excl ? st->nexcl_dbs : st->ndays))++;
	}
}

static void
merge_time(TimeOutput *out, SiftScopeShape shape, SiftScopeSection order, SiftScopeSection cubes)
{
	TimeCell	cell;
	uint64		pos = 0;

	sift_phase_visit(sift_resource_id(scope_build_windows, merge_time_visits, count));
	sift_scope_bytes_read(&order, 0, sizeof(cell), &cell);
	while (pos < order.len)
	{
		bool		excl = cell.excl;
		int32		month = cell.month;
		SiftScopeDayTable days = {0};
		SiftScopeCubeAcc cube;

		sift_scube_init(&cube, shape);
		do
		{
			char	   *owned;
			const char *bytes = sift_scope_bytes_view(&cubes, cell.off, cell.len, &owned);
			SiftScopeCubeAcc part;

			CHECK_FOR_INTERRUPTS();
			if (cell.is_day)
			{
				SIFT_INVARIANT(sift_scube_read(bytes, cell.len, &part), "scope build: damaged day in time run");
				sift_sday_merge_cube(&days, part.shape, cell.day, &part, NULL);
			}
			else
			{
				SIFT_INVARIANT(sift_scube_read(bytes, cell.len, &part), "scope build: damaged month in time run");
				sift_scube_merge(&cube, &part, NULL);
			}
			sift_scube_free(&part);
			if (owned != NULL)
				pfree(owned);
			pos += sizeof(cell);
			if (pos == order.len)
				break;
			sift_scope_bytes_read(&order, pos, sizeof(cell), &cell);
		} while (cell.month == month && cell.excl == excl);
		end_month(out, excl, month, &cube, &days);
		if (pos == order.len || cell.excl != excl)
			end_year(out, excl);
		sift_scube_free(&cube);
		sift_sday_free(&days);
	}
}

void
sift_sbld_time_emit(SiftScopeBuild *b, SiftEmitStream *st, KeyAcc *k, SiftKeyRec *rec)
{
	TimeRuns   *t = &b->end_work.time;
	TimeOutput	out = {.root = &rec->root, .directory = &t->directory,
		.block = {.append = sift_scpool_write_cb, .arg = &t->block}};
	SiftScopeSection order = sift_scsort_finish(&t->order);
	SiftScopeSection dir;

	sift_emit_stream_stitch_info(st, &out.st);
	sift_scpool_init_entries(&t->directory, CurrentMemoryContext);
	if (temp_file_limit == 0)
		t->directory.limit = b->budget;
	sift_scpool_attach_budget(&t->directory, b->pool_budget);
	sift_scpool_init_blk(&t->block, CurrentMemoryContext, sift_sbld_temp_pool_limit(b->budget), SIFT_SCOPE_SPILL_BLK, 1);
	sift_scpool_attach_budget(&t->block, b->pool_budget);
	sift_scpool_seal(&t->cubes);
	rec->root.all_cube_len = write_cube(&out.block, &k->l2_all);
	if (rec->excl != NULL)
	{
		out.excl.key_ord = *out.st.nkeys;
		out.excl.all_off = out.st.excl_wr->len;
		out.excl.all_len = write_cube(out.st.excl_wr, &rec->excl->all);
		out.excl.year_dir_off = *out.st.nexcl_years;
		out.excl.month_dir_off = *out.st.nexcl_months;
		memcpy(out.excl.ring_excl_mask, rec->excl->ring_excl_mask, sizeof(out.excl.ring_excl_mask));
	}
	merge_time(&out, b->spec.shape, order, sift_scpool_section(&t->cubes));
	if (rec->excl != NULL)
	{
		sift_scpool_append(out.st.excl_key_pool, &out.excl, sizeof(out.excl));
		(*out.st.nexcl_keys)++;
		rec->excl = NULL;
	}
	dir = sift_scpool_section(&t->directory);
	if (out.block.len + dir.len > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary level-2 block exceeds 4 GiB"),
						errhint("Narrow the timestamp range per scope key.")));
	if (dir.len > 0)
	{
		rec->root.flags |= SIFT_L2_HAS_MONTHS;
		rec->root.month_dir_off = out.block.len;
		sift_scope_stream_range(&out.block, &dir, 0, dir.len);
	}
	sift_scpool_seal(&t->block);
	rec->l2section = sift_scpool_section(&t->block);
	rec->l2block_len = out.block.len;
	sift_scpool_close(&t->directory);
	sift_scpool_close(&t->cubes);
	sift_scsort_close(&t->order);
}

static void
close_pool(SiftScopePool *p, void (*close_file) (BufFile *volatile *))
{
	close_file(&p->spill.file);
	close_file(&p->spill.offsets);
	close_file(&p->spill.flags);
}

static void
close_sort(SiftScopeSort *s, void (*close_file) (BufFile *volatile *))
{
	close_pool(&s->pool[0], close_file);
	close_pool(&s->pool[1], close_file);
}

void
sift_sbld_end_close(EndWork *w, SiftScopeSort *parts, void (*close_file) (BufFile *volatile *))
{
	close_pool(&w->nodes, close_file);
	close_pool(&w->time.cubes, close_file);
	close_pool(&w->time.directory, close_file);
	close_pool(&w->time.block, close_file);
	close_sort(&w->ordered, close_file);
	close_sort(&w->time.order, close_file);
	close_sort(&w->remap, close_file);
	if (parts != NULL)
		close_sort(parts, close_file);
}

void
sift_sbld_key_reset_cb(void *arg)
{
	sift_phase_visit(sift_resource_id(scope_build_windows, sbld_key_reset_cb_visits, count));
	sift_sbld_end_close(&((SiftScopeBuild *) arg)->end_work, NULL, sift_buffile_close_unwind);
}
