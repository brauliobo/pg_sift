/*
 * col/f2/build/p1_codecs.c - Phase 1->2 barrier merge of worker summaries into
 * immutable SiftBuildSharedCodecs (dicts, FSST, Zstd dicts, promos, masks, preagg plan)
 * plus serialization for parallel DSM broadcast.
 *
 * check-memory: allow-allocs bounded by SIFT_P1_GLOBAL_DICT_CAP and fixed sample caps
 */
#include "postgres.h"

#include "common/hashfn.h"
#include "lib/stringinfo.h"
#include "utils/memutils.h"

#include "col/compress.h"
#include "col/f2/build/p1_int.h"
#include "core/limits.h"
#include "core/memtrack.h"

typedef struct MergeColState
{
	uint8		kind;
	uint8		hint;
	uint8		group1;
	bool		astext;
	bool		dict_overflow;
	bool		has_exc;
	bool		any_key_present;
	bool		any_key_absent;
	bool		has_int_range;
	bool		int_overflow;
	uint8		int_ndist;
	int64		int_min;
	int64		int_max;
	int64		int_seen[SIFT_P1_INT_CARD_CAP];
	uint64		non_null_count;
	uint64		total_str_bytes;
	uint64		hll[64];
	SiftP1ColSummary dict_acc;
	char	  **str_p;
	uint32	   *str_len;
	uint8	   *str_tag;
	uint32		n_str;
	uint32		str_cap;
	uint64		str_bytes;
	double	   *f8;
	uint32		n_f8;
	uint32		f8_cap;
} MergeColState;

static void
merge_int_stats(MergeColState *m, bool has_range, int64 imin, int64 imax, bool ovf, const int64 *seen, uint8 ndist)
{
	if (has_range)
	{
		if (!m->has_int_range)
		{
			m->int_min = imin;
			m->int_max = imax;
			m->has_int_range = true;
		}
		else
		{
			if (imin < m->int_min)
				m->int_min = imin;
			if (imax > m->int_max)
				m->int_max = imax;
		}
	}
	if (ovf)
		m->int_overflow = true;
	for (uint8 i = 0; !m->int_overflow && i < ndist; i++)
	{
		bool		found = false;

		for (uint8 j = 0; j < m->int_ndist && !found; j++)
			found = m->int_seen[j] == seen[i];
		if (!found)
		{
			if (m->int_ndist >= SIFT_P1_INT_CARD_CAP)
				m->int_overflow = true;
			else
				m->int_seen[m->int_ndist++] = seen[i];
		}
	}
}

static void
merge_from_local(MergeColState *mc, const SiftP1WorkerSummary *sum, uint32 str_cap, uint32 f8_cap)
{
	for (int c = 0; c < sum->ncols; c++)
	{
		const SiftP1ColSummary *cs = &sum->cols[c];
		MergeColState *m = &mc[c];
		uint8	   *dst_hll = (uint8 *) m->hll;
		const uint8 *src_hll = (const uint8 *) cs->distinct_est_hll;

		m->non_null_count += cs->non_null_count;
		m->total_str_bytes += cs->total_str_bytes;
		m->has_exc |= cs->has_exc;
		m->any_key_present |= cs->any_key_present;
		m->any_key_absent |= cs->any_key_absent;
		merge_int_stats(m, cs->has_int_range, cs->int_min, cs->int_max, cs->int_overflow, cs->int_seen, cs->int_ndist);
		for (int i = 0; i < P1_HLL_REGS; i++)
			if (src_hll[i] > dst_hll[i])
				dst_hll[i] = src_hll[i];
		if (cs->dict_overflow)
		{
			m->dict_overflow = true;
			m->dict_acc.dict_overflow = true;
			sift_p1_dict_set_free(&m->dict_acc);
		}
		else if (!m->dict_overflow && cs->dict_n > 0)
		{
			for (uint32 i = 0; i < cs->dict_n && !m->dict_acc.dict_overflow; i++)
			{
				const char *p = cs->dict_bytes.data + cs->dict_off[i];
				uint32		len = cs->dict_len[i];
				uint32		h = hash_bytes((const unsigned char *) p, (int) len);

				sift_p1_dict_set_insert(&m->dict_acc, p, len, h, cs->dict_freq[i]);
			}
			m->dict_overflow = m->dict_acc.dict_overflow;
		}
		if (cs->kind == SIFT_CELL_STR)
		{
			for (uint32 i = 0; i < cs->nsamples && m->n_str < str_cap && m->str_bytes + cs->str_samp_len[i] <= SIFT_P1_STR_SAMPLE_BYTES; i++)
			{
				uint32		len = cs->str_samp_len[i];

				m->str_p[m->n_str] = len > 0 ? memcpy(palloc(len), cs->str_samp[i], len) : "";
				m->str_len[m->n_str] = len;
				m->str_tag[m->n_str] = cs->str_samp_tag[i];
				m->n_str++;
				m->str_bytes += len;
			}
		}
		else if (cs->kind == SIFT_CELL_F8)
		{
			for (uint32 i = 0; i < cs->nsamples && m->n_f8 < f8_cap; i++)
				m->f8[m->n_f8++] = cs->f8_samp[i];
		}
	}
}

static void
merge_from_blob(MergeColState *mc, int ncols, const void *blob, Size len, uint64 *total_rows, uint32 str_cap, uint32 f8_cap)
{
	const char *p = blob;
	const char *end = p + len;
	uint32		magic = sift_p1_rd_u32(&p, end);
	uint32		nc = sift_p1_rd_u32(&p, end);

	SIFT_INVARIANT(magic == P1_SUM_MAGIC && (int) nc == ncols, "sift: corrupt p1 summary blob");
	*total_rows += sift_p1_rd_u64(&p, end);
	for (int c = 0; c < ncols; c++)
	{
		MergeColState *m = &mc[c];
		uint8		kind;
		bool		ovf;
		bool		has_exc,
					any_kp,
					any_ka,
					has_ir,
					int_ovf;
		uint8		int_nd;
		int64		imin,
					imax;
		int64		iseen[SIFT_P1_INT_CARD_CAP];
		uint64		nn,
					sb;
		uint64		hll[64];
		uint8	   *dst_hll = (uint8 *) m->hll;
		const uint8 *src_hll = (const uint8 *) hll;
		uint32		dn,
					dbytes,
					ns;

		sift_p1_rd_bytes(&p, end, &kind, 1);
		sift_p1_rd_bytes(&p, end, &ovf, 1);
		sift_p1_rd_bytes(&p, end, &has_exc, 1);
		sift_p1_rd_bytes(&p, end, &any_kp, 1);
		sift_p1_rd_bytes(&p, end, &any_ka, 1);
		sift_p1_rd_bytes(&p, end, &has_ir, 1);
		sift_p1_rd_bytes(&p, end, &int_ovf, 1);
		sift_p1_rd_bytes(&p, end, &int_nd, 1);
		SIFT_INVARIANT(int_nd <= SIFT_P1_INT_CARD_CAP, "sift: corrupt p1 int_ndist");
		imin = (int64) sift_p1_rd_u64(&p, end);
		imax = (int64) sift_p1_rd_u64(&p, end);
		if (int_nd > 0)
			sift_p1_rd_bytes(&p, end, iseen, (Size) int_nd * sizeof(int64));
		nn = sift_p1_rd_u64(&p, end);
		sb = sift_p1_rd_u64(&p, end);
		sift_p1_rd_bytes(&p, end, hll, sizeof(hll));
		m->non_null_count += nn;
		m->total_str_bytes += sb;
		m->has_exc |= has_exc;
		m->any_key_present |= any_kp;
		m->any_key_absent |= any_ka;
		merge_int_stats(m, has_ir, imin, imax, int_ovf, iseen, int_nd);
		for (int i = 0; i < P1_HLL_REGS; i++)
			if (src_hll[i] > dst_hll[i])
				dst_hll[i] = src_hll[i];
		dn = sift_p1_rd_u32(&p, end);
		dbytes = sift_p1_rd_u32(&p, end);
		if (ovf)
		{
			m->dict_overflow = true;
			m->dict_acc.dict_overflow = true;
			sift_p1_dict_set_free(&m->dict_acc);
		}
		if (dn > 0)
		{
			const char *doff_p = p;
			const char *dlen_p;
			const char *dfreq_p;
			const char *ddata;

			p += (Size) dn * sizeof(uint32);
			dlen_p = p;
			p += (Size) dn * sizeof(uint32);
			dfreq_p = p;
			p += (Size) dn * sizeof(uint64);
			ddata = p;
			p += dbytes;
			SIFT_INVARIANT(p <= end, "sift: p1 dict truncated");
			for (uint32 i = 0; i < dn && !m->dict_acc.dict_overflow; i++)
			{
				uint32		off_i,
							len_i;
				uint64		freq_i;
				uint32		h;

				memcpy(&off_i, doff_p + (Size) i * sizeof(uint32), sizeof(uint32));
				memcpy(&len_i, dlen_p + (Size) i * sizeof(uint32), sizeof(uint32));
				memcpy(&freq_i, dfreq_p + (Size) i * sizeof(uint64), sizeof(uint64));
				h = hash_bytes((const unsigned char *) (ddata + off_i), (int) len_i);
				sift_p1_dict_set_insert(&m->dict_acc, ddata + off_i, len_i, h, freq_i);
			}
			m->dict_overflow = m->dict_acc.dict_overflow;
		}
		ns = sift_p1_rd_u32(&p, end);
		if (kind == SIFT_CELL_STR)
		{
			for (uint32 i = 0; i < ns; i++)
			{
				uint32		slen = sift_p1_rd_u32(&p, end);
				uint8		stag;

				sift_p1_rd_bytes(&p, end, &stag, 1);
				SIFT_INVARIANT((Size) (end - p) >= slen, "sift: p1 sample truncated");
				if (m->n_str < str_cap && m->str_bytes + slen <= SIFT_P1_STR_SAMPLE_BYTES)
				{
					m->str_p[m->n_str] = slen > 0 ? memcpy(palloc(slen), p, slen) : "";
					m->str_len[m->n_str] = slen;
					m->str_tag[m->n_str] = stag;
					m->n_str++;
					m->str_bytes += slen;
				}
				p += slen;
			}
		}
		else if (kind == SIFT_CELL_F8 && ns > 0)
		{
			uint32		take = Min(ns, f8_cap - m->n_f8);

			if (take > 0)
			{
				memcpy(m->f8 + m->n_f8, p, (Size) take * sizeof(double));
				m->n_f8 += take;
			}
			p += (Size) ns * sizeof(double);
		}
	}
}

typedef struct DictSortIdx
{
	const char *bytes;
	const uint32 *off;
	const uint32 *len;
} DictSortIdx;

static int
dict_idx_cmp(const void *a, const void *b, void *arg)
{
	const DictSortIdx *ctx = arg;
	uint32		ia = *(const uint32 *) a;
	uint32		ib = *(const uint32 *) b;
	uint32		la = ctx->len[ia];
	uint32		lb = ctx->len[ib];
	int			m = memcmp(ctx->bytes + ctx->off[ia], ctx->bytes + ctx->off[ib], Min(la, lb));

	return m != 0 ? (m < 0 ? -1 : 1) : (la > lb) - (la < lb);
}

static void
build_dict_lookup(const SiftDictEnc *d, SiftDictLookup *lk)
{
	uint32		cap = pg_nextpower2_32(Max(d->n * 2, 16));
	uint32		mask = cap - 1;

	lk->slots = palloc((Size) cap * sizeof(int32));
	lk->mask = mask;
	memset(lk->slots, 0xFF, (Size) cap * sizeof(int32));
	for (uint32 i = 0; i < d->n; i++)
	{
		uint32		at = hash_bytes((const unsigned char *) d->p[i], (int) d->len[i]) & mask;

		while (lk->slots[at] >= 0)
			at = (at + 1) & mask;
		lk->slots[at] = (int32) i;
	}
}

static SiftDictEnc *
build_shared_dict(const MergeColState *m, SiftP1ScopeCol *scol)
{
	const SiftP1ColSummary *acc = &m->dict_acc;
	uint32		maxnd = sift_part_dict_max(m->non_null_count);
	uint32	   *order;
	DictSortIdx ctx;
	SiftDictEnc *d = NULL;
	bool		use_part_dict;

	if (m->dict_overflow || acc->dict_n == 0 ||
		acc->dict_n > SIFT_P1_GLOBAL_DICT_CAP || acc->dict_bytes.len > SIFT_P1_GLOBAL_BYTES_CAP)
		return NULL;
	order = palloc((Size) acc->dict_n * sizeof(uint32));
	for (uint32 i = 0; i < acc->dict_n; i++)
		order[i] = i;
	ctx = (DictSortIdx) {acc->dict_bytes.data, acc->dict_off, acc->dict_len};
	qsort_arg(order, acc->dict_n, sizeof(uint32), dict_idx_cmp, &ctx);
	use_part_dict = maxnd > 0 && acc->dict_n <= maxnd;
	d = palloc0(sizeof(SiftDictEnc));
	d->n = acc->dict_n;
	d->p = palloc((Size) d->n * sizeof(char *));
	d->len = palloc((Size) d->n * sizeof(uint32));
	scol->dict_n = d->n;
	scol->dict_str = (const char **) d->p;
	scol->dict_len = d->len;
	scol->dict_freq = palloc((Size) d->n * sizeof(uint64));
	for (uint32 i = 0; i < d->n; i++)
	{
		uint32		id = order[i];
		uint32		len = acc->dict_len[id];

		d->len[i] = len;
		d->p[i] = len > 0 ? memcpy(palloc(len), acc->dict_bytes.data + acc->dict_off[id], len) : "";
		scol->dict_freq[i] = acc->dict_freq[id];
	}
	pfree(order);
	if (!use_part_dict)
	{
		pfree(d);
		return NULL;
	}
	return d;
}

static void
zstd_cdict_free_cb(void *arg)
{
	sift_colz_zstd_free_cdict(arg);
}

/* A dictionary of zstd freed with cx: its callback is allocated before the dictionary, so no error between the two leaks the library's memory; *cb disowns it (arg NULL) */
static void *
cdict_in(MemoryContext cx, const void *raw, size_t len, MemoryContextCallback **cb)
{
	void	   *cdict;

	*cb = MemoryContextAllocZero(cx, sizeof(MemoryContextCallback));
	cdict = sift_colz_zstd_create_cdict(raw, len);
	if (cdict == NULL)
		return NULL;
	(*cb)->func = zstd_cdict_free_cb;
	(*cb)->arg = cdict;
	MemoryContextRegisterResetCallback(cx, *cb);
	return cdict;
}

static void
build_str_codec(SiftBuildSharedCodecs *sc, const MergeColState *m, int c, SiftCompressTier tier, int compress_alg)
{
	SiftPartCodecs *pc = sc->codecs;
	uint64		avg_len;
	SiftFsst   *t;
	uint64		fsst_est = UINT64_MAX;
	uint64		sample_bytes = 0;

	if (m->n_str < 64 || m->total_str_bytes < 4096 || m->non_null_count < 64)
		return;
	for (uint32 i = 0; i < m->n_str; i++)
		sample_bytes += m->str_len[i];
	if (sample_bytes == 0)
		return;
	avg_len = m->total_str_bytes / Max(m->non_null_count, 1);
	if (avg_len < 64)
	{
		StringInfoData table;
		uint64		coded = 0;
		uint8	   *tmp = palloc(1024);

		t = palloc(sizeof(SiftFsst));
		sift_fsst_train(t, (const char *const *) m->str_p, m->str_len, (int) m->n_str, NULL);
		for (uint32 i = 0; i < m->n_str; i++)
			coded += (uint64) sift_fsst_encode(t, m->str_p[i], m->str_len[i], tmp);
		pfree(tmp);
		initStringInfo(&table);
		sift_fsst_put_table(&table, t);
		fsst_est = (uint64) table.len + m->total_str_bytes * coded / sample_bytes;
		if (coded * 100 <= sample_bytes * 82 && fsst_est < m->total_str_bytes * 88 / 100)
		{
			pc->fsst[c] = t;
			pc->raw[c] = (uint8 *) table.data;
			pc->rawlen[c] = (uint32) table.len;
		}
		else
		{
			pfree(t);
			pfree(table.data);
		}
	}
	if (tier == SIFT_TIER_COLD_L2 && compress_alg >= 0 && compress_alg != SIFT_CC_ALG_LZ4 &&
		sift_colz_available(SIFT_CC_ALG_ZSTD) && m->total_str_bytes >= 32768)
	{
		uint32		dict_cap = (uint32) Min((uint64) sift_limit(zstd_dict_bytes, SIFT_ZSTD_DICT_MAX_BYTES), Max((uint64) SIFT_ZSTD_DICT_MIN_BYTES, m->total_str_bytes / 16));
		uint8	   *dict = palloc(dict_cap);
		StringInfoData sbuf;
		Size	   *sizes = palloc((Size) m->n_str * sizeof(Size));
		Size		zlen;

		initStringInfo(&sbuf);
		for (uint32 i = 0; i < m->n_str; i++)
		{
			sizes[i] = m->str_len[i];
			if (m->str_len[i] > 0)
				appendBinaryStringInfo(&sbuf, m->str_p[i], (int) m->str_len[i]);
		}
		zlen = sift_colz_zstd_train_dict(dict, dict_cap, sbuf.data, sizes, m->n_str);
		pfree(sbuf.data);
		pfree(sizes);
		if (zlen >= SIFT_ZSTD_DICT_MIN_BYTES)
		{
			MemoryContextCallback *cb;
			void	   *cdict = cdict_in(sc->cx, dict, zlen, &cb);

			if (cdict != NULL)
			{
				Size		bcap = sift_colz_bound(SIFT_CC_ALG_ZSTD, sample_bytes);
				char	   *bout = palloc(bcap);
				StringInfoData raw;
				Size		with_d,
							plain;

				initStringInfo(&raw);
				for (uint32 i = 0; i < m->n_str && raw.len < 16384; i++)
					if (m->str_len[i] > 0)
						appendBinaryStringInfo(&raw, m->str_p[i], (int) m->str_len[i]);
				with_d = sift_colz_compress_zdict(cdict, raw.data, (Size) raw.len, bout, bcap);
				plain = sift_colz_compress(SIFT_CC_ALG_ZSTD, SIFT_ZSTD_L2_LEVEL, raw.data, (Size) raw.len, bout, bcap);
				pfree(bout);
				pfree(raw.data);
				if (with_d > 0 && plain > 0 && with_d * 100 <= plain * 92 &&
					(fsst_est == UINT64_MAX || (zlen + m->total_str_bytes * with_d / Max((Size) raw.len, 1)) * 100 < fsst_est * 90))
				{
					pc->fsst[c] = NULL;
					pc->cdict[c] = cdict;
					pc->raw[c] = dict;
					pc->rawlen[c] = (uint32) zlen;
					pc->nentries += pc->raw[c] != NULL;
					return;
				}
				cb->arg = NULL;
				sift_colz_zstd_free_cdict(cdict);
			}
		}
		pfree(dict);
	}
	pc->nentries += pc->raw[c] != NULL;
}

static SiftDictsEntry
encode_str_dict_sec(SiftPartBuf *sec, int c, const SiftDictEnc *d, const SiftCcPolicy *pol)
{
	SiftDictsEntry ent = {.col = (uint16) c,.nchunks = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_STR, (d->n + SIFT_DICTS_CHUNK - 1) / SIFT_DICTS_CHUNK),.n = d->n,.off = sec->len};

	for (uint32 from = 0; from < d->n; from += SIFT_DICTS_CHUNK)
	{
		uint32		cnt = Min(SIFT_DICTS_CHUNK, d->n - from);
		uint32	   *off = palloc((Size) (cnt + 1) * sizeof(uint32));
		StringInfoData bytes,
					blob;
		uint32		ch[2];

		initStringInfo(&bytes);
		off[0] = 0;
		for (uint32 i = 0; i < cnt; i++)
		{
			appendBinaryStringInfo(&bytes, d->p[from + i], (int) d->len[from + i]);
			off[i + 1] = (uint32) bytes.len;
		}
		initStringInfo(&blob);
		sift_cc_encode_strs(&blob, off, bytes.data, cnt, pol, NULL);
		ch[0] = (uint32) blob.len;
		ch[1] = cnt;
		sift_part_buf_append(sec, ch, 8);
		sift_part_buf_append(sec, blob.data, (uint64) blob.len);
		sift_part_buf_pad8(sec);
		pfree(off);
		pfree(bytes.data);
		pfree(blob.data);
	}
	ent.len = sec->len - ent.off;
	return ent;
}

static void
build_dictsec(SiftBuildSharedCodecs *sc, const SiftF2Rel *f, SiftCompressTier tier)
{
	const SiftPartCodecs *pc = sc->codecs;
	int			nd = pc->nentries;
	SiftDictsEntry *ent;
	uint32		hdr[2];
	SiftCcPolicy pol;
	int			k = 0;

	for (int c = 0; c < sc->ncols; c++)
		nd += sc->dicts[c] != NULL;
	if (nd == 0)
		return;
	sift_cc_policy_tier(&pol, tier, f->spec.compress_alg);
	ent = palloc0((Size) nd * sizeof(SiftDictsEntry));
	hdr[0] = (uint32) nd;
	hdr[1] = 0;
	sift_part_buf_append(&sc->dictsec, hdr, 8);
	sift_part_buf_zero(&sc->dictsec, (uint64) nd * sizeof(SiftDictsEntry));
	for (int c = 0; c < sc->ncols; c++)
	{
		if (sc->dicts[c] != NULL)
			ent[k++] = encode_str_dict_sec(&sc->dictsec, c, sc->dicts[c], &pol);
		else if (pc->raw[c] != NULL)
		{
			SiftDictKind kind = pc->cdict[c] != NULL ? SIFT_DICT_KIND_ZSTD : SIFT_DICT_KIND_FSST;

			ent[k++] = (SiftDictsEntry) {.col = (uint16) c,.nchunks = SIFT_DICT_PACK_NC(kind, 0),
				.n = kind == SIFT_DICT_KIND_ZSTD ? pc->rawlen[c] : pc->fsst[c]->nsym,
				.off = sc->dictsec.len,.len = pc->rawlen[c]};
			sift_part_buf_append(&sc->dictsec, pc->raw[c], pc->rawlen[c]);
			sift_part_buf_pad8(&sc->dictsec);
		}
	}
	memcpy(sc->dictsec.data + 8, ent, (Size) nd * sizeof(SiftDictsEntry));
	pfree(ent);
	sc->has_dictsec = true;
}

SiftBuildSharedCodecs *
sift_p1_build_shared_codecs(const SiftF2Rel *f, SiftCompressTier tier,
							SiftP1WorkerSummary *const *local_sums,
							const void *const *blobs, const Size *blob_lens, int n)
{
	MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 p1 merge");
	MemoryContext old = MemoryContextSwitchTo(tmp);
	SiftBuildSharedCodecs *sc;
	MergeColState *mc;
	int			nc = Max(f->ncols, 1);
	uint64		total_rows = 0;
	SiftRowBuf *preagg_rb = NULL;
	MemoryContext sc_cx = sift_mem_allocset_create(old, "sift f2 shared codecs");

	mc = palloc0((Size) nc * sizeof(MergeColState));
	for (int c = 0; c < f->ncols; c++)
	{
		uint8		h = f->spec.hints != NULL ? f->spec.hints[c] : SIFT_CHINT_AUTO;

		mc[c].kind = (uint8) f->kinds[c];
		mc[c].hint = (uint8) (h & ~SIFT_CHINT_ASTEXT);
		mc[c].astext = (h & SIFT_CHINT_ASTEXT) != 0;
		mc[c].group1 = f->parent != NULL && f->parent[c] >= 0 ? (uint8) (f->parent[c] + 1) : 0;
		mc[c].dict_acc.dict_max = SIFT_P1_GLOBAL_DICT_CAP;
		mc[c].dict_acc.dict_bytes_max = SIFT_P1_GLOBAL_BYTES_CAP;
		if (mc[c].kind == SIFT_CELL_STR)
		{
			mc[c].str_cap = SIFT_P1_STR_SAMPLES;
			mc[c].str_p = palloc((Size) SIFT_P1_STR_SAMPLES * sizeof(char *));
			mc[c].str_len = palloc((Size) SIFT_P1_STR_SAMPLES * sizeof(uint32));
			mc[c].str_tag = palloc(SIFT_P1_STR_SAMPLES);
		}
		else if (mc[c].kind == SIFT_CELL_F8)
		{
			mc[c].f8_cap = SIFT_P1_F8_SAMPLES;
			mc[c].f8 = palloc((Size) SIFT_P1_F8_SAMPLES * sizeof(double));
		}
	}
	for (int i = 0; i < n; i++)
	{
		if (local_sums != NULL && local_sums[i] != NULL)
		{
			total_rows += local_sums[i]->total_rows;
			merge_from_local(mc, local_sums[i], SIFT_P1_STR_SAMPLES, SIFT_P1_F8_SAMPLES);
			if (preagg_rb == NULL && local_sums[i]->preagg_rb != NULL && local_sums[i]->preagg_rb->n > 0)
				preagg_rb = local_sums[i]->preagg_rb;
		}
		else if (blobs != NULL && blobs[i] != NULL)
			merge_from_blob(mc, f->ncols, blobs[i], blob_lens[i], &total_rows, SIFT_P1_STR_SAMPLES, SIFT_P1_F8_SAMPLES);
	}

	MemoryContextSwitchTo(sc_cx);
	sc = palloc0(sizeof(SiftBuildSharedCodecs));
	sc->cx = sc_cx;
	sc->ncols = f->ncols;
	sc->dicts = palloc0((Size) nc * sizeof(SiftDictEnc *));
	sc->dict_hash = palloc0((Size) nc * sizeof(SiftDictLookup));
	sc->promos = palloc0((Size) nc * sizeof(SiftColPromo));
	sc->codecs = palloc0(sizeof(SiftPartCodecs));
	sc->codecs->ncols = f->ncols;
	sc->codecs->fsst = palloc0((Size) nc * sizeof(SiftFsst *));
	sc->codecs->cdict = palloc0((Size) nc * sizeof(void *));
	sc->codecs->raw = palloc0((Size) nc * sizeof(uint8 *));
	sc->codecs->rawlen = palloc0((Size) nc * sizeof(uint32));
	sc->f8_codec = palloc0((Size) nc);
	sc->int_card = palloc0((Size) nc);
	sc->total_rows = total_rows;
	sc->non_null = palloc0((Size) nc * sizeof(uint64));
	sc->scope_cols = palloc0((Size) nc * sizeof(SiftP1ScopeCol));

	for (int c = 0; c < f->ncols; c++)
	{
		MergeColState *m = &mc[c];
		SiftP1ScopeCol *scol = &sc->scope_cols[c];
		uint64		ndv = sift_p1_hll_estimate(m->hll);

		if (m->kind == SIFT_CELL_INT && m->group1 == 0)
			sc->int_card[c] = m->int_overflow ? Min(Max(ndv, SIFT_P1_INT_CARD_CAP + 1), UINT8_MAX) : m->int_ndist;
		sc->non_null[c] = m->non_null_count;
		scol->dict_overflow = m->dict_overflow || (m->kind == SIFT_CELL_STR && m->hint != SIFT_CHINT_AUTO);
		scol->has_exc = m->has_exc;
		scol->any_key_present = m->any_key_present;
		scol->any_key_absent = m->any_key_absent;
		scol->has_int_range = m->has_int_range;
		scol->int_overflow = m->int_overflow;
		scol->int_ndist = m->int_ndist;
		scol->int_min = m->int_min;
		scol->int_max = m->int_max;
		if (m->int_ndist > 0)
			memcpy(scol->int_seen, m->int_seen, (Size) m->int_ndist * sizeof(int64));

		if (m->kind == SIFT_CELL_STR && m->hint == SIFT_CHINT_AUTO)
			sc->dicts[c] = build_shared_dict(m, scol);
		if (m->kind == SIFT_CELL_STR && m->astext && m->n_str >= 64 &&
			!(sc->dicts[c] != NULL && sc->dicts[c]->n <= SIFT_PAG_DIST_BM_BITS && sift_preagg_decl_distinct(f->spec.preagg_decl, c)))
		{
			SiftColIn	scol = {.kind = SIFT_CELL_STR,.s = (const char *const *) m->str_p,.slen = m->str_len,
				.tag = m->str_tag,.hint = m->hint,.astext = true,.group1 = m->group1};

			if (sift_promo_infer(&scol, (int) m->n_str, NULL, &sc->promos[c]))
			{
				sc->promos[c].col = (uint16) c;
				sc->dicts[c] = NULL;
				sc->npromo++;
			}
		}
		if (sc->dicts[c] != NULL)
			build_dict_lookup(sc->dicts[c], &sc->dict_hash[c]);
		if (m->kind == SIFT_CELL_STR && sc->dicts[c] == NULL && sc->promos[c].kind == SIFT_PROMO_NONE &&
			(m->hint == SIFT_CHINT_AUTO || m->astext))
			build_str_codec(sc, m, c, tier, f->spec.compress_alg);
		if (m->kind == SIFT_CELL_F8 && m->n_f8 >= 8)
		{
			SiftColIn	fcol = {.kind = SIFT_CELL_F8,.f = m->f8};

			sc->f8_codec[c] = sift_granule_sample_f8(&fcol, (int) m->n_f8, tier, f->spec.compress_alg);
		}
		if (c < 64 && m->group1 == 0 && !m->astext &&
			(m->kind == SIFT_CELL_INT || (m->kind == SIFT_CELL_STR && (m->hint == SIFT_CHINT_AUTO || m->hint == SIFT_CHINT_UUID))))
		{
			if (m->non_null_count >= total_rows / 2 && ndv >= m->non_null_count / 4)
				sc->point_dir_colmask |= UINT64CONST(1) << c;
			if (ndv >= 65)
				sc->skip_colmask |= UINT64CONST(1) << c;
		}
	}
	if (preagg_rb != NULL && preagg_rb->n >= 64)
	{
		SiftColIn  *cols = palloc((Size) nc * sizeof(SiftColIn));
		SiftRows	srows = sift_rowbuf_rows(preagg_rb, cols, &f->spec);
		int			gstart[2] = {0, preagg_rb->n};
		SiftDictEnc **sdicts = palloc0((Size) nc * sizeof(SiftDictEnc *));

		for (int c = 0; c < f->ncols; c++)
		{
			if (sc->dicts[c] != NULL)
			{
				uint32		nv = sift_rowbuf_values(preagg_rb, c);

				sdicts[c] = palloc0(sizeof(SiftDictEnc));
				*sdicts[c] = *sc->dicts[c];
				sdicts[c]->row_codes = palloc((Size) Max(nv, 1) * sizeof(uint32));
				sdicts[c]->nrows = (int) nv;
				for (uint32 i = 0; i < nv; i++)
					sdicts[c]->row_codes[i] = (preagg_rb->isnull[c] != NULL && preagg_rb->isnull[c][i]) ? 0
						: sift_shared_dict_code(sc, c, preagg_rb->s[c][i], preagg_rb->slen[c][i]);
			}
		}
		sc->has_preagg_plan = sift_preagg_v2_plan(&srows, (const SiftDictEnc *const *) sdicts, gstart, 1, &sc->preagg_plan);
		for (int c = 0; c < f->ncols; c++)
			if (sdicts[c] != NULL)
			{
				pfree(sdicts[c]->row_codes);
				pfree(sdicts[c]);
			}
		pfree(sdicts);
		pfree(cols);
	}
	build_dictsec(sc, f, tier);
	MemoryContextSwitchTo(old);
	sift_mem_delete_release(tmp);
	sift_mem_trim_if_free((Size) 1024 * 1024);
	return sc;
}

void *
sift_shared_codecs_serialize(const SiftBuildSharedCodecs *sc, Size *out_len)
{
	StringInfoData buf;

	initStringInfo(&buf);
	sift_p1_sb_put_u32(&buf, P1_SC_MAGIC);
	sift_p1_sb_put_u32(&buf, (uint32) sc->ncols);
	sift_p1_sb_put_u32(&buf, (uint32) sc->npromo);
	appendStringInfoChar(&buf, (char) sc->has_preagg_plan);
	appendStringInfoChar(&buf, (char) sc->has_dictsec);
	sift_p1_sb_put_u64(&buf, sc->point_dir_colmask);
	sift_p1_sb_put_u64(&buf, sc->skip_colmask);
	appendBinaryStringInfo(&buf, (const char *) sc->f8_codec, Max(sc->ncols, 1));
	appendBinaryStringInfo(&buf, (const char *) sc->int_card, Max(sc->ncols, 1));
	appendBinaryStringInfo(&buf, (const char *) sc->promos, (int) (Max(sc->ncols, 1) * sizeof(SiftColPromo)));
	if (sc->has_preagg_plan)
		appendBinaryStringInfo(&buf, (const char *) &sc->preagg_plan, sizeof(SiftPreaggPlan));
	for (int c = 0; c < sc->ncols; c++)
	{
		const SiftDictEnc *d = sc->dicts[c];

		sift_p1_sb_put_u32(&buf, d != NULL ? d->n : 0);
		if (d != NULL)
		{
			for (uint32 i = 0; i < d->n; i++)
			{
				sift_p1_sb_put_u32(&buf, d->len[i]);
				if (d->len[i] > 0)
					appendBinaryStringInfo(&buf, d->p[i], (int) d->len[i]);
			}
		}
		if (sc->codecs->fsst[c] != NULL)
		{
			appendStringInfoChar(&buf, 1);
			sift_p1_sb_put_u32(&buf, sc->codecs->rawlen[c]);
			appendBinaryStringInfo(&buf, (const char *) sc->codecs->raw[c], (int) sc->codecs->rawlen[c]);
		}
		else if (sc->codecs->cdict[c] != NULL)
		{
			appendStringInfoChar(&buf, 2);
			sift_p1_sb_put_u32(&buf, sc->codecs->rawlen[c]);
			appendBinaryStringInfo(&buf, (const char *) sc->codecs->raw[c], (int) sc->codecs->rawlen[c]);
		}
		else
			appendStringInfoChar(&buf, 0);
	}
	sift_p1_sb_put_u32(&buf, sc->has_dictsec ? (uint32) sc->dictsec.len : 0);
	if (sc->has_dictsec && sc->dictsec.len > 0)
		appendBinaryStringInfo(&buf, sc->dictsec.data, (int) sc->dictsec.len);
	*out_len = (Size) buf.len;
	return buf.data;
}

SiftBuildSharedCodecs *
sift_shared_codecs_deserialize(const SiftF2Rel *f, const void *blob, Size len)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 shared codecs");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftBuildSharedCodecs *sc = palloc0(sizeof(SiftBuildSharedCodecs));
	const char *p = blob;
	const char *end = p + len;
	uint32		magic = sift_p1_rd_u32(&p, end);
	uint32		nc = sift_p1_rd_u32(&p, end);
	int			nalloc = Max((int) nc, 1);
	uint32		dsec_len;

	SIFT_INVARIANT(magic == P1_SC_MAGIC && (int) nc == f->ncols, "sift: corrupt shared codecs blob");
	sc->cx = cx;
	sc->ncols = (int) nc;
	sc->npromo = (int) sift_p1_rd_u32(&p, end);
	sift_p1_rd_bytes(&p, end, &sc->has_preagg_plan, 1);
	sift_p1_rd_bytes(&p, end, &sc->has_dictsec, 1);
	sc->point_dir_colmask = sift_p1_rd_u64(&p, end);
	sc->skip_colmask = sift_p1_rd_u64(&p, end);
	sc->f8_codec = palloc(nalloc);
	sc->int_card = palloc(nalloc);
	sc->promos = palloc((Size) nalloc * sizeof(SiftColPromo));
	sift_p1_rd_bytes(&p, end, sc->f8_codec, nalloc);
	sift_p1_rd_bytes(&p, end, sc->int_card, nalloc);
	sift_p1_rd_bytes(&p, end, sc->promos, (Size) nalloc * sizeof(SiftColPromo));
	if (sc->has_preagg_plan)
		sift_p1_rd_bytes(&p, end, &sc->preagg_plan, sizeof(SiftPreaggPlan));
	sc->dicts = palloc0((Size) nalloc * sizeof(SiftDictEnc *));
	sc->dict_hash = palloc0((Size) nalloc * sizeof(SiftDictLookup));
	sc->codecs = palloc0(sizeof(SiftPartCodecs));
	sc->codecs->ncols = sc->ncols;
	sc->codecs->fsst = palloc0((Size) nalloc * sizeof(SiftFsst *));
	sc->codecs->cdict = palloc0((Size) nalloc * sizeof(void *));
	sc->codecs->raw = palloc0((Size) nalloc * sizeof(uint8 *));
	sc->codecs->rawlen = palloc0((Size) nalloc * sizeof(uint32));
	for (int c = 0; c < sc->ncols; c++)
	{
		uint32		dn = sift_p1_rd_u32(&p, end);
		uint8		ck;

		if (dn > 0)
		{
			SiftDictEnc *d = palloc0(sizeof(SiftDictEnc));

			d->n = dn;
			d->p = palloc((Size) dn * sizeof(char *));
			d->len = palloc((Size) dn * sizeof(uint32));
			for (uint32 i = 0; i < dn; i++)
			{
				d->len[i] = sift_p1_rd_u32(&p, end);
				SIFT_INVARIANT((Size) (end - p) >= d->len[i], "sift: shared dict truncated");
				d->p[i] = d->len[i] > 0 ? memcpy(palloc(d->len[i]), p, d->len[i]) : "";
				p += d->len[i];
			}
			sc->dicts[c] = d;
			build_dict_lookup(d, &sc->dict_hash[c]);
		}
		sift_p1_rd_bytes(&p, end, &ck, 1);
		if (ck == 1)
		{
			uint32		rl = sift_p1_rd_u32(&p, end);
			uint8	   *raw = palloc(rl);
			SiftFsst   *t = palloc(sizeof(SiftFsst));

			sift_p1_rd_bytes(&p, end, raw, rl);
			SIFT_INVARIANT(sift_fsst_read_table(t, raw, rl) == rl, "sift: shared fsst table corrupt");
			sc->codecs->fsst[c] = t;
			sc->codecs->raw[c] = raw;
			sc->codecs->rawlen[c] = rl;
			sc->codecs->nentries++;
		}
		else if (ck == 2)
		{
			uint32		rl = sift_p1_rd_u32(&p, end);
			uint8	   *raw = palloc(rl);
			MemoryContextCallback *cb;
			void	   *cdict;

			sift_p1_rd_bytes(&p, end, raw, rl);
			cdict = cdict_in(cx, raw, rl, &cb);
			if (cdict != NULL)
			{
				sc->codecs->cdict[c] = cdict;
				sc->codecs->raw[c] = raw;
				sc->codecs->rawlen[c] = rl;
				sc->codecs->nentries++;
			}
		}
	}
	dsec_len = sift_p1_rd_u32(&p, end);
	if (dsec_len > 0)
	{
		SIFT_INVARIANT((Size) (end - p) >= dsec_len, "sift: shared dictsec truncated");
		sift_part_buf_append(&sc->dictsec, p, dsec_len);
		sc->has_dictsec = true;
	}
	MemoryContextSwitchTo(old);
	return sc;
}

void
sift_shared_codecs_free(SiftBuildSharedCodecs *sc)
{
	if (sc != NULL)
		sift_mem_delete_release(sc->cx);
}

uint32
sift_shared_dict_code(const SiftBuildSharedCodecs *sc, int col, const char *s, uint32 len)
{
	const SiftDictEnc *d = sc->dicts[col];
	const SiftDictLookup *lk = &sc->dict_hash[col];

	if (lk->slots != NULL)
	{
		uint32		at = hash_bytes((const unsigned char *) s, (int) len) & lk->mask;

		while (lk->slots[at] >= 0)
		{
			uint32		id = (uint32) lk->slots[at];

			if (d->len[id] == len && (len == 0 || memcmp(d->p[id], s, len) == 0))
				return id;
			at = (at + 1) & lk->mask;
		}
	}
	return sift_dict_code(d, s, len);
}
