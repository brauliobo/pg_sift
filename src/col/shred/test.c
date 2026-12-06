/*
 * col/shred/test.c - test-only SQL functions sift._test_shred* (compiled only with SIFT_TESTING, registered by the pg_sift_test
 * extension): the shredder output as rows, the recheck walk of a row, a throughput entry point, and the SIMD kernels checked against the scalar ones.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "common/pg_prng.h"
#include "fmgr.h"
#include "funcapi.h"
#include "portability/instr_time.h"
#include "utils/jsonb.h"

#include "core/simd_kern.h"
#include "col/api/predicate.h"
#include "col/shred/pg.h"

PG_FUNCTION_INFO_V1(sift_test_shred);
PG_FUNCTION_INFO_V1(sift_test_shred_count);
PG_FUNCTION_INFO_V1(sift_test_shred_payloads);
PG_FUNCTION_INFO_V1(sift_test_shred_recheck);
PG_FUNCTION_INFO_V1(sift_test_shred_summary);
PG_FUNCTION_INFO_V1(sift_test_shred_kern_rate);

static const char *const state_names[] = {"absent", "null", "value", "overflow"};

static void
render_value(StringInfo out, const SiftShred *sh, const SiftShredColDef *cd, const SiftShredVal *v)
{
	char		buf[32];

	switch (cd->type)
	{
		case SIFT_SHRED_BOOL:
			appendStringInfoString(out, v->i ? "true" : "false");
			break;
		case SIFT_SHRED_FLOAT4:
			float_to_shortest_decimal_buf((float4) v->f, buf);
			appendStringInfoString(out, buf);
			break;
		case SIFT_SHRED_FLOAT8:
			double_to_shortest_decimal_buf(v->f, buf);
			appendStringInfoString(out, buf);
			break;
		case SIFT_SHRED_TEXT:
		case SIFT_SHRED_ASTEXT:
			appendBinaryStringInfo(out, sh->doc.text + v->s.off, v->s.len);
			break;
		default:
			appendStringInfo(out, INT64_FORMAT, v->i);
	}
}

static void
put_row(ReturnSetInfo *rsi, const char *kind, const char *path, int parent, int ord, const char *key, const char *state,
		const char *val)
{
	Datum		d[7];
	bool		n[7] = {false, false, parent < 0, ord < 0, key == NULL, false, val == NULL};

	d[0] = CStringGetTextDatum(kind);
	d[1] = CStringGetTextDatum(path);
	d[2] = Int32GetDatum(parent);
	d[3] = Int32GetDatum(ord);
	d[4] = key ? CStringGetTextDatum(key) : (Datum) 0;
	d[5] = CStringGetTextDatum(state);
	d[6] = val ? CStringGetTextDatum(val) : (Datum) 0;
	tuplestore_putvalues(rsi->setResult, rsi->setDesc, d, n);
}

/*
 * sift._test_shred(doc jsonb, spec text, max_elems int4, max_bytes int4): one row per slot of every column ('col': ord = element
 * ordinal in its group, parent = ordinal of the parent element (NULL in the root group), key = member name of a map) and one per
 * list under every parent element ('list': ord = first element, val = number of elements, state = the list's state).
 */
Datum
sift_test_shred(PG_FUNCTION_ARGS)
{
	Jsonb	   *jb = PG_GETARG_JSONB_P(0);
	SiftShredSpec *spec = sift_shred_spec_parse(text_to_cstring(PG_GETARG_TEXT_PP(1)));
	SiftShredLimits lim = {PG_GETARG_INT32(2), PG_GETARG_INT32(3), 0};
	SiftShred  *sh = sift_shred_create(spec, &lim, false);
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	StringInfoData val;

	InitMaterializedSRF(fcinfo, 0);
	sift_shred_jsonb(sh, jb);
	initStringInfo(&val);
	for (int c = 0; c < spec->ncols; c++)
	{
		const SiftShredColDef *cd = &spec->cols[c];
		const SiftShredGroup *gr = &sh->doc.grp[cd->group];
		const SiftShredCol *col = &sh->doc.col[c];
		uint32	   *parent = palloc(gr->n * sizeof(uint32) + SIFT_COL_PAD);

		if (cd->group != 0)
			sift_shred_expand_parents(&sh->doc, cd->group, parent);
		for (uint32 i = 0; i < gr->n; i++)
		{
			const char *key = NULL;
			uint32		klen;

			if (spec->groups[cd->group].kind == SIFT_SHRED_MAP && gr->keyid[i] != SIFT_SHRED_NO_KEY)
			{
				const char *k = sift_cdict_str(sh->dict, gr->keyid[i], &klen);

				key = pnstrdup(k, klen);
			}
			resetStringInfo(&val);
			if (col->state[i] == SIFT_SHRED_VALUE)
				render_value(&val, sh, cd, &col->val[i]);
			put_row(rsi, "col", cd->name, cd->group ? (int) parent[i] : -1, i, key, state_names[col->state[i]],
					col->state[i] == SIFT_SHRED_VALUE ? val.data : NULL);
		}
		pfree(parent);
	}
	for (int g = 1; g < spec->ngroups; g++)
	{
		const SiftShredGroup *gr = &sh->doc.grp[g];

		for (uint32 p = 0; p < gr->pn; p++)
		{
			uint32		lo,
						hi;
			char		cnt[16];

			sift_shred_group_range(&sh->doc, g, p, &lo, &hi);
			snprintf(cnt, sizeof(cnt), "%u", hi - lo);
			put_row(rsi, "list", spec->groups[g].name, p, lo, NULL, state_names[gr->lstate[p]], cnt);
		}
	}
	/* the overflow reasons of each column, after the rows */
	for (int c = 0; c < spec->ncols; c++)
		if (sh->doc.col[c].ovf)
		{
			char		r[16];

			snprintf(r, sizeof(r), "%u", sh->doc.col[c].ovf);
			put_row(rsi, "ovf", spec->cols[c].name, -1, -1, NULL, "overflow", r);
		}
	sift_shred_free(sh);
	return (Datum) 0;
}

/*
 * sift._test_shred_payloads(doc, spec, attname): doc as the value of attribute attname of a row, shredded as col/jsonb.c shreds the attributes of a tuple; the payload of every OVERFLOW
 * slot, the jsonb a part of format major 2 keeps in the exceptions of its granules
 */
Datum
sift_test_shred_payloads(PG_FUNCTION_ARGS)
{
	Jsonb	   *jb = PG_GETARG_JSONB_P(0);
	SiftShred  *sh = sift_shred_create(sift_shred_spec_parse(text_to_cstring(PG_GETARG_TEXT_PP(1))), NULL, false);
	char	   *attname = text_to_cstring(PG_GETARG_TEXT_PP(2));
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;

	InitMaterializedSRF(fcinfo, 0);
	sh->pay_fn = sift_shred_pay_jsonb;
	sift_shred_begin(sh);
	sift_shred_enter(sh, false);
	sift_shred_in_row(sh);
	sh->ev = NULL;
	if (sift_shred_key(sh, attname, strlen(attname)) != SIFT_SHRED_SKIP)
		sift_shred_value(sh, jb);
	sift_shred_leave(sh);
	sift_shred_finish(sh);
	for (uint32 i = 0; i < sh->doc.npay; i++)
	{
		const SiftShredPay *p = &sh->doc.pay[i];
		uint32		plen;
		uint8		ptag;
		const char *pay = sift_shred_pay(&sh->doc, p->key, p->slot, &plen, &ptag);
		Datum		d[3] = {Int32GetDatum(p->key), Int64GetDatum(p->slot), PointerGetDatum(memcpy(palloc(plen), pay, plen))};
		bool		n[3] = {false, false, false};

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, d, n);
	}
	sift_shred_free(sh);
	return (Datum) 0;
}

/*
 * sift._test_shred_recheck(doc, spec, mode): doc walked again by the recheck of a row (col/shred/recheck.c) with every column read as mode says, 'cast' (a jsonb cast to the type of the
 * leaf, SRC_JSONCAST) or 'text' (the text of the scalar through the input function of the type, SRC_TEXTIO): the slot of each column of the root and the error SQL raises for the document
 */
Datum
sift_test_shred_recheck(PG_FUNCTION_ARGS)
{
	Jsonb	   *jb = PG_GETARG_JSONB_P(0);
	SiftShredSpec *spec = sift_shred_spec_parse(text_to_cstring(PG_GETARG_TEXT_PP(1)));
	char	   *mode = text_to_cstring(PG_GETARG_TEXT_PP(2));
	SiftShred  *sh = sift_shred_create(spec, NULL, false);
	SiftShredRecheck *rc = sift_shred_recheck_create(CurrentMemoryContext, spec);
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	StringInfoData val;

	if (strcmp(mode, "cast") != 0 && strcmp(mode, "text") != 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("mode is cast or text, not \"%s\"", mode)));
	memset(rc->col, strcmp(mode, "cast") == 0 ? SRC_JSONCAST : SRC_TEXTIO, spec->ncols);
	InitMaterializedSRF(fcinfo, 0);
	sift_shred_recheck_begin(rc);
	sift_shred_begin(sh);
	sift_shred_value_rc(sh, jb, rc);
	sift_shred_finish(sh);
	initStringInfo(&val);
	for (int c = 0; c < spec->ncols; c++)
	{
		const SiftShredCol *col = &sh->doc.col[c];
		Datum		d[4];
		bool		n[4] = {false, false, col->state[0] != SIFT_SHRED_VALUE, rc->err == NULL};

		resetStringInfo(&val);
		if (col->state[0] == SIFT_SHRED_VALUE)
			render_value(&val, sh, &spec->cols[c], &col->val[0]);
		d[0] = CStringGetTextDatum(spec->cols[c].name);
		d[1] = CStringGetTextDatum(state_names[col->state[0]]);
		d[2] = CStringGetTextDatum(val.data);
		d[3] = rc->err != NULL ? CStringGetTextDatum(rc->err->message) : (Datum) 0;
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, d, n);
	}
	sift_shred_free(sh);
	return (Datum) 0;
}

typedef struct CountCache
{
	char	   *spec_text;
	SiftShred  *sh;
} CountCache;

/* The number of values of one document; the shredder is kept between calls for the same spec text */
Datum
sift_test_shred_count(PG_FUNCTION_ARGS)
{
	Jsonb	   *jb = PG_GETARG_JSONB_P(0);
	char	   *spec_text = text_to_cstring(PG_GETARG_TEXT_PP(1));
	CountCache *cc = (CountCache *) fcinfo->flinfo->fn_extra;
	int64		total = 0;

	if (cc == NULL || strcmp(cc->spec_text, spec_text) != 0)
	{
		MemoryContext old = MemoryContextSwitchTo(fcinfo->flinfo->fn_mcxt);

		if (cc)
			sift_shred_free(cc->sh);
		else
			cc = palloc(sizeof(CountCache));
		cc->spec_text = pstrdup(spec_text);
		cc->sh = sift_shred_create(sift_shred_spec_parse(spec_text), NULL, false);
		fcinfo->flinfo->fn_extra = cc;
		MemoryContextSwitchTo(old);
	}
	sift_shred_jsonb(cc->sh, jb);
	for (int c = 0; c < cc->sh->spec->ncols; c++)
	{
		uint32		counts[4];

		sift_shred_kern->state_counts(cc->sh->doc.col[c].state, cc->sh->doc.grp[cc->sh->spec->cols[c].group].n, counts);
		total += counts[SIFT_SHRED_VALUE];
	}
	PG_RETURN_INT64(total);
}

/*
 * sift._test_shred_summary(doc, spec): per column the counts of the four states and the minimum and maximum of the values,
 * from the SIMD kernels of the active level (the differential test compares them with SQL aggregates).
 */
Datum
sift_test_shred_summary(PG_FUNCTION_ARGS)
{
	Jsonb	   *jb = PG_GETARG_JSONB_P(0);
	SiftShredSpec *spec = sift_shred_spec_parse(text_to_cstring(PG_GETARG_TEXT_PP(1)));
	SiftShred  *sh = sift_shred_create(spec, NULL, false);
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;

	InitMaterializedSRF(fcinfo, 0);
	sift_shred_jsonb(sh, jb);
	for (int c = 0; c < spec->ncols; c++)
	{
		const SiftShredColDef *cd = &spec->cols[c];
		const SiftShredCol *col = &sh->doc.col[c];
		uint32		n = sh->doc.grp[cd->group].n,
					counts[4];
		Datum		d[7];
		bool		nul[7] = {false, false, false, false, false, true, true};
		char		lo[40],
					hi[40];
		bool		found = false;

		sift_shred_kern->state_counts(col->state, n, counts);
		if (cd->type == SIFT_SHRED_FLOAT4 || cd->type == SIFT_SHRED_FLOAT8)
		{
			double		mn,
						mx;

			if ((found = sift_shred_kern->minmax_f64(col->state, (const double *) col->val, n, &mn, &mx)))
			{
				double_to_shortest_decimal_buf(mn, lo);
				double_to_shortest_decimal_buf(mx, hi);
			}
		}
		else if (!SIFT_SHRED_IS_TEXTUAL(cd->type))
		{
			int64		mn,
						mx;

			if ((found = sift_shred_kern->minmax_i64(col->state, (const int64 *) col->val, n, &mn, &mx)))
			{
				snprintf(lo, sizeof(lo), INT64_FORMAT, mn);
				snprintf(hi, sizeof(hi), INT64_FORMAT, mx);
			}
		}
		d[0] = CStringGetTextDatum(cd->name);
		for (int s = 0; s < 4; s++)
			d[1 + s] = Int32GetDatum(counts[s]);
		if (found)
		{
			d[5] = CStringGetTextDatum(lo);
			d[6] = CStringGetTextDatum(hi);
			nul[5] = nul[6] = false;
		}
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, d, nul);
	}
	sift_shred_free(sh);
	return (Datum) 0;
}

/* Elements per second of one kernel (state_counts, state_bits, minmax_i64, minmax_f64; expand_parents is the column table's) at the active level over n-element columns */
Datum
sift_test_shred_kern_rate(PG_FUNCTION_ARGS)
{
	char	   *name = text_to_cstring(PG_GETARG_TEXT_PP(0));
	uint32		n = PG_GETARG_INT32(1);
	int			iters = PG_GETARG_INT32(2);
	uint8	   *state;
	if (PG_GETARG_INT32(1) < 4 || iters < 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift._test_shred_kern_rate: n must be at least 4 and iters at least 0")));
	state = palloc(n + 64);
	int64	   *val = palloc(n * 8 + 64);
	uint32	   *end = palloc((n / 4 + 1) * 4),
			   *parent = palloc(n * 4 + 64);
	uint64	   *nulls = palloc(n / 8 + 16),
			   *ovf = palloc(n / 8 + 16);
	pg_prng_state rs;
	instr_time	t0,
				t1;
	uint32		counts[4],
				np = n / 4;
	int64		mn,
				mx,
				sink = 0;

	sift_shred_init();
	pg_prng_seed(&rs, 7);
	for (uint32 i = 0; i < n; i++)
	{
		state[i] = pg_prng_uint32(&rs) % 8 ? SIFT_SHRED_VALUE : pg_prng_uint32(&rs) % 4;
		val[i] = (int64) pg_prng_uint32(&rs);
	}
	for (uint32 p = 0; p < np; p++)
		end[p] = (p + 1) * 4;
	INSTR_TIME_SET_CURRENT(t0);
	for (int it = 0; it < iters; it++)
	{
		if (strcmp(name, "state_counts") == 0)
			sift_shred_kern->state_counts(state, n, counts), sink += counts[2];
		else if (strcmp(name, "state_bits") == 0)
			sift_shred_kern->state_bits(state, n, nulls, ovf), sink += nulls[0] & 1;
		else if (strcmp(name, "minmax_i64") == 0)
			sink += sift_shred_kern->minmax_i64(state, val, n, &mn, &mx);
		else if (strcmp(name, "minmax_f64") == 0)
			sink += sift_shred_kern->minmax_f64(state, (const double *) val, n, (double *) &mn, (double *) &mx);
		else if (strcmp(name, "expand_parents") == 0)
			sift_colk->expand_parents(end, np, parent), sink += parent[0];
		else
			elog(ERROR, "unknown kernel \"%s\"", name);
	}
	INSTR_TIME_SET_CURRENT(t1);
	INSTR_TIME_SUBTRACT(t1, t0);
	if (sink == -1)
		elog(NOTICE, "unreachable");
	PG_RETURN_FLOAT8((double) n * iters / Max(INSTR_TIME_GET_DOUBLE(t1), 1e-9));
}

#endif							/* SIFT_TESTING */
