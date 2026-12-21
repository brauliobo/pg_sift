/*
 * col/f2/part/dyn_part.c - Wire automatic per-part dynamic JSONB shredding (SEC_DYN_JSONB)
 * into Format 2.1 sift_table part writes.
 *
 * When a Format 2.1 sift_table part has a JSONBOID column, decodes its JSONB values across
 * granules during sift_part_write(), runs SiftDynBuilder (col/shred/dyn.c), and appends a
 * self-contained SEC_DYN_JSONB section so SiftF2PartPin readers can serve dynamic subcolumns,
 * residual-only reconstruction, and active zone/bloom skip pruning directly from persisted parts.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "utils/jsonb.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/part/wide.h"
#include "col/f2/store/store.h"
#include "col/granule/granule.h"
#include "col/shred/dyn.h"
#include "col/shred/shred.h"
#include "core/memtrack.h"
#include "table/f2/tbl.h"

static const SiftSecInput *
find_sec(const SiftSecInput *secs, int nsec, uint16 tag)
{
	for (int i = 0; i < nsec; i++)
		if (secs[i].tag == tag)
			return &secs[i];
	return NULL;
}

bool
sift_dyn_part_build_sec(Relation rel, const SiftPartIn *in, SiftSecInput *secs, int *nsec, uint16 hdr_ver)
{
	TupleDesc	tupdesc;
	int			jsonb_att = 0;
	SiftF2Store *store;
	int			jsonb_col;
	const SiftSecInput *gdir_sec,
			   *gran_sec,
			   *dicts_sec;
	const SiftGranuleDesc *gdir;
	SiftPart   *tmp_part = NULL;
	SiftSecDirEntry dsec;
	bool		has_dicts = false;
	MemoryContext old,
				scratch,
				row_cx;
	SiftDynBuilder *b;
	SiftDynPart *dp;
	SiftStrCell *cells;
	uint8	   *tags;
	char	   *jbuf = NULL;
	uint32		jbuf_cap = 0;
	char	   *gbuf = NULL;
	uint32		gbuf_cap = 0;
	uint64		non_empty = 0;
	void	   *wire = NULL;
	uint64		wire_len = 0;

	if (hdr_ver < SIFT_PARTHDR_VERSION_2_1 || rel == NULL || rel->rd_rel->relkind != RELKIND_RELATION)
		return false;
	if ((in->flags & SIFT_PART_FLAG_SCOPE) != 0 || in->ngranules == 0 || in->ncols == 0 || in->nrows == 0)
		return false;
	if (find_sec(secs, *nsec, SEC_DYN_JSONB) != NULL)
		return false;
	gdir_sec = find_sec(secs, *nsec, SEC_GRANULE_DIR);
	gran_sec = find_sec(secs, *nsec, SEC_GRANULES);
	if (gdir_sec == NULL || gran_sec == NULL || gdir_sec->fill != NULL ||
		gdir_sec->data == NULL || (gran_sec->fill == NULL && gran_sec->data == NULL) ||
		gdir_sec->len != (uint64) in->ngranules * sizeof(SiftGranuleDesc))
		return false;

	store = sift_f2_store_open(rel);
	if (store == NULL)
		return false;

	tupdesc = RelationGetDescr(rel);
	for (int a = 1; a <= tupdesc->natts && a <= store->natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(tupdesc, a - 1);

		if (!att->attisdropped && att->atttypid == JSONBOID &&
			(store->path_first == NULL || store->path_first[a] < 0))
		{
			jsonb_att = a;
			break;
		}
	}
	if (jsonb_att == 0)
		return false;

	jsonb_col = store->att_first[jsonb_att];
	{
		const SiftSecInput *schema_sec = find_sec(secs, *nsec, SEC_SCHEMA);

		if (schema_sec != NULL && schema_sec->fill == NULL && schema_sec->data != NULL && schema_sec->len >= 4)
		{
			int			nids = 0;
			const SiftPartColIdentity *ids = sift_tbl_f2_schema_identities(schema_sec->data, schema_sec->len, &nids);

			if (ids != NULL)
			{
				jsonb_col = -1;
				for (int p = 0; p < nids && p < in->ncols; p++)
					if (ids[p].attnum == jsonb_att && ids[p].path_hash16 == 0 && ids[p].phys_kind == SIFT_CELL_STR)
					{
						jsonb_col = p;
						break;
					}
			}
		}
		else if (jsonb_col < 0 || jsonb_col >= store->ncols || store->kinds[jsonb_col] != SIFT_CELL_STR)
			return false;
	}
	if (jsonb_col < 0 || jsonb_col >= in->ncols)
		return false;

	dicts_sec = find_sec(secs, *nsec, SEC_DICTS);
	if (dicts_sec != NULL && (dicts_sec->fill != NULL || dicts_sec->data == NULL || dicts_sec->len > PG_UINT32_MAX))
		return false;

	gdir = (const SiftGranuleDesc *) gdir_sec->data;
	old = CurrentMemoryContext;
	scratch = sift_mem_allocset_create(old, "sift dyn part build");
	row_cx = sift_mem_allocset_create(scratch, "sift dyn part row");
	MemoryContextSwitchTo(scratch);

	memset(&dsec, 0, sizeof(dsec));
	if (dicts_sec != NULL && dicts_sec->len > 0)
	{
		tmp_part = MemoryContextAllocZero(scratch, sizeof(SiftPart));
		dsec = (SiftSecDirEntry) {.tag = SEC_DICTS, .flags = SIFT_SEC_FLAG_INLINE, .off = 0, .len = dicts_sec->len};
		tmp_part->hdr.part_gen = in->part_gen;
		tmp_part->hdr.ncols = in->ncols;
		tmp_part->hdr.nsec = 1;
		tmp_part->secdir = &dsec;
		tmp_part->inline_payload = (char *) dicts_sec->data;
		tmp_part->inline_len = (uint32) dicts_sec->len;
		has_dicts = true;
	}

	PG_TRY();
	{
		uint32	   *gran_ends = palloc((Size) in->ngranules * sizeof(uint32));
		uint32		acc_rows = 0;

		for (uint32 g = 0; g < in->ngranules; g++)
		{
			acc_rows += gdir[g].nrows;
			gran_ends[g] = acc_rows;
		}
		SiftDynConfig cfg = {
			.max_subcols = SIFT_DYN_SUBCOL_DEFAULT,
			.min_rows_promote = 2,
			.granule_rows = Max((uint32) 1, gdir[0].nrows),
			.blob_threshold = SIFT_DYN_BLOB_THRESHOLD,
			.jsonb_att = (int16) jsonb_att,
			.granule_ends = gran_ends,
			.ngranule_ends = in->ngranules
		};

		b = sift_dyn_builder_create(&cfg);
		cells = palloc((Size) SIFT_GRANULE_ROWS * sizeof(SiftStrCell));
		tags = palloc((Size) SIFT_GRANULE_ROWS * sizeof(uint8));

		for (uint32 g = 0; g < in->ngranules; g++)
		{
			const SiftGranuleDesc *gd = &gdir[g];
			const char *rec;
			SiftGranuleView v;

			CHECK_FOR_INTERRUPTS();
			if (gran_sec->fill == NULL)
				rec = (const char *) gran_sec->data + gd->data_off;
			else
			{
				if (gbuf_cap < gd->data_len)
				{
					/* check-memory: allow one granule record, bounded by its rows */
					gbuf = gbuf ? repalloc_huge(gbuf, gd->data_len) : MemoryContextAllocHuge(scratch, gd->data_len);
					gbuf_cap = gd->data_len;
				}
				MemoryContextSwitchTo(old);
				gran_sec->fill(gran_sec->fill_arg, gd->data_off, gd->data_len, gbuf);
				MemoryContextSwitchTo(scratch);
				rec = gbuf;
			}
			MemoryContextReset(row_cx);
			MemoryContextSwitchTo(row_cx);
			v = has_dicts ? sift_granule_open_part(rel, tmp_part, rec, gd->data_len, gd)
				: sift_granule_open(rel, rec, gd->data_len, gd);
			sift_granule_strs(&v, jsonb_col, cells);
			sift_granule_tags(&v, jsonb_col, tags);
			MemoryContextSwitchTo(scratch);

			for (uint16 r = 0; r < gd->nrows; r++)
			{
				if (tags[r] == SIFT_COLTAG_WIDE_BLOB && store->host != NULL && store->host->read_wide_blob != NULL)
				{
					uint32		rlen = 0;
					const char *ref = sift_granule_exc_payload(&v, jsonb_col, r, &rlen);

					if (ref != NULL && rlen > 0)
					{
						Datum		d = store->host->read_wide_blob(rel, ref, rlen, JSONBOID, -1, row_cx);

						sift_dyn_builder_add_jsonb(b, DatumGetJsonbP(d));
						non_empty++;
						continue;
					}
				}
				if (cells[r].p != NULL && cells[r].len >= 1)
				{
					Jsonb	   *jb;

					if (jbuf_cap < cells[r].len)
					{
						jbuf_cap = Max(cells[r].len, 4096U);
						jbuf = jbuf ? repalloc(jbuf, jbuf_cap) : palloc(jbuf_cap);
					}
					memcpy(jbuf, cells[r].p, cells[r].len);
					if (VARSIZE_ANY(jbuf) <= cells[r].len)
					{
						if (!VARATT_IS_EXTENDED(jbuf))
							jb = (Jsonb *) jbuf;
						else
						{
							MemoryContextSwitchTo(row_cx);
							jb = DatumGetJsonbP(PointerGetDatum(jbuf));
							MemoryContextSwitchTo(scratch);
						}
						sift_dyn_builder_add_jsonb(b, jb);
						non_empty++;
						continue;
					}
				}
				sift_dyn_builder_begin_row(b);
				sift_dyn_builder_end_row(b);
			}
		}

		if (non_empty > 0)
		{
			dp = sift_dyn_builder_finish(b);
			MemoryContextSwitchTo(old);
			wire = sift_dyn_serialize(dp, &wire_len);
			MemoryContextSwitchTo(scratch);
			sift_dyn_part_free(dp);
		}
		sift_dyn_builder_free(b);
		if (gbuf != NULL)
			pfree(gbuf);
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(scratch);
		PG_RE_THROW();
	}
	PG_END_TRY();

	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);

	if (wire == NULL || wire_len == 0)
		return false;

	secs[(*nsec)++] = (SiftSecInput) {
		.tag = SEC_DYN_JSONB,
		.flags = 0,
		.data = wire,
		.len = wire_len,
		.inline_in_header = false
	};
	return true;
}
