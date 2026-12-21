/*
 * col/granule/part/write.c - a part of format major 2 written from rows: the granules, their directory, the TID index, the zones, the dictionaries of the strings and the versions.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/transam.h"
#include "lib/stringinfo.h"

#include "col/fsst.h"
#include "col/granule/part/int.h"
#include "col/granule/part/write_stream.h"
#include "col/granule/part/vers_codec.h"
#include "col/granule/int.h"
#include "col/granule/part/range_zone.h"
#include "col/f2/part/agg_totals.h"
#include "col/f2/aux_budget.h"
#include "col/f2/kll/kll.h"
#include "col/f2/lookup/build.h"
#include "col/f2/point_dir.h"
#include "col/f2/tid/hash.h"
#include "col/f2/marks.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/uniq/bloom.h"
#include "col/skip/skip.h"
#include "core/limits.h"
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
#include "col/f2/meta.h"
#include "core/maint/sched.h"
#endif
#include "core/memtrack.h"
#include "core/page_io.h"
#include "table/f2/row/pack.h"

static void
zone_add_float(SiftZone *z, double v)
{
	if (!(z->flags & SIFT_ZONE_FLOAT))
		z->flags |= SIFT_ZONE_FLOAT | SIFT_ZONE_ALL_INT_EXACT;
	if (!sift_f8_exact_int(v))
		z->flags &= ~SIFT_ZONE_ALL_INT_EXACT;
	if (isnan(v))
		z->flags |= SIFT_ZONE_HAS_NAN;
	else if (z->flags & SIFT_ZONE_NONE)
	{
		z->fmin = z->fmax = v == 0 ? 0.0 : v;
		z->flags &= ~SIFT_ZONE_NONE;
	}
	else
	{
		z->fmin = Min(z->fmin, v == 0 ? 0.0 : v);
		z->fmax = Max(z->fmax, v == 0 ? 0.0 : v);
	}
}

/* The least and the greatest of the integers of a column over nv values, the same of its floats (a NaN is no bound: it only sets SIFT_ZONE_HAS_NAN, and -0 is 0) and whether they are all integers, and how many values are null */
static void
sift_zone_of_values(SiftZone *z, const SiftColIn *col, int nv)
{
	const bool	is_float = col->kind == SIFT_CELL_F8;

	z->flags = SIFT_ZONE_NONE;
	z->nnull = 0;
	for (int r = 0; r < nv; r++)
	{
		if (col->isnull && col->isnull[r])
			z->nnull++;
		else if (is_float)
			zone_add_float(z, col->f[r]);
		else if (col->kind != SIFT_CELL_INT)
			continue;
		else if (z->flags & SIFT_ZONE_NONE)
		{
			z->min = z->max = col->i[r];
			z->flags &= ~SIFT_ZONE_NONE;
		}
		else
		{
			z->min = Min(z->min, col->i[r]);
			z->max = Max(z->max, col->i[r]);
		}
	}
}

/* The least and the greatest time of each run of SIFT_TSTRIDE_ROWS rows of a granule */
static void
sift_part_put_strides(SiftPartBuf *out, const SiftColIn *time, int cnt)
{
	for (int from = 0; from < cnt; from += SIFT_TSTRIDE_ROWS)
	{
		SiftTimeStride st = {.time_min = PG_INT64_MAX,.time_max = PG_INT64_MIN};

		for (int r = from; r < Min(from + SIFT_TSTRIDE_ROWS, cnt); r++)
			if (time->isnull == NULL || !time->isnull[r])
			{
				st.time_min = Min(st.time_min, time->i[r]);
				st.time_max = Max(st.time_max, time->i[r]);
			}
		sift_part_buf_append(out, &st, sizeof(st));
	}
}

/* The bytes of the string and of the payload of value v of a column that the leaf cannot hold */
static uint64
value_string_bytes(const SiftColIn *col, uint32 v)
{
	return (col->slen != NULL ? col->slen[v] : 0) + (col->xplen != NULL ? col->xplen[v] : 0);
}

/* The bytes of the strings and payloads of a row: its values, and the values of the elements of its arrays of objects */
static uint64
row_string_bytes(const SiftRows *rows, int r)
{
	uint64		bytes = 0;

	for (int c = 0; c < rows->ncols; c++)
	{
		const SiftColIn *col = &rows->cols[c];
		const uint32 *eoff = col->group1 > 0 ? rows->cols[col->group1 - 1].eoff : NULL;

		if (col->eoff != NULL)
			continue;
		if (eoff == NULL)
			bytes += value_string_bytes(col, (uint32) r);
		else
			for (uint32 e = eoff[r]; e < eoff[r + 1]; e++)
				bytes += value_string_bytes(col, e);
	}
	return bytes;
}

void
sift_row_elems_fit(uint64 n)
{
	if (n > SIFT_GRANULE_ROWS)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a row has more than %d elements in one array of objects", SIFT_GRANULE_ROWS),
						errhint("Take the array out of the paths of the index.")));
}

int
sift_rows_granule_len(const SiftRows *rows, int from)
{
	int			to = from;
	int			cap = rows->nrows;
	uint64		bytes = 0;

	if (rows->granule_ends != NULL)
	{
		for (int i = 0; i < rows->ngranule_ends; i++)
		{
			if (rows->granule_ends[i] > (uint32) from)
			{
				cap = Min(cap, (int) rows->granule_ends[i]);
				break;
			}
		}
	}
	while (to < cap && to - from < sift_f2_granule_rows())
	{
		bool		fits = true;

		for (int c = 0; c < rows->ncols && fits; c++)
			fits = rows->cols[c].eoff == NULL || rows->cols[c].eoff[to + 1] - rows->cols[c].eoff[from] <= SIFT_GRANULE_ROWS;
		bytes += row_string_bytes(rows, to);
		if (!fits || (to > from && bytes > (uint64) sift_limit(granule_bytes_max, SIFT_GRANULE_BYTES_MAX)))
			break;
		to++;
	}
	if (to == from)
		sift_row_elems_fit(SIFT_GRANULE_ROWS + 1);
	return to - from;
}

/* The values a slice holds: the rows of the granule, or the elements of the arrays of its rows */
static int
slice_len(const SiftColIn *gcols, int c, int cnt)
{
	const SiftColIn *col = &gcols[c];

	return col->group1 > 0 ? (int) (gcols[col->group1 - 1].eoff[cnt] - gcols[col->group1 - 1].eoff[0]) : cnt;
}

/* The values a column holds over the whole part: its rows, or the elements of the arrays of its rows */
static int
column_values(const SiftRows *rows, int c)
{
	const SiftColIn *col = &rows->cols[c];

	return col->group1 > 0 ? (int) rows->cols[col->group1 - 1].eoff[rows->nrows] : rows->nrows;
}


static const SiftPartDict *
adopted_str_dict(const SiftPartDicts *adopt, int col)
{
	for (int i = 0; adopt != NULL && i < adopt->n; i++)
		if (adopt->d[i].col == col && adopt->d[i].kind == SIFT_DICT_KIND_STR && adopt->d[i].n > 0)
			return &adopt->d[i];
	return NULL;
}

/* The dictionaries of the string columns of a part that has far fewer distinct strings than rows: NULL when no column has one */
static SiftDictEnc **
part_dict_encs(const SiftRows *rows)
{
	/* check-memory: allow one pointer for each column of the part, not for each row */
	SiftDictEnc **dicts = palloc0(Max(rows->ncols, 1) * sizeof(SiftDictEnc *));
	int			nd = 0;

	for (int c = 0; c < rows->ncols; c++)
	{
		SiftDictEnc *d = rows->cols[c].pdict;

		if (d == NULL && rows->adopt_str_dicts)
			d = sift_dict_enc_adopt(&rows->cols[c], column_values(rows, c), adopted_str_dict(rows->adopt_dicts, c));
		if (d == NULL)
			d = sift_dict_enc_build(&rows->cols[c], column_values(rows, c));
		nd += (dicts[c] = d) != NULL;
	}
	if (nd == 0)
	{
		pfree(dicts);
		return NULL;
	}
	return dicts;
}

SiftDictsEntry
sift_part_put_str_dict(SiftPartBuf *sec, int c, const SiftDictEnc *d, const SiftCcPolicy *pol)
{
	SiftDictsEntry ent = {.col = c,.nchunks = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_STR, (d->n + SIFT_DICTS_CHUNK - 1) / SIFT_DICTS_CHUNK),.n = d->n,.off = sec->len};

	for (uint32 from = 0; from < d->n; from += SIFT_DICTS_CHUNK)
	{
		uint32		cnt = Min(SIFT_DICTS_CHUNK, d->n - from);
		uint32	   *off = palloc((cnt + 1) * sizeof(uint32));
		StringInfoData bytes,
					blob;
		uint32		ch[2];

		initStringInfo(&bytes);
		off[0] = 0;
		for (uint32 i = 0; i < cnt; i++)
		{
			appendBinaryStringInfo(&bytes, d->p[from + i], d->len[from + i]);
			off[i + 1] = bytes.len;
		}
		initStringInfo(&blob);
		sift_cc_encode_strs(&blob, off, bytes.data, cnt, pol, NULL);
		ch[0] = blob.len;
		ch[1] = cnt;
		sift_part_buf_append(sec, ch, 8);
		sift_part_buf_append(sec, blob.data, blob.len);
		sift_part_buf_pad8(sec);
		pfree(off);
		pfree(bytes.data);
		pfree(blob.data);
	}
	ent.len = sec->len - ent.off;
	return ent;
}

/*
 * SEC_DICTS: a header, an entry for each column that has a dictionary of its strings, a table of symbols or a zstd dictionary (by column), then what each holds (the strings in byte order in
 * lists of the codec, the table as stored, the dictionary as it is): the granules keep only the codes, or code their strings by the table, or compress them by the dictionary.
 */
static void
put_dicts(const SiftRows *rows, SiftCompressTier tier, SiftDictEnc **dicts, const SiftPartCodecs *pc, SiftPartBuf *sec)
{
	int			nd = pc->nentries;
	SiftDictsEntry *ent;
	uint32		hdr[2];
	SiftCcPolicy pol;
	int			k = 0;

	for (int c = 0; c < rows->ncols; c++)
		nd += dicts != NULL && dicts[c] != NULL;
	/* STOR[STOR-CODEC-01]: SEC_DICTS compression policy follows the tier of the part (L2 parts: -15..35% dictionary bytes) */
	sift_cc_policy_tier(&pol, tier, rows->compress_alg);
	/* check-memory: allow one entry for each column of the part, not for each row */
	ent = palloc0(nd * sizeof(SiftDictsEntry));
	hdr[0] = nd;
	hdr[1] = 0;
	sift_part_buf_append(sec, hdr, 8);
	sift_part_buf_zero(sec, (uint64) nd * sizeof(SiftDictsEntry));
	for (int c = 0; c < rows->ncols; c++)
	{
		if (dicts != NULL && dicts[c] != NULL)
			ent[k++] = sift_part_put_str_dict(sec, c, dicts[c], &pol);
		else if (pc->raw[c] != NULL)
		{
			SiftDictKind kind = pc->cdict[c] != NULL ? SIFT_DICT_KIND_ZSTD : SIFT_DICT_KIND_FSST;

			ent[k++] = (SiftDictsEntry) {.col = c,.nchunks = SIFT_DICT_PACK_NC(kind, 0),.n = kind == SIFT_DICT_KIND_ZSTD ? pc->rawlen[c] : pc->fsst[c]->nsym,.off = sec->len,.len = pc->rawlen[c]};
			sift_part_buf_append(sec, pc->raw[c], pc->rawlen[c]);
			sift_part_buf_pad8(sec);
		}
	}
	memcpy(sec->data + 8, ent, (Size) nd * sizeof(SiftDictsEntry));
	pfree(ent);
}

/* The bytes of the data of the part that compress: all of it but the fixed 16 bytes of the uuids, which no codec shrinks */
uint64
sift_part_compressible_bytes(const SiftRows *rows, uint64 data_bytes)
{
	uint64		raw = 0;

	for (int c = 0; c < rows->ncols; c++)
		if (rows->cols[c].hint == SIFT_CHINT_UUID)
			raw += 16 * (uint64) rows->nrows;
	return raw >= data_bytes ? 0 : data_bytes - raw;
}

/* Every row of the cnt was inserted by one transaction at one command (and none is frozen): a bulk load */
static bool
single_xact(const TransactionId *xmin, const CommandId *cmin, int cnt)
{
	for (int r = 0; r < cnt; r++)
		if (!TransactionIdIsNormal(xmin[r]) || xmin[r] != xmin[0] || cmin[r] != cmin[0])
			return false;
	return true;
}

void
sift_granule_xid_bounds(const TransactionId *xmin, int cnt, SiftGranuleIn *gi)
{
	TransactionId lo = InvalidTransactionId,
				hi = InvalidTransactionId;
	bool		frozen = true;

	for (int r = 0; r < cnt; r++)
	{
		TransactionId x = xmin[r];

		if (TransactionIdIsNormal(x))
		{
			frozen = false;
			lo = TransactionIdIsValid(lo) && TransactionIdPrecedes(lo, x) ? lo : x;
			hi = TransactionIdIsValid(hi) && TransactionIdFollows(hi, x) ? hi : x;
		}
	}
	gi->all_frozen = frozen;
	gi->min_xid = frozen ? sift_xid_to_fxid(FrozenTransactionId) : sift_xid_to_fxid(lo);
	gi->max_xid = frozen ? sift_xid_to_fxid(FrozenTransactionId) : sift_xid_to_fxid(hi);
}

uint16
sift_exc_classify_col(const SiftColIn *c, int nv, uint32 *n_entries)
{
	uint16		cf = 0;
	uint32		n = 0;

	for (int r = 0; r < nv; r++)
	{
		uint8		t = c->tag[r];

		if (t == 0)
			continue;
		n++;
		if (t == SIFT_COLTAG_WIDE_BLOB)
			cf |= SIFT_EXC_CLS_WIDE_BLOB;
		else if (t == SIFT_COLTAG_UNSURE)
			cf |= (uint16) (1u << SIFT_COLTAG_UNKNOWN);
		else if (t <= SIFT_COLTAG_ROOTKEY)
		{
			cf |= (uint16) (1u << t);
			if (t == SIFT_COLTAG_STRING && c->xplen != NULL &&
				c->xplen[r] > 0 && c->xplen[r] <= SIFT_MAX_TERM_BYTES)
				cf |= SIFT_EXC_CLS_SHORT_STR;
		}
		else
			cf |= (uint16) (1u << SIFT_COLTAG_UNKNOWN);
	}
	*n_entries = n;
	return n > 0 ? (uint16) (cf | SIFT_EXC_CLS_VALID) : 0;
}

void
sift_granule_summarize(uint32 g, int cnt, int nc, const SiftGranuleIn *gi, const SiftColIn *gcols,
					   const char *rec, SiftGranuleDesc *gd, SiftTidIndexEntry *tix, uint32 *tid_end,
					   SiftZone *zones_out, Size zone_stride, const Oid *range_types, int time_col,
					   uint32 *tstride_off, const TransactionId *xmin, const CommandId *cmin,
					   const SiftDictEnc *const *dicts, SiftGranuleSummaryState *st)
{
	const SiftGranuleHeader *gh = (const SiftGranuleHeader *) rec;

	if (!FullTransactionIdIsValid(st->pmin) || FullTransactionIdPrecedes(gi->min_xid, st->pmin))
		st->pmin = gi->min_xid;
	if (!FullTransactionIdIsValid(st->pmax) || FullTransactionIdFollows(gi->max_xid, st->pmax))
		st->pmax = gi->max_xid;
	tix->tid_min = gd->tid_min;
	tix->tid_max = gd->tid_max;
	tix->blk_bloom = 0;
	*tid_end = sift_granule_tid_end(rec);
	for (int r = 0; r < cnt; r++)
		tix->blk_bloom |= sift_tid_block_bit(gi->tid[r]);
	for (int c = 0; c < nc; c++)
	{
		SiftZone   *z = &zones_out[(Size) c * zone_stride];
		int			nv = slice_len(gcols, c, cnt);
		const SiftChunkRef *ref = &gh->chunks[c + 1];

		sift_zone_of_values(z, &gcols[c], nv);
		if (gcols[c].promo != NULL && gcols[c].promo->kind != SIFT_PROMO_PREFIX_INT &&
			(ref->enc & SIFT_ENC_MASK) == SIFT_CENC_STR_PROMO)
			sift_promo_zone(gcols[c].promo, &gcols[c], cnt, z);
		if (ref->enc & SIFT_ENC_KEY_ALL_ABSENT)
			z->flags |= SIFT_ZONE_KEY_ALL_ABSENT;
		if (ref->enc & SIFT_ENC_KEY_ALL_PRESENT)
			z->flags |= SIFT_ZONE_KEY_ALL_PRESENT;
		if (gcols[c].key_leaf && (ref->enc & SIFT_ENC_KEY_ANY))
		{
			bool		key_exact = true;

			for (int r = 0; gcols[c].tag != NULL && r < nv; r++)
				if (gcols[c].tag[r] == SIFT_COLTAG_UNSURE)
				{
					key_exact = false;
					break;
				}
			if (key_exact)
				z->flags |= SIFT_ZONE_KEY_EXACT;
		}
		if (st->col_stats != NULL)
			sift_f2_col_stats_granule(st->col_stats, c, &gcols[c], nv, z->nnull, ref, dicts != NULL ? dicts[c] : NULL);
		if (gcols[c].kind != SIFT_CELL_STR || gcols[c].hint != SIFT_CHINT_UUID)
			st->comp_bytes += ref->len;
	}
	if (st->mstats != NULL)
		sift_f2_mstats_granule(st->mstats, gcols, nc, cnt);
	if (st->agg_totals != NULL)
		sift_part_agg_totals_add_granule(st->agg_totals, g, cnt, nc, gcols);
	if (range_types != NULL)
		sift_range_zone_build(st->range_zones, g, cnt, gcols, nc, range_types);
	*tstride_off = (uint32) (st->tstride->len / sizeof(SiftTimeStride));
	if (time_col > 0)
		sift_part_put_strides(st->tstride, &gcols[time_col - 1], cnt);
	for (int c = 0; c < nc; c++)
		if (gcols[c].tag != NULL)
		{
			SiftVariantExcSummary es = {.granule = g,.col = (uint16) c};
			int			nv = slice_len(gcols, c, cnt);

			es.class_flags = sift_exc_classify_col(&gcols[c], nv, &es.n_entries);
			if (es.n_entries > 0)
				sift_part_buf_append(st->excs, &es, sizeof(es));
		}
	if (!gi->all_frozen)
	{
		st->unfrozen = true;
		if (single_xact(xmin, cmin, cnt))
		{
			gd->flags |= SIFT_GDESC_SINGLE_XACT;
			gd->single_cmin = cmin[0];
		}
		else
			for (int r = 0; r < cnt; r++)
			{
				SiftRowVer	rv = {xmin[r], cmin[r]};

				sift_part_buf_append(st->vers, &rv, sizeof(rv));
			}
	}
}

void
sift_part_encode_schema(StringInfo out, int nc, const SiftColIn *cols, const SiftCellKind *kinds,
						const uint16 *sort_cols, const uint8 *sort_flags, int nsort,
						const SiftColPromo *promos, int npromo, const SiftPartColIdentity *col_ids,
						int ncol_ids, bool has_defaults, uint32 defaults_stamp)
{
	uint16		hdr[2] = {
		(uint16) nc,
		(uint16) (nsort | (npromo > 0 ? SIFT_SCHEMA_EXT_PROMO : 0) |
				  (ncol_ids > 0 ? SIFT_SCHEMA_EXT_ATTNUM : 0) |
				  (has_defaults ? SIFT_SCHEMA_EXT_DEFAULTS : 0))
	};

	if (ncol_ids != 0 && ncol_ids != nc)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: a part names %d column identities for %d columns", ncol_ids, nc)));
	if (has_defaults && ncol_ids == 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: a part has defaults but no column identities")));

	appendBinaryStringInfo(out, (const char *) hdr, 4);
	for (int c = 0; c < nc; c++)
		appendStringInfoChar(out, (char) (kinds != NULL ? kinds[c] : cols[c].kind));
	while (out->len % 2 != 0)
		appendStringInfoChar(out, '\0');
	if (nsort > 0)
		appendBinaryStringInfo(out, (const char *) sort_cols, nsort * (int) sizeof(uint16));
	for (int k = 0; k < nsort; k++)
		appendStringInfoChar(out, sort_flags != NULL ? (char) sort_flags[k] : 0);
	if (npromo > 0)
	{
		uint16		cnt = (uint16) npromo;

		sift_sb_pad8(out);
		appendBinaryStringInfo(out, (const char *) &cnt, 2);
		sift_sb_pad8(out);
		for (int c = 0; c < nc; c++)
			if (promos[c].kind != SIFT_PROMO_NONE)
				appendBinaryStringInfo(out, (const char *) &promos[c], sizeof(SiftColPromo));
	}
	if (ncol_ids > 0)
	{
		sift_sb_pad8(out);
		appendBinaryStringInfo(out, (const char *) col_ids, ncol_ids * (int) sizeof(SiftPartColIdentity));
	}
	if (has_defaults)
	{
		uint64		stamp = defaults_stamp;

		sift_sb_pad8(out);
		appendBinaryStringInfo(out, (const char *) &stamp, sizeof(stamp));
	}
}

void
sift_part_add_tstride_section(SiftSecInput *secs, int *nsec, uint32 ng, uint32 *tstride_off,
							  const SiftPartBuf *tstride)
{
	SiftPartBuf ts = {0};
	SiftTStrideHeader th = {.ngranules = ng,.total_strides = (uint32) (tstride->len / sizeof(SiftTimeStride))};

	tstride_off[ng] = th.total_strides;
	sift_part_buf_append(&ts, &th, sizeof(th));
	sift_part_buf_append(&ts, tstride_off, ((uint64) ng + 1) * sizeof(uint32));
	sift_part_buf_pad8(&ts);
	sift_part_buf_append(&ts, tstride->data, tstride->len);
	/* STOR[STOR-CODEC-08]: raw 16 B granule tstride entries (512 B/granule uncompressed) */
	sift_part_add_section(secs, nsec, SEC_GRANULE_TSTRIDE, 0, ts.data, ts.len, false);
}

/* The columns of the part whose rows are, but for a few, one type that their text spells (an astext leaf), or a prefix and a number (any text, even against a dictionary of the part when the numbers cost less); NULL when there are none */
static SiftColPromo *
part_promos(const SiftRows *rows, SiftDictEnc **dicts, int *npromo)
{
	/* check-memory: allow one descriptor for each column of the part, not for each row */
	SiftColPromo *pm = palloc0(Max(rows->ncols, 1) * sizeof(SiftColPromo));

	for (int c = 0; c < rows->ncols; c++)
	{
		SiftDictEnc *dict = dicts != NULL ? dicts[c] : NULL;

		if (dict != NULL &&
			((dict->n <= SIFT_PAG_DIST_BM_BITS && sift_preagg_decl_distinct(rows->preagg_decl, c)) ||
			 sift_preagg_decl_dim(rows->preagg_decl, c)))
			continue;
		if (sift_promo_infer(&rows->cols[c], rows->nrows, dict, &pm[c]))
		{
			pm[c].col = c;
			if (dicts != NULL)
				dicts[c] = NULL;
			(*npromo)++;
		}
	}
	if (*npromo == 0)
	{
		pfree(pm);
		return NULL;
	}
	return pm;
}

/* The part of rows, written; with memory, kept in memory instead and written nowhere */
static SiftPartDesc
write_rows(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftCompressTier tier, const SiftRows *rows, SiftPart **memory)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, write_rows_visits, count));
	int			n = rows->nrows;
	int			ng = 0;
	int			nc = rows->ncols;
	SiftPartRowsWriter *w;
	MemoryContext old;
	bool		summarize;
	SiftPreaggPlan pa_plan;

	if (n < 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: a part holds at least one row")));
	w = sift_part_rows_writer_open(rel, part_id, part_gen, level, tier);
	old = MemoryContextSwitchTo(w->cx);
	w->single_rows = rows;
	w->single_memory = memory;
	sift_part_buf_reserve(&w->gstart_buf, ((uint64) n + 1) * sizeof(int));
	w->gstart = (int *) w->gstart_buf.data;
	for (int from = 0; from < n; ng++)
	{
		w->gstart[ng] = from;
		from += sift_rows_granule_len(rows, from);
	}
	w->gstart[ng] = n;
	summarize = level > 0 && !(rows->defer_preagg && ng < 16);
	if (SIFT_TIER_IS_COLD(tier))
	{
		w->dicts = part_dict_encs(rows);
		w->promos = part_promos(rows, w->dicts, &w->npromo);
		w->codecs = sift_part_codecs_train(rows, tier, (SiftDictEnc *const *) w->dicts, w->promos, rows->adopt_dicts);
		if (w->dicts != NULL || w->codecs->nentries > 0)
			put_dicts(rows, tier, w->dicts, w->codecs, &w->dictsec);
	}
	if (summarize && memory == NULL)
		w->dl = sift_derived_list_begin(rel, nc, rows->preagg_decl, rows->derived, NULL, rows);
	if (summarize && rows->preagg && sift_preagg_v2_plan(rows, (const SiftDictEnc *const *) w->dicts, w->gstart, ng, &pa_plan))
	{
		pa_plan.extrema_counts = sift_col_meta_preagg_extrema(rel);
		w->pa = sift_preagg_v2_begin(&pa_plan, ng, rows->preagg_share != NULL ? &rows->preagg_share->budget : NULL);
	}
	MemoryContextSwitchTo(old);
	sift_part_rows_writer_append(w, rows);
	return sift_part_rows_writer_finish(w);
}

SiftPartDesc
sift_part_write_rows(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftCompressTier tier, const SiftRows *rows)
{
	return write_rows(rel, part_id, part_gen, level, tier, rows, NULL);
}

SiftPart *
sift_part_rows_in_memory(Relation rel, uint32 part_id, SiftCompressTier tier, const SiftRows *rows, SiftPartDesc *d)
{
	SiftPart   *part;

	*d = write_rows(rel, part_id, 0, 0, tier, rows, &part);
	return part;
}

void
sift_part_add_section(SiftSecInput *secs, int *n, uint16 tag, uint16 flags, const void *data, uint64 len, bool inl)
{
	secs[(*n)++] = (SiftSecInput) {.tag = tag,.flags = flags,.data = data,.len = len,.inline_in_header = inl};
}
