/*
 * col/granule/part/write.c - a part of format major 2 written from rows: the granules, their directory, the TID index, the zones, the dictionaries of the strings and the versions.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/transam.h"
#include "lib/stringinfo.h"

#include "col/fsst.h"
#include "col/granule/part/int.h"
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
	uint64		bytes = 0;

	while (to < rows->nrows && to - from < sift_f2_granule_rows())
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

/* The slice of the granule of rows [from, from + cnt) of column c: a column of elements starts at the first element of those rows */
static SiftColIn
granule_slice(const SiftRows *rows, int c, int from, const SiftDictEnc *dict)
{
	SiftColIn   col = rows->cols[c];

	if (col.dcode == NULL && col.pdict == NULL && dict != NULL && dict->row_codes != NULL)
		col.dcode = dict->row_codes;
	return sift_colin_slice(&col, col.group1 > 0 ? (int) rows->cols[col.group1 - 1].eoff[from] : from);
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


/* The dictionaries of the string columns of a part that has far fewer distinct strings than rows: NULL when no column has one */
static SiftDictEnc **
part_dict_encs(const SiftRows *rows)
{
	/* check-memory: allow one pointer for each column of the part, not for each row */
	SiftDictEnc **dicts = palloc0(Max(rows->ncols, 1) * sizeof(SiftDictEnc *));
	int			nd = 0;

	for (int c = 0; c < rows->ncols; c++)
		nd += (dicts[c] = rows->cols[c].pdict != NULL ? rows->cols[c].pdict : sift_dict_enc_build(&rows->cols[c], column_values(rows, c))) != NULL;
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
static uint64
part_compressible_bytes(const SiftRows *rows, uint64 data_bytes)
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

		if (dict != NULL && dict->n <= SIFT_PAG_DIST_BM_BITS && sift_preagg_decl_distinct(rows->preagg_decl, c))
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

/* The rows of a sift_table that has an index are read by address (an index fetch); the rows of a table that has none, and those of an index, never are */
static bool
indexed_table(Relation rel, const SiftRows *rows)
{
	return rows->ncol_ids > 0 && rel->rd_rel->relkind != RELKIND_INDEX && rel->rd_rel->relhasindex;
}

static uint8 *
sample_f8_codecs(const SiftRows *rows, const int *gstart, int ng, SiftCompressTier tier)
{
	uint8	   *codec;

	if (ng < 3)
		return NULL;
	codec = palloc0(Max(rows->ncols, 1));
	for (int c = 0; c < rows->ncols; c++)
	{
		const SiftColIn *col = &rows->cols[c];
		const uint32 *eoff = col->group1 > 0 ? rows->cols[col->group1 - 1].eoff : NULL;
		int			n0 = eoff != NULL ? (int) (eoff[gstart[1]] - eoff[0]) : gstart[1];
		int			last_from = eoff != NULL ? (int) eoff[gstart[ng - 1]] : gstart[ng - 1];
		int			last_n = eoff != NULL ? (int) (eoff[gstart[ng]] - eoff[gstart[ng - 1]]) : (gstart[ng] - gstart[ng - 1]);
		SiftColIn	last;
		uint8		first;

		if (col->kind != SIFT_CELL_F8)
			continue;
		first = sift_granule_sample_f8(col, n0, tier, rows->compress_alg);
		last = sift_colin_slice(col, last_from);
		if (first != 0 && first == sift_granule_sample_f8(&last, last_n, tier, rows->compress_alg))
			codec[c] = first;
	}
	return codec;
}

static bool
source_granules_match(const SiftRows *rows, const int *start, int ng)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, source_granules_match_visits, count));
	int g = 0;

	if (!rows->source_order)
		return false;
	for (int i = 0; i < rows->nsource_gens; i++)
	{
		const SiftGranuleSource *source = &rows->sources[i];

		for (uint32 j = 0; j < source->count; j++, g++)
			if (g >= ng || start[g + 1] - start[g] != source->rows[j])
				return false;
	}
	return g == ng;
}

/* The part of rows, written; with memory, kept in memory instead and written nowhere */
static SiftPartDesc
write_rows(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftCompressTier tier, const SiftRows *rows, SiftPart **memory)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, write_rows_visits, count));
	int			n = rows->nrows,
				ng = 0,
				nc = rows->ncols;
	int		   *gstart;
	SiftPartBuf gdata = {0},
				granule = {0},
				range_zones = {0},
				tstride = {0},
				excs = {0},
				dictsec = {0},
				vers = {0};
	StringInfoData schema;
	SiftGranuleDesc *dir;
	SiftTidIndexEntry *tix;
	uint32	   *tid_end;
	SiftZone   *zones;
	SiftColIn  *gcols = palloc(Max(nc, 1) * sizeof(SiftColIn));
	bool		summarize;
	SiftPreaggPlan pa_plan;
	SiftPreaggBuild *pa = NULL;
	SiftSecInput secs[27];
	SiftDerivedListBuild *dl = NULL;
	const Oid  *range_types = sift_range_zone_types(rel, rows);
	uint32	   *tstride_off;
	int			nsec = 0;
	SiftPartIn in = {0};
	SiftPartDesc d;
	uint8		kmin[SIFT_BOUND_BYTES],
				kmax[SIFT_BOUND_BYTES];
	SiftDictEnc **dicts = NULL;
	StringInfoData pointsec,
				rpacksec;
	SiftPartBuf skipsec = {0};
	int64		tmin[SIFT_MANIFEST_TIME_COLS] = {0},
				tmax[SIFT_MANIFEST_TIME_COLS] = {0};
	SiftColPromo *promos = NULL;
	SiftGranuleSummaryState sum = {.pmin = InvalidFullTransactionId,.pmax = InvalidFullTransactionId,
		.range_zones = &range_zones,.tstride = &tstride,.excs = &excs,.vers = &vers};
	void	   *marks,
			   *statsec;
	char	   *tidhash = NULL;
	uint64		tidhash_len,
				marks_len,
				stats_len;
	SiftAuxBudget aux;
	bool		stats_in,
				has_tid_hash,
				has_row_pack;
	int			npromo = 0;
	SiftPartCodecs *codecs = NULL;
	MemoryContext granule_cx;
	const uint8 *f8_codec;

	if (n < 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: a part holds at least one row")));
	/* check-memory: allow one offset per row of the part */
	gstart = MemoryContextAllocHuge(CurrentMemoryContext, ((Size) n + 1) * sizeof(int));
	for (int from = 0; from < n; ng++)
	{
		gstart[ng] = from;
		from += sift_rows_granule_len(rows, from);
	}
	gstart[ng] = n;
	summarize = level > 0 && !(rows->defer_preagg && ng < 16);
	f8_codec = sample_f8_codecs(rows, gstart, ng, tier);
	/* check-memory: allow one entry per granule of the part */
	dir = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(ng, 1) * sizeof(SiftGranuleDesc));
	/* check-memory: allow one entry per granule of the part */
	tix = MemoryContextAllocExtended(CurrentMemoryContext, (Size) Max(ng, 1) * sizeof(SiftTidIndexEntry), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	/* check-memory: allow one entry per granule of the part */
	tid_end = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(ng, 1) * sizeof(uint32));
	/* check-memory: allow per-(column, granule) zones of one part */
	zones = MemoryContextAllocExtended(CurrentMemoryContext, sift_part_zones_bytes(nc, (uint32) ng), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	/* check-memory: allow one entry per granule of the part */
	tstride_off = MemoryContextAllocHuge(CurrentMemoryContext, ((Size) (uint32) ng + 1) * sizeof(uint32));
	initStringInfo(&schema);
	if (SIFT_TIER_IS_COLD(tier))
	{
		dicts = part_dict_encs(rows);
		promos = part_promos(rows, dicts, &npromo);
		codecs = sift_part_codecs_train(rows, tier, (SiftDictEnc *const *) dicts, promos, rows->adopt_dicts);
		if (dicts != NULL || codecs->nentries > 0)
			put_dicts(rows, tier, dicts, codecs, &dictsec);
	}
	if (summarize && memory == NULL)
		dl = sift_derived_list_begin(rel, nc, rows->preagg_decl, rows->derived, NULL, rows);
	if (summarize && rows->preagg && sift_preagg_v2_plan(rows, (const SiftDictEnc *const *) dicts, gstart, ng, &pa_plan))
	{
		pa_plan.extrema_counts = sift_col_meta_preagg_extrema(rel);
		pa = sift_preagg_v2_begin(&pa_plan, ng, rows->preagg_share != NULL ? &rows->preagg_share->budget : NULL);
	}
	sum.col_stats = sift_col_stats_begin((uint16) nc);
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
	if (rel != NULL && memory == NULL && sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_4 && n >= 64)
		sum.mstats = sift_mstats_begin((uint16) nc);
	if (rel == NULL || sift_part_write_version(rel, 0) >= SIFT_PARTHDR_VERSION_2_3)
#endif
		sum.agg_totals = sift_part_agg_totals_begin(nc, rows->cols, (uint32) ng);
	granule_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift part granule encode");
	for (int g = 0; g < ng; g++)
	{
		int			from = gstart[g],
					cnt = gstart[g + 1] - from;
		uint64		gran_len;
		SiftGranuleIn gi = {.nrows = cnt,.ncols = nc,.tid = rows->tid + from,.cols = gcols,.f8_codec = f8_codec,.row_base = from,.compress_alg = rows->compress_alg,.tier = tier,
			.dicts = (const SiftDictEnc *const *) dicts,.part_fsst = codecs != NULL ? (const SiftFsst *const *) codecs->fsst : NULL,.part_cdict = codecs != NULL ? codecs->cdict : NULL,
			.framed = rows->ncol_ids > 0 && SIFT_TIER_IS_COLD(tier)};

		CHECK_FOR_INTERRUPTS();
		for (int c = 0; c < nc; c++)
		{
			gcols[c] = granule_slice(rows, c, from, dicts != NULL ? dicts[c] : NULL);
			gcols[c].promo = promos != NULL && promos[c].kind != SIFT_PROMO_NONE ? &promos[c] : NULL;
		}
		sift_granule_xid_bounds(rows->xmin + from, cnt, &gi);
		/* MEM[MEM-COL-12]: codec write scratch ctx (the chunk bodies and candidates of a granule are reset with it) */
		{
			MemoryContext old = MemoryContextSwitchTo(granule_cx);

			sift_part_buf_reset(&granule);
			dir[g] = sift_granule_encode_buf(&granule, &gi);
			MemoryContextSwitchTo(old);
		}
		gran_len = granule.len;
		dir[g].data_off = gdata.len;
		sift_part_buf_append(&gdata, granule.data, gran_len);
		if (pa != NULL)
		{
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
			sift_maint_stage(SIFT_PHASE_PREAGG, g, ng);
#endif
			dir[g].flags |= SIFT_GDESC_HAS_PREAGG | (sift_preagg_v2_add_granule(pa, g, gcols, cnt, (const SiftDictEnc *const *) dicts, gran_len) ? 0 : SIFT_GDESC_PREAGG_SKIP);
		}
		MemoryContextReset(granule_cx);
		granule = (SiftPartBuf) {0};
		if (dl != NULL)
		{
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
			sift_maint_stage(SIFT_PHASE_LOOKUP, g, ng);
#endif
			sift_derived_list_add(dl, g, gcols, cnt, (const SiftDictEnc *const *) dicts, gran_len, NULL);
		}
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
		sift_maint_stage(SIFT_PHASE_WRITE, g + 1, ng);
#endif
		sift_granule_summarize((uint32) g, cnt, nc, &gi, gcols, gdata.data + dir[g].data_off,
							   &dir[g], &tix[g], &tid_end[g], &zones[g], (Size) ng,
							   range_types, rows->time_col, &tstride_off[g],
							   rows->xmin + from, rows->cmin + from,
							   (const SiftDictEnc *const *) dicts, &sum);
	}
	MemoryContextDelete(granule_cx);
	if (rows->keys == NULL)
	{
		memcpy(kmin, rows->key_lo, SIFT_BOUND_BYTES);
		memcpy(kmax, rows->key_hi, SIFT_BOUND_BYTES);
	}
	else
	{
		memset(kmin, 0xFF, sizeof(kmin));
		memset(kmax, 0, sizeof(kmax));
		for (int r = 0; r < n; r++)
		{
			if (memcmp(rows->keys[r], kmin, SIFT_BOUND_BYTES) < 0)
				memcpy(kmin, rows->keys[r], SIFT_BOUND_BYTES);
			if (memcmp(rows->keys[r], kmax, SIFT_BOUND_BYTES) > 0)
				memcpy(kmax, rows->keys[r], SIFT_BOUND_BYTES);
		}
	}

	sift_part_encode_schema(&schema, nc, rows->cols, NULL, rows->sort_cols, rows->sort_flags, rows->nsort,
							promos, npromo, rows->col_ids, rows->ncol_ids, rows->defaults_len > 0, rows->defaults_stamp);
	sift_part_add_section(secs, &nsec, SEC_SCHEMA, SIFT_SEC_FLAG_REQUIRED, schema.data, schema.len, false);
	if (rows->defaults_len > 0)
		sift_part_add_section(secs, &nsec, SEC_SCHEMA_DEFAULTS, 0, rows->defaults, rows->defaults_len, false);
	sift_part_add_section(secs, &nsec, SEC_GRANULE_DIR, SIFT_SEC_FLAG_REQUIRED, dir, (uint64) ng * sizeof(SiftGranuleDesc), false);
	sift_part_add_section(secs, &nsec, SEC_GRANULES, SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC, gdata.data, gdata.len, false);
	if (dictsec.len > 0)
		sift_part_add_section(secs, &nsec, SEC_DICTS, SIFT_SEC_FLAG_REQUIRED, dictsec.data, dictsec.len, false);
	if (vers.len > 0)
	{
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
		const bool	allow_compact = rel != NULL ? sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_4 : sift_format_version >= SIFT_F2_FMT_2_4;

		sift_vers_v2_maybe_compact(allow_compact, &vers, &in.fmt21_flags);
#endif
		sift_part_add_section(secs, &nsec, SEC_VERS, SIFT_SEC_FLAG_REQUIRED, vers.data, vers.len, false);
	}
	sift_part_add_section(secs, &nsec, SEC_TID_INDEX, 0, tix, (uint64) ng * sizeof(SiftTidIndexEntry), false);
	sift_part_add_section(secs, &nsec, SEC_TID_OFFSETS, 0, tid_end, (uint64) ng * sizeof(uint32), false);
	if (rows->nsource_gens > 0)
	{
		const int nsources = rows->nsource_gens;
		uint64 *gens = palloc_array(uint64, nsources);
		uint16 tag = source_granules_match(rows, gstart, ng) ? SEC_GRANULE_SOURCE_GENS : SEC_COMPACT_SOURCE_GENS;

		for (int i = 0; i < nsources; i++)
			gens[i] = rows->sources[i].gen;
		sift_part_add_section(secs, &nsec, tag, 0, gens, (uint64) nsources * sizeof(*gens), false);
	}
	if (rows->compact_lineage != NULL && rows->compact_lineage_len > 0)
		sift_part_add_section(secs, &nsec, SEC_COMPACT_LINEAGE, 0, rows->compact_lineage, rows->compact_lineage_len, false);
	if (rows->transform_event != NULL && rows->transform_event_len > 0)
		sift_part_add_section(secs, &nsec, SEC_TRANSFORM_EVENT, 0, rows->transform_event, rows->transform_event_len, false);
	if (rows->granule_state != NULL && rows->granule_state_len > 0)
		sift_part_add_section(secs, &nsec, SEC_GRANULE_STATE, 0, rows->granule_state, rows->granule_state_len, false);
	if (pa != NULL)
	{
		uint64		pa_len;
		void	   *pa_sec = sift_preagg_v2_finish(pa, &pa_len);

		sift_part_add_section(secs, &nsec, SEC_PREAGG, 0, pa_sec, pa_len, false);
	}
	if (dl)
	{
		uint64		len;
		void	   *sec = sift_derived_list_finish(dl, ng, NULL, &len);

		if (sec)
			sift_part_add_section(secs, &nsec, SEC_DERIVED_LIST, 0, sec, len, false);
	}
	sift_part_add_section(secs, &nsec, SEC_ZONES, 0, zones, (uint64) nc * ng * sizeof(SiftZone), false);
	if (sum.agg_totals != NULL)
	{
		uint64		aggtot_len = 0;
		void	   *aggtot = sift_part_agg_totals_finish(sum.agg_totals, (uint32) ng, &aggtot_len);

		if (aggtot != NULL)
			sift_part_add_section(secs, &nsec, SEC_AGG_TOTALS, 0, aggtot, aggtot_len, false);
	}
	if (range_zones.len > 0)
		sift_part_add_section(secs, &nsec, SEC_RANGE_ZONES, 0, range_zones.data, range_zones.len, false);
	if (rows->time_col > 0)
		sift_part_add_tstride_section(secs, &nsec, (uint32) ng, tstride_off, &tstride);
	if (excs.len > 0)
		sift_part_add_section(secs, &nsec, SEC_VARIANT_EXC, 0, excs.data, excs.len, false);
	sift_aux_begin(&aux, gdata.len + dictsec.len, part_compressible_bytes(rows, gdata.len + dictsec.len), sift_part_inline_sec_bytes(secs, nsec), (uint32) n, (uint32) ng, (uint32) level);
	marks = sift_f2_key_marks_build(rows, ng, gstart, &marks_len);
	if (marks != NULL && !sift_aux_marks(&aux, marks_len))
		marks = NULL;
	statsec = sift_f2_col_stats_finish(sum.col_stats, nc, (SiftDictEnc *const *) dicts, ng, &stats_len);
	stats_in = sift_aux_col_stats(&aux, stats_len);
	{
		bool		explicit_skip = false;

		for (int c = 0; rows->skip_decl != NULL && c < nc; c++)
			explicit_skip |= rows->skip_decl[c] != 0;
		if ((SIFT_TIER_IS_COLD(tier) || (level > 0 && explicit_skip)) &&
			sift_skip_build(rows, gstart, ng, (const SiftDictEnc *const *) dicts, promos, &aux, &skipsec))
		{
			(void) sift_aux_charge(&aux, skipsec.len);
			sift_part_add_section(secs, &nsec, SEC_SKIP_INDEX, 0, skipsec.data, skipsec.len, false);
		}
	}
	initStringInfo(&pointsec);
	if (level > 0 && sift_point_dir_build(rows, gstart, ng, gdata.len, &pointsec))
		sift_part_add_section(secs, &nsec, SEC_POINT, 0, pointsec.data, pointsec.len, false);
	initStringInfo(&rpacksec);
	has_row_pack = indexed_table(rel, rows) && level > 0 && rows->nrows >= SIFT_TID_HASH_MIN_ROWS && sift_row_pack_build(rows, gdata.len, &rpacksec);
	if (indexed_table(rel, rows))
		tidhash = sift_tid_hash_build(rows, level, gstart, ng, has_row_pack, &tidhash_len);
	has_tid_hash = tidhash != NULL;
	has_row_pack = has_row_pack && has_tid_hash;
	if (has_tid_hash)
		sift_part_add_section(secs, &nsec, SEC_TID_HASH, 0, tidhash, tidhash_len, false);
	if (has_row_pack)
		sift_part_add_section(secs, &nsec, SEC_ROW_PACK, 0, rpacksec.data, rpacksec.len, false);
	if (rows->kll != NULL && sift_aux_kll_explicit_k(&aux, UINT16_MAX) > 0)
	{
		SiftF2KllCols kcols = *rows->kll;
		SiftF2KllBuild *kll;
		int			nsec_before = nsec;

		for (int s = 0; s < kcols.n; s++)
			kcols.k[s] = (uint16) Min(kcols.k[s], sift_aux_kll_explicit_k(&aux, kcols.k[s]));
		kll = sift_f2_kll_begin(CurrentMemoryContext, &kcols, rows->admission != NULL ? rows->tid[0] : part_gen);
		for (int s = 0; s < kcols.n; s++)
			sift_f2_kll_add_col(kll, s, &rows->cols[kcols.col[s]], rows->nrows);
		sift_f2_kll_add_section(kll, secs, &nsec);
		if (nsec > nsec_before)
			(void) sift_aux_charge(&aux, secs[nsec - 1].len);
	}
	if (marks != NULL)
		sift_part_add_section(secs, &nsec, SEC_KEY_MARKS, 0, marks, marks_len, false);
	if (stats_in)
		sift_part_add_section(secs, &nsec, SEC_COL_STATS, 0, statsec, stats_len, false);
	if (sum.mstats != NULL)
	{
		uint64		mstats_len = 0;
		void	   *mstatsec;

		for (int c = 0; dicts != NULL && c < nc; c++)
			if (dicts[c] != NULL)
				sift_mstats_set_ndv_exact(sum.mstats, c, dicts[c]->n);
		mstatsec = sift_mstats_finish(sum.mstats, (uint32) ng, (uint64) n, &mstats_len);
		sum.mstats = NULL;
		if (mstatsec != NULL && mstats_len > 0)
			sift_part_add_section(secs, &nsec, SEC_MERGEABLE_STATS, 0, mstatsec, mstats_len, false);
	}
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
	if (memory == NULL)
	{
		SiftUniqFilterBuild *uf = sift_uniq_filter_begin(rel, (uint64) n, CurrentMemoryContext);

		if (uf != NULL)
		{
			uint64		uf_len = 0;
			void	   *uf_sec;

			sift_uniq_filter_add_cols(uf, rows->cols, nc, (uint32) n);
			uf_sec = sift_uniq_filter_finish(uf, &uf_len);
			if (uf_sec != NULL && uf_len > 0)
				sift_part_add_section(secs, &nsec, SEC_UNIQUE_FILTER, 0, uf_sec, uf_len, false);
		}
	}
#endif

	in.part_id = part_id;
	in.part_gen = part_gen;
	in.level = level;
	in.ncols = nc;
	in.flags = (level == 0 ? SIFT_PART_FLAG_L0_MICRO : 0) | (sum.unfrozen ? SIFT_PART_FLAG_UNFROZEN : SIFT_PART_FLAG_ALL_VISIBLE) | (rows->nsort == 0 ? SIFT_PART_FLAG_UNKEYED : 0) | rows->part_flags |
		sift_part_zones_time_bounds(zones, ng, ng, 1, rows->time_cols, tmin, tmax);
	in.nrows = n;
	in.ngranules = ng;
	in.granule_rows = sift_f2_granule_rows();
	in.min_xid = sum.pmin;
	in.max_xid = sum.pmax;
	in.sections = secs;
	in.nsections = nsec;
	in.inline_extent_cap = -1;
	in.bulk_tail = rows->bulk_tail;
	in.admission = rows->admission;
	if (memory != NULL)
		*memory = sift_part_in_memory(rel, &in, &d);
	else
		d = sift_part_write(rel, &in);
	d.ext_flags = (marks != NULL ? SIFT_PART_EXT_KEY_MARKS : 0) | (stats_in ? SIFT_PART_EXT_COL_STATS : 0) | (has_tid_hash ? SIFT_PART_EXT_TID_HASH : 0) | (has_row_pack ? SIFT_PART_EXT_ROW_PACK : 0) | (pa != NULL ? SIFT_PART_EXT_PREAGG : 0);
	memcpy(d.key_lo, kmin, SIFT_BOUND_BYTES);
	memcpy(d.key_hi, kmax, SIFT_BOUND_BYTES);
	memcpy(d.time_min, tmin, sizeof(tmin));
	memcpy(d.time_max, tmax, sizeof(tmax));
	for (int c = 0; dicts != NULL && c < nc; c++)
		if (dicts[c] != NULL && dicts[c]->row_codes != NULL && rows->cols[c].pdict == NULL)
		{
			pfree(dicts[c]->row_codes);
			dicts[c]->row_codes = NULL;
		}
	if (codecs != NULL)
		sift_part_codecs_free(codecs);
	return d;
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
