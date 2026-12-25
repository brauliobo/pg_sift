/*
 * col/granule/iin_keyexact.c - unit tests for SIMD ASCII case-fold, SIFT_COLOP_IIN dict/raw evaluation,
 * compressed chunk filtering for SIFT_COLOP_IIN and SIFT_COLOP_KEY_EXISTS, and decoupled SIFT_ZONE_KEY_EXACT.
 */
#include "postgres.h"

#include "lib/stringinfo.h"

#include "col/f2/f2.h"
#include "col/f2/pred/ext.h"
#include "col/f2/pred/pred.h"
#include "col/granule/filter.h"
#include "col/granule/int.h"
#include "col/like/simd.h"
#include "core/cpu.h"
#include "fixture.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static void
test_fold_ascii(void)
{
	const SiftSimdLevel orig = sift_cpu.active;
	const SiftSimdLevel levels[] = {SIFT_SIMD_SCALAR, SIFT_SIMD_AVX2};
	static const char *const inputs[] = {
		"", "a", "Z", "Az09_!@#",
		"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuvwxyz",
		"HelloWorld_ThisIsALongerStringThan32Bytes_XYZ_1234567890!",
		"caf\xc3\xa9", "plain_and_\xc4\xb0" "stanbul_end_0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ"
	};

	for (size_t li = 0; li < lengthof(levels); li++)
	{
		if (levels[li] == SIFT_SIMD_AVX2 && !(sift_cpu.flags & SIFT_CPU_AVX2))
			continue;
		sift_cpu.active = levels[li];
		sift_like_simd = sift_like_simd_for(levels[li]);
		for (size_t i = 0; i < lengthof(inputs); i++)
		{
			size_t		len = strlen(inputs[i]);
			uint8		buf[128],
						want[128];
			bool		want_hi = false,
						got_hi;

			for (size_t k = 0; k < len; k++)
			{
				uint8		b = (uint8) inputs[i][k];

				want_hi |= (b & 0x80) != 0;
				want[k] = (b >= 'A' && b <= 'Z') ? (uint8) (b | 0x20) : b;
			}
			got_hi = sift_like_fold_ascii((const uint8 *) inputs[i], buf, len);
			SIFT_CHECK(got_hi == want_hi);
			SIFT_CHECK(len == 0 || memcmp(buf, want, len) == 0);
		}
	}
	sift_cpu.active = orig;
	sift_like_simd = sift_like_simd_for(orig);
}

static void
test_iin_dict_and_raw(void)
{
	static const char *const entries[] = {
		"", "Alpha", "BETA", "Gamma", "delta", "epsilon", "ZETA", "eta",
		"theta", "IOTA", "kappa", "caf\xc3\xa9", "\xe2\x84\xaa" "elvin"
	};
	const uint32 n = lengthof(entries);
	uint32		off[lengthof(entries) + 1];
	uint8		bytes[512];
	uint32		pos = 0;

	for (uint32 i = 0; i < n; i++)
	{
		uint32		len = (uint32) strlen(entries[i]);

		off[i] = pos;
		memcpy(bytes + pos, entries[i], len);
		pos += len;
	}
	off[n] = pos;

	/* Pure ASCII literals on dictionary containing non-ASCII entries: ASCII exact, non-ASCII -> maybe */
	{
		SiftColValue vals[] = {
			{.v.s = "alpha",.len = 5},
			{.v.s = "BETA",.len = 4},	/* uppercase ASCII in RHS cannot match lower(col) */
			{.v.s = "zeta",.len = 4},
			{.v.s = "",.len = 0},
			{.v.s = "iota",.len = 4},
			{.v.s = "theta",.len = 5},
			{.v.s = "k",.len = 1},
			{.v.s = "x1",.len = 2},
			{.v.s = "x2",.len = 2},
			{.v.s = "x3",.len = 2},
		};
		SiftColPred p = {.col = 0,.op = SIFT_COLOP_IIN,.nvals = lengthof(vals),.vals = vals};
		uint64		yes[2],
					maybe[2];
		uint32		found = sift_f2_iin_dict(&p, n, off, bytes, yes, maybe);

		SIFT_CHECK(found == 7);	/* "", Alpha, ZETA, theta, IOTA + 2 non-ASCII maybe */
		SIFT_CHECK((yes[0] & ((1ULL << 0) | (1ULL << 1) | (1ULL << 6) | (1ULL << 8) | (1ULL << 9))) ==
				   ((1ULL << 0) | (1ULL << 1) | (1ULL << 6) | (1ULL << 8) | (1ULL << 9)));
		SIFT_CHECK((yes[0] & (1ULL << 2)) == 0);
		SIFT_CHECK((maybe[0] & ((1ULL << 11) | (1ULL << 12))) == ((1ULL << 11) | (1ULL << 12)));
		SIFT_CHECK((yes[0] & maybe[0]) == 0);

		SiftIinSet *set = sift_f2_iin_set_new(&p);

		SIFT_CHECK(sift_f2_iin_test(set, "ALPHA", 5) == SIFT_LIKE_YES);
		SIFT_CHECK(sift_f2_iin_test(set, "beta", 4) == SIFT_LIKE_NO);
		SIFT_CHECK(sift_f2_iin_test(set, "", 0) == SIFT_LIKE_YES);
		SIFT_CHECK(sift_f2_iin_test(set, "other", 5) == SIFT_LIKE_NO);
		SIFT_CHECK(sift_f2_iin_test(set, "caf\xc3\xa9", 5) == SIFT_LIKE_MAYBE);
		sift_f2_iin_set_free(set);
	}

	/* Pure ASCII dictionary > 4096 bytes batching */
	{
		const uint32 bn = 200;
		uint32		boff[201];
		uint8	   *bbytes = palloc(200 * 64);
		uint32		bpos = 0;

		for (uint32 i = 0; i < bn; i++)
		{
			char		tmp[64];
			int			l = sprintf(tmp, "Item_%03u_Value_%s", i, (i % 2 == 0) ? "UPPER" : "lower");

			boff[i] = bpos;
			memcpy(bbytes + bpos, tmp, (size_t) l);
			bpos += (uint32) l;
		}
		boff[bn] = bpos;
		SiftColValue vals[] = {
			{.v.s = "item_000_value_upper",.len = 20},
			{.v.s = "item_155_value_lower",.len = 20},
			{.v.s = "item_199_value_lower",.len = 20},
		};
		SiftColPred p = {.col = 0,.op = SIFT_COLOP_IIN,.nvals = lengthof(vals),.vals = vals};
		uint64		yes[4],
					maybe[4];
		uint32		found = sift_f2_iin_dict(&p, bn, boff, bbytes, yes, maybe);

		SIFT_CHECK(found == 3);
		for (uint32 w = 0; w < 4; w++)
			SIFT_CHECK(maybe[w] == 0);
		SIFT_CHECK((yes[0] & 1ULL) != 0);
		SIFT_CHECK((yes[155 >> 6] & (1ULL << (155 & 63))) != 0);
		SIFT_CHECK((yes[199 >> 6] & (1ULL << (199 & 63))) != 0);
		pfree(bbytes);
	}

	/* Non-ASCII query literal falls back cleanly for all dictionary entries */
	{
		SiftColValue vals[] = {{.v.s = "alpha",.len = 5}, {.v.s = "caf\xc3\xa9",.len = 5}};
		SiftColPred p = {.col = 0,.op = SIFT_COLOP_IIN,.nvals = 2,.vals = vals};
		uint64		yes[1],
					maybe[1];
		uint32		found = sift_f2_iin_dict(&p, n, off, bytes, yes, maybe);

		SIFT_CHECK(found == n);
		SIFT_CHECK(yes[0] == 0);
		SIFT_CHECK(maybe[0] == (UINT64CONST(1) << n) - 1);
	}
}

static void
test_dict_chunk_iin_filter(void)
{
	const int	nrows = 256;
	const char *vals_s[] = {"Alpha", "BETA", "gamma", "Delta", NULL};
	bool	   *isnull = palloc0(nrows * sizeof(bool));
	const char **s = palloc(nrows * sizeof(char *));
	uint32	   *slen = palloc0(nrows * sizeof(uint32));
	uint64	   *tid = palloc(nrows * sizeof(uint64));

	for (int r = 0; r < nrows; r++)
	{
		const char *v = vals_s[r % 5];

		tid[r] = ((uint64) 1 << 16) | (uint64) (r + 1);
		if (v == NULL)
			isnull[r] = true;
		else
		{
			s[r] = v;
			slen[r] = (uint32) strlen(v);
		}
	}
	SiftColIn	col = {.kind = SIFT_CELL_STR,.isnull = isnull,.s = s,.slen = slen};
	SiftColDef	def = {.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_STR,.type = SIFT_COLT_TEXT,.parent = -1,.path = ""};
	SiftGranuleIn gi = {.nrows = nrows,.ncols = 1,.tid = tid,.cols = &col,.tier = SIFT_TIER_WARM_L1,.all_frozen = true};
	StringInfoData rec;
	SiftGranuleDesc gd;
	SiftGranuleView gv;
	SiftColValue qvals[] = {{.v.s = "alpha",.len = 5}, {.v.s = "delta",.len = 5}};
	SiftColPred pred = {.col = 0,.op = SIFT_COLOP_IIN,.nvals = 2,.vals = qvals};
	SiftCfiltPred cp;
	uint64		mask[SIFT_CFILT_WORDS + 2];

	initStringInfo(&rec);
	gd = sift_granule_encode(&rec, &gi);
	gv = sift_granule_open(NULL, rec.data, gd.data_len, &gd);
	SIFT_CHECK((gv.hdr->chunks[1].enc & SIFT_ENC_MASK) == SIFT_CENC_DICT_CODE);

	SIFT_CHECK(sift_cfilt_compile(&cp, &def, &pred));
	SIFT_CHECK(sift_granule_filter_compressed(&gv, &cp, mask) == SIFT_CFILT_BITS);
	for (int r = 0; r < nrows; r++)
	{
		bool		want = (r % 5 == 0) || (r % 5 == 3);
		bool		got = ((mask[r >> 6] >> (r & 63)) & 1) != 0;

		SIFT_CHECK(got == want);
	}
	pfree(rec.data);
}

static void
test_key_exists_chunk_and_zone(const GranuleFixture *fx)
{
	/* Verify SIFT_COLOP_KEY_EXISTS chunk filtering on every key_leaf column of the real fixture */
	for (int g = 0; g < fx->ngranules; g++)
		for (int c = 0; c < fx->ncols; c++)
		{
			const FxRef *ref = &fx->g[g].ref[c];
			const SiftGranuleView *gv = &fx->g[g].view;
			const SiftChunkRef *cref = &gv->hdr->chunks[c + 1];
			SiftColPred pred = {.col = c,.op = SIFT_COLOP_KEY_EXISTS};
			SiftCfiltPred cp;
			uint64		mask[SIFT_CFILT_WORDS + 2];
			SiftCfiltResult res;

			if (!fx->cols[c].key_leaf || ref->n != FX_ROWS)
				continue;
			SIFT_CHECK(sift_cfilt_compile(&cp, &fx->defs[c], &pred));
			SIFT_CHECK((cref->enc & SIFT_ENC_KEY_ANY) != 0);
			res = sift_granule_filter_compressed(gv, &cp, mask);
			SIFT_CHECK(res != SIFT_CFILT_UNSUPPORTED);
			for (int r = 0; r < FX_ROWS; r++)
			{
				bool		want = sift_key_row_present(ref->isnull[r], ref->tag != NULL ? ref->tag[r] : 0);
				bool		got = res == SIFT_CFILT_ALL_TRUE ? true : res == SIFT_CFILT_ALL_FALSE ? false : ((mask[r >> 6] >> (r & 63)) & 1) != 0;

				SIFT_CHECK(got == want);
			}
		}

	/* Verify decoupled SIFT_ZONE_KEY_EXACT in sift_f2_zone_verdict */
	{
		SiftColDef	kd = {.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.type = SIFT_COLT_INT4,.parent = -1,.path = ""};
		SiftColPred kp = {.col = 0,.op = SIFT_COLOP_KEY_EXISTS};
		SiftZone	z_abs = {.flags = SIFT_ZONE_NONE | SIFT_ZONE_KEY_ALL_ABSENT | SIFT_ZONE_KEY_EXACT};
		SiftZone	z_pres = {.flags = SIFT_ZONE_NONE | SIFT_ZONE_KEY_ALL_PRESENT | SIFT_ZONE_KEY_EXACT};
		SiftZone	z_mix = {.flags = SIFT_ZONE_NONE | SIFT_ZONE_KEY_EXACT};
		SiftZone	z_legacy = {.flags = SIFT_ZONE_NONE | SIFT_ZONE_KEY_ALL_PRESENT};

		SIFT_CHECK(sift_f2_zone_verdict(&kd, &kp, &z_abs, 100, false, NULL) == Z_NONE);
		SIFT_CHECK(sift_f2_zone_verdict(&kd, &kp, &z_pres, 100, false, NULL) == Z_ALL);
		SIFT_CHECK(sift_f2_zone_verdict(&kd, &kp, &z_mix, 100, false, NULL) == Z_MAYBE);
		SIFT_CHECK(sift_f2_zone_verdict(&kd, &kp, &z_pres, 100, true, NULL) == Z_MAYBE);
		SIFT_CHECK(sift_f2_zone_verdict(&kd, &kp, &z_legacy, 100, false, NULL) == Z_MAYBE);
	}

	/* an IN whose set of constants holds every integer of the zone passes every row of it: a run of the keys of a join, out of order and with a repeat */
	{
		SiftColDef	d = {.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.type = SIFT_COLT_INT4,.parent = -1,.path = ""};
		SiftColValue vals[] = {{.v.i = 7}, {.v.i = 4}, {.v.i = 5}, {.v.i = 9}, {.v.i = 5}, {.v.i = 6}};
		SiftColPred p = {.col = 0,.op = SIFT_COLOP_IN,.nvals = lengthof(vals),.vals = vals};
		SiftZone	run = {.min = 4,.max = 7},
					gap = {.min = 4,.max = 9},
					nulls = {.min = 4,.max = 7,.nnull = 1},
					point = {.min = 9,.max = 9},
					miss = {.min = 10,.max = 12};
		SiftPredSet *ps = sift_f2_pred_sets_new(CurrentMemoryContext, 1);

		SIFT_CHECK(sift_f2_zone_verdict(&d, &p, &run, 100, false, ps) == Z_ALL);
		SIFT_CHECK(sift_f2_zone_verdict(&d, &p, &gap, 100, false, ps) == Z_MAYBE);
		SIFT_CHECK(sift_f2_zone_verdict(&d, &p, &nulls, 100, false, ps) == Z_MAYBE);
		SIFT_CHECK(sift_f2_zone_verdict(&d, &p, &point, 100, false, ps) == Z_ALL);
		SIFT_CHECK(sift_f2_zone_verdict(&d, &p, &miss, 100, false, ps) == Z_NONE);
		SIFT_CHECK(sift_f2_zone_verdict(&d, &p, &run, 100, true, ps) == Z_MAYBE);
		SIFT_CHECK(sift_f2_zone_verdict(&d, &p, &run, 100, false, NULL) == Z_MAYBE);
	}
}

int
main(void)
{
	GranuleFixture *fx;

	granule_fixture_init();
	test_fold_ascii();
	test_iin_dict_and_raw();
	test_dict_chunk_iin_filter();
	fx = granule_fixture_build(FX_CFGS, 11);
	test_key_exists_chunk_and_zone(fx);
	granule_fixture_free(fx);
	puts("test_iin_keyexact: ok");
	return 0;
}
