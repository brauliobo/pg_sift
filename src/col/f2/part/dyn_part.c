/*
 * col/f2/part/dyn_part.c - Wire automatic per-part dynamic JSONB shredding (SEC_DYN_JSONB)
 * into Format 2.1+ sift_table and sift_col part writes.
 *
 * When a Format 2.1+ sift_table part has an unshredded JSONBOID column, or a sift_col index
 * part has a top-level map-shredded JSONBOID column (`doc.*`), decodes its JSONB values across
 * granules during sift_part_write(), runs SiftDynBuilder (col/shred/dyn.c), and appends a
 * self-contained SEC_DYN_JSONB section so SiftF2PartPin readers can serve dynamic subcolumns,
 * residual-only reconstruction, and active zone/bloom skip pruning directly from persisted parts.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/memutils.h"
#include "utils/numeric.h"
#include "utils/rel.h"

#include "col/col.h"
#include "col/f2/part/wide.h"
#include "col/f2/store/store.h"
#include "col/granule/granule.h"
#include "col/shred/dyn.h"
#include "col/shred/shred.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "table/f2/tbl.h"

static Jsonb *
dyn_decode_jsonb(const char *p, uint32 len, char **jbuf, uint32 *jbuf_cap, MemoryContext row_cx, MemoryContext scratch)
{
	if (p == NULL || len < 1)
		return NULL;
	if (*jbuf_cap < len)
	{
		*jbuf_cap = Max(len, 4096U);
		*jbuf = *jbuf ? repalloc(*jbuf, *jbuf_cap) : palloc(*jbuf_cap);
	}
	memcpy(*jbuf, p, len);
	if (VARSIZE_ANY(*jbuf) > len)
		return NULL;
	if (!VARATT_IS_EXTENDED(*jbuf))
		return (Jsonb *) *jbuf;
	{
		Jsonb	   *jb;

		MemoryContextSwitchTo(row_cx);
		jb = DatumGetJsonbP(PointerGetDatum(*jbuf));
		MemoryContextSwitchTo(scratch);
		return jb;
	}
}

static void
dyn_put_jsonb_val(SiftDynBuilder *b, const char *ks, uint32 kl, Jsonb *jb)
{
	JsonbValue	v;

	if (jb == NULL)
		return;
	if (JsonbExtractScalar(&jb->root, &v))
	{
		switch (v.type)
		{
			case jbvNull:
				sift_dyn_builder_put_null(b, ks, kl);
				break;
			case jbvBool:
				sift_dyn_builder_put_bool(b, ks, kl, v.val.boolean);
				break;
			case jbvString:
				sift_dyn_builder_put_str(b, ks, kl, v.val.string.val, (uint32) v.val.string.len);
				break;
			case jbvNumeric:
				{
					bool		have_err = false;
					int64		iv = sift_numeric_int8(v.val.numeric, &have_err);

					if (!have_err && DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(v.val.numeric))) == 0)
						sift_dyn_builder_put_i64(b, ks, kl, iv);
					else
					{
						double		fv = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum(v.val.numeric)));

						sift_dyn_builder_put_f64(b, ks, kl, fv);
					}
					break;
				}
			default:
				break;
		}
		return;
	}
	sift_dyn_builder_put_raw_json(b, ks, kl, JsonContainerIsArray(&jb->root) ? SIFT_DYN_ARRAY : SIFT_DYN_OBJECT,
								  (const char *) &jb->root, VARSIZE_ANY_EXHDR(jb));
}

static bool
find_index_map_cols(Relation rel, const SiftF2Store *store, int part_ncols,
					int *jsonb_att_out, int *group_col_out, int *key_col_out, int *val_col_out)
{
	TupleDesc	tupdesc = RelationGetDescr(rel);
	const int	ncols = Min(store->ncols, part_ncols);

	if (store->host == NULL || store->host->am_kind != SIFT_AM_COL || store->schema == NULL)
		return false;
	for (int a = 1; a <= tupdesc->natts && a <= store->natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(tupdesc, a - 1);
		const char *attname;
		size_t		attlen;
		int			gcol = -1,
					kcol = -1,
					vcol = -1,
					nvals = 0;

		if (att->attisdropped || att->atttypid != JSONBOID)
			continue;
		attname = NameStr(att->attname);
		attlen = strlen(attname);
		for (int c = 0; c < ncols; c++)
		{
			const SiftColDef *d = &store->schema->cols[c];

			if (d->attno == a && d->kind == SIFT_COLK_GROUP && d->parent < 0 && d->path != NULL &&
				strncmp(d->path, attname, attlen) == 0 && strcmp(d->path + attlen, ".*") == 0)
			{
				gcol = c;
				break;
			}
		}
		if (gcol < 0 || store->kinds[gcol] != SIFT_CELL_INT)
			continue;
		for (int c = 0; c < ncols; c++)
		{
			const SiftColDef *d = &store->schema->cols[c];

			if (d->parent != gcol)
				continue;
			if (d->store == SIFT_COLS_STR && d->path != NULL && strstr(d->path, "#key") != NULL)
				kcol = c;
			else
			{
				vcol = c;
				nvals++;
			}
		}
		if (kcol < 0 || vcol < 0 || nvals != 1 || store->kinds[kcol] != SIFT_CELL_STR)
			continue;
		if (store->kinds[vcol] != SIFT_CELL_INT && store->kinds[vcol] != SIFT_CELL_F8 && store->kinds[vcol] != SIFT_CELL_STR)
			continue;
		*jsonb_att_out = a;
		*group_col_out = gcol;
		*key_col_out = kcol;
		*val_col_out = vcol;
		return true;
	}
	return false;
}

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
	bool		is_index;
	int			jsonb_att = 0;
	SiftF2Store *store;
	int			jsonb_col = -1,
				group_col = -1,
				key_col = -1,
				val_col = -1;
	SiftCellKind val_kind = SIFT_CELL_INT;
	bool		val_is_bool = false;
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
	SiftStrCell *cells = NULL;
	uint8	   *tags = NULL;
	int64	   *g_cnt = NULL;
	bool	   *g_null = NULL;
	SiftStrCell *key_cells = NULL;
	uint8	   *val_tags = NULL;
	int64	   *val_ints = NULL;
	double	   *val_f8s = NULL;
	SiftStrCell *val_strs = NULL;
	bool	   *val_null = NULL;
	uint32		elem_cap = 0;
	char	   *jbuf = NULL;
	uint32		jbuf_cap = 0;
	char	   *gbuf = NULL;
	uint32		gbuf_cap = 0;
	uint64		non_empty = 0;
	bool		incomplete = false;
	void	   *wire = NULL;
	uint64		wire_len = 0;

	if (hdr_ver < SIFT_PARTHDR_VERSION_2_1 || rel == NULL)
		return false;
	is_index = rel->rd_rel->relkind == RELKIND_INDEX;
	if (is_index ? !sift_col_is_index(rel) : rel->rd_rel->relkind != RELKIND_RELATION || !sift_tbl_is_table(rel))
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

	if (is_index)
	{
		if (!find_index_map_cols(rel, store, in->ncols, &jsonb_att, &group_col, &key_col, &val_col))
			return false;
		val_kind = store->kinds[val_col];
		val_is_bool = store->schema->cols[val_col].type == SIFT_COLT_BOOL;
	}
	else
	{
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
	}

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
		tags = palloc((Size) SIFT_GRANULE_ROWS * sizeof(uint8));
		if (is_index)
		{
			g_cnt = palloc((Size) SIFT_GRANULE_ROWS * sizeof(int64));
			g_null = palloc((Size) SIFT_GRANULE_ROWS * sizeof(bool));
		}
		else
			cells = palloc((Size) SIFT_GRANULE_ROWS * sizeof(SiftStrCell));

		for (uint32 g = 0; g < in->ngranules && !incomplete; g++)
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
			if (is_index)
			{
				int			nelems = sift_granule_chunk_len(&v, key_col);
				uint32		elem_off = 0;

				if (nelems < 0 || nelems != sift_granule_chunk_len(&v, val_col))
				{
					MemoryContextSwitchTo(scratch);
					incomplete = true;
					break;
				}
				sift_granule_ints(&v, group_col, g_cnt, g_null);
				sift_granule_tags(&v, group_col, tags);
				if (nelems > 0)
				{
					if ((uint32) nelems > elem_cap)
					{
						MemoryContextSwitchTo(scratch);
						elem_cap = Max((uint32) nelems, elem_cap * 2);
						key_cells = key_cells ? repalloc(key_cells, (Size) elem_cap * sizeof(SiftStrCell)) : palloc((Size) elem_cap * sizeof(SiftStrCell));
						val_tags = val_tags ? repalloc(val_tags, (Size) elem_cap * sizeof(uint8)) : palloc((Size) elem_cap * sizeof(uint8));
						if (val_kind == SIFT_CELL_INT)
						{
							val_ints = val_ints ? repalloc(val_ints, (Size) elem_cap * sizeof(int64)) : palloc((Size) elem_cap * sizeof(int64));
							val_null = val_null ? repalloc(val_null, (Size) elem_cap * sizeof(bool)) : palloc((Size) elem_cap * sizeof(bool));
						}
						else if (val_kind == SIFT_CELL_F8)
						{
							val_f8s = val_f8s ? repalloc(val_f8s, (Size) elem_cap * sizeof(double)) : palloc((Size) elem_cap * sizeof(double));
							val_null = val_null ? repalloc(val_null, (Size) elem_cap * sizeof(bool)) : palloc((Size) elem_cap * sizeof(bool));
						}
						else
							val_strs = val_strs ? repalloc(val_strs, (Size) elem_cap * sizeof(SiftStrCell)) : palloc((Size) elem_cap * sizeof(SiftStrCell));
						MemoryContextSwitchTo(row_cx);
					}
					sift_granule_strs(&v, key_col, key_cells);
					sift_granule_tags(&v, val_col, val_tags);
					if (val_kind == SIFT_CELL_INT)
						sift_granule_ints(&v, val_col, val_ints, val_null);
					else if (val_kind == SIFT_CELL_F8)
						sift_granule_f8(&v, val_col, val_f8s, val_null);
					else
						sift_granule_strs(&v, val_col, val_strs);
				}
				MemoryContextSwitchTo(scratch);

				for (uint16 r = 0; r < gd->nrows && !incomplete; r++)
				{
					if (g_null[r])
					{
						if (tags[r] == SIFT_COLTAG_OBJECT)
						{
							uint32		rlen = 0;
							const char *ref = sift_granule_exc_payload(&v, group_col, r, &rlen);
							Jsonb	   *jb = dyn_decode_jsonb(ref, rlen, &jbuf, &jbuf_cap, row_cx, scratch);

							if (jb == NULL)
							{
								incomplete = true;
								break;
							}
							sift_dyn_builder_add_jsonb(b, jb);
							non_empty++;
						}
						else
						{
							sift_dyn_builder_begin_row(b);
							sift_dyn_builder_end_row(b);
						}
						continue;
					}
					{
						uint32		cnt = (uint32) g_cnt[r];

						if (g_cnt[r] < 0 || elem_off + cnt > (uint32) nelems)
						{
							incomplete = true;
							break;
						}
						sift_dyn_builder_begin_row(b);
						for (uint32 e = elem_off; e < elem_off + cnt; e++)
						{
							const char *ks = key_cells[e].p;
							uint32		kl = key_cells[e].len;
							bool		vnull;

							if (ks == NULL)
							{
								incomplete = true;
								break;
							}
							vnull = val_kind == SIFT_CELL_STR ? val_strs[e].p == NULL : val_null[e];
							if (!vnull)
							{
								if (val_kind == SIFT_CELL_INT)
								{
									if (val_is_bool)
										sift_dyn_builder_put_bool(b, ks, kl, val_ints[e] != 0);
									else
										sift_dyn_builder_put_i64(b, ks, kl, val_ints[e]);
								}
								else if (val_kind == SIFT_CELL_F8)
									sift_dyn_builder_put_f64(b, ks, kl, val_f8s[e]);
								else
									sift_dyn_builder_put_str(b, ks, kl, val_strs[e].p, val_strs[e].len);
							}
							else if (val_tags[e] == SIFT_COLTAG_JNULL)
								sift_dyn_builder_put_null(b, ks, kl);
							else if (val_tags[e] != 0)
							{
								uint32		rlen = 0;
								const char *ref = sift_granule_exc_payload(&v, val_col, e, &rlen);
								Jsonb	   *jb = dyn_decode_jsonb(ref, rlen, &jbuf, &jbuf_cap, row_cx, scratch);

								if (jb == NULL)
								{
									incomplete = true;
									break;
								}
								dyn_put_jsonb_val(b, ks, kl, jb);
							}
						}
						sift_dyn_builder_end_row(b);
						if (cnt > 0)
							non_empty++;
						elem_off += cnt;
					}
				}
				continue;
			}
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
				{
					Jsonb	   *jb = dyn_decode_jsonb(cells[r].p, cells[r].len, &jbuf, &jbuf_cap, row_cx, scratch);

					if (jb != NULL)
					{
						sift_dyn_builder_add_jsonb(b, jb);
						non_empty++;
						continue;
					}
				}
				sift_dyn_builder_begin_row(b);
				sift_dyn_builder_end_row(b);
			}
		}

		if (non_empty > 0 && !incomplete)
		{
			dp = sift_dyn_builder_finish(b);
			MemoryContextSwitchTo(old);
			wire = is_index ? sift_dyn_serialize_zones(dp, &wire_len) : sift_dyn_serialize(dp, &wire_len);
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
