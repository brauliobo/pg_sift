/*
 * agg/kern/cases_sbbf.h - random cases of the slots of the granule bitmap, the dictionary pair and the split-block Bloom filter (agg/kern/sbbf.c),
 * included by agg/kern/cases.h (which has the generator and the macros it uses): akc_equiv_sbbf counts the slots of table b whose outputs differ bit for bit from those of table a on the case of
 * a seed. The filter of a case holds a random number of keys in a random number of blocks, from a nearly empty one to a saturated one, so that hits
 * and misses both occur; what the keys must give (no miss for a key in the filter) is checked against the reference of tools/aggkern/test.c.
 */
#ifndef SIFT_AGGKERN_CASES_SBBF_H
#define SIFT_AGGKERN_CASES_SBBF_H

#define AKC_SB_POOL	256

static inline int
akc_equiv_sbbf(const SiftAggKernels *a, const SiftAggKernels *b, uint64 seed, int n)
{
	Ak6cRng		rng = {seed * UINT64CONST(0xD1B54A32D192ED03) | 1},
			   *r = &rng;
	const SiftAggKernels *k[2] = {a, b};
	const uint32 nblocks = 1 + (akc_rnd(r) % 4 ? akc_rnd(r) % 40 : akc_rnd(r) % 400);
	const uint32 ninsert = akc_rnd(r) % (nblocks * 24 + 1);
	SiftSbbfBlock *blocks = AKC_ALLOC((size_t) nblocks * SIFT_SBBF_BLOCK_BYTES);
	int64	   *pool = AKC_ALLOC(AKC_SB_POOL * 8);
	uint64	   *ph = AKC_ALLOC(AKC_SB_POOL * 8);
	int			bad = 0;

	memset(blocks, 0, (size_t) nblocks * SIFT_SBBF_BLOCK_BYTES);
	for (int i = 0; i < AKC_SB_POOL; i++)
	{
		pool[i] = akc_i64(r);
		ph[i] = sift_aggk_hash1((uint64) pool[i]);
	}
	for (uint32 i = 0; i < ninsert; i++)
		sift_sbbf_insert_scalar(blocks, nblocks, ph[i % AKC_SB_POOL] ^ (i >= AKC_SB_POOL ? sift_aggk_hash1(i) : 0));
	for (uint32 i = 0; i < Min(ninsert, AKC_SB_POOL); i++)
		sift_sbbf_insert_scalar(blocks, nblocks, ph[i]);
	{
		const uint32 nh = akc_rnd(r) % 101;
		uint64	   *hs = AKC_ALLOC(nh * 8 + 1);
		bool		ok = true;
		bool		res[2][2];

		for (uint32 i = 0; i < nh; i++)
			hs[i] = akc_rnd(r) % 3 ? ph[akc_rnd(r) % AKC_SB_POOL] : akc_rnd(r);
		for (int t = 0; t < 2; t++)
		{
			res[t][0] = k[t]->sbbf_probe_any(blocks, nblocks, hs, nh);
			res[t][1] = k[t]->sbbf_probe_all(blocks, nblocks, hs, nh);
		}
		ok = res[0][0] == res[1][0] && res[0][1] == res[1][1];
		bad += !ok;
		AKC_FREE(hs);
	}
	{
		const int	nw = AK_NW(n);
		uint64	   *hv = AKC_ALLOC(n * 8 + 1);
		int64	   *kv = AKC_ALLOC(n * 8 + 1);
		uint64	   *in = akc_mask(r, n),
				   *o[2] = {AKC_ALLOC(nw * 8 + 1), AKC_ALLOC(nw * 8 + 1)};
		uint16		pc[2];
		bool		ok = true;
		int64		lo = akc_i64(r),
					hi = akc_i64(r);

		for (int i = 0; i < n; i++)
		{
			const int	p = akc_rnd(r) % AKC_SB_POOL;
			const bool	known = akc_rnd(r) % 2;

			kv[i] = known ? pool[p] : akc_i64(r);
			hv[i] = known ? ph[p] : akc_rnd(r);
		}
		AKC_BOTH(memcpy(o[t_], in, nw * 8);
			pc[t_] = k[t_]->sbbf_probe_vec_hash(blocks, nblocks, hv, o[t_], n));
		ok = pc[0] == pc[1];
		AKC_DIFF(ok, o[0], o[1], nw * 8);
		bad += !ok;
		ok = true;
		for (int pass = 0; pass < 3; pass++)
		{
			if (pass == 1)
			{
				lo = INT64_MIN;
				hi = INT64_MAX;
			}
			if (pass == 2)
			{
				const int64 t = lo;

				lo = hi;
				hi = t;
			}
			AKC_BOTH(memcpy(o[t_], in, nw * 8);
					 pc[t_] = k[t_]->sbbf_probe_vec_i64(blocks, nblocks, lo, hi, kv, o[t_], n));
			ok = ok && pc[0] == pc[1];
			AKC_DIFF(ok, o[0], o[1], nw * 8);
		}
		bad += !ok;
		AKC_FREE(hv);
		AKC_FREE(kv);
		AKC_FREE(in);
		AKC_FREE(o[0]);
		AKC_FREE(o[1]);
	}
	{
		const int	ng = akc_rnd(r) % 3 ? 1 + (int) (akc_rnd(r) % SIFT_GRAN_ROWS) : SIFT_GRAN_ROWS - (int) (akc_rnd(r) % 3);
		const int	nw = AK_NW(ng);
		uint64	   *x = akc_mask(r, ng),
				   *y = akc_mask(r, ng),
				   *d[2] = {AKC_ALLOC(nw * 8 + 1), AKC_ALLOC(nw * 8 + 1)};
		uint16		pc[2];
		bool		ok;

		AKC_BOTH(memset(d[t_], 0xA5, nw * 8);
			pc[t_] = k[t_]->mask_and_gran(d[t_], x, y, ng));
		ok = pc[0] == pc[1];
		AKC_DIFF(ok, d[0], d[1], nw * 8);
		AKC_BOTH(memcpy(d[t_], x, nw * 8);
			pc[t_] = k[t_]->mask_and_gran(d[t_], d[t_], y, ng));
		ok = ok && pc[0] == pc[1];
		AKC_DIFF(ok, d[0], d[1], nw * 8);
		bad += !ok;
		AKC_FREE(x);
		AKC_FREE(y);
		AKC_FREE(d[0]);
		AKC_FREE(d[1]);
	}
	{
		const uint32 dom1 = 1 + akc_rnd(r) % 100000;
		const uint32 null0 = (uint32) akc_rnd(r),
					null1 = akc_rnd(r) % (dom1 + 1);
		uint32	   *c0 = AKC_ALLOC(n * 4 + 1),
				   *c1 = AKC_ALLOC(n * 4 + 1),
				   *g[2] = {AKC_ALLOC(n * 4 + 1), AKC_ALLOC(n * 4 + 1)};
		uint64	   *v0 = akc_rnd(r) % 3 ? akc_mask(r, n) : NULL,
				   *v1 = akc_rnd(r) % 3 ? akc_mask(r, n) : NULL,
				   *act = akc_mask(r, n);
		uint16	   *sel = AKC_ALLOC((n + SIFT_SEL_SLACK) * 2);
		const int	nsel = sift_aggkern_scalar.mask_to_sel16(sel, act, n);
		bool		ok = true;

		for (int i = 0; i < n; i++)
		{
			c0[i] = (uint32) akc_rnd(r);
			c1[i] = akc_rnd(r) % (dom1 + 1);
		}
		for (int pass = 0; pass < 2; pass++)
		{
			AKC_BOTH(memset(g[t_], 0xA5, n * 4); k[t_]->dict_pair_gid(g[t_], c0, v0, null0, c1, v1, null1, dom1,
																	  pass ? sel : NULL, pass ? nsel : n));
			AKC_DIFF(ok, g[0], g[1], n * 4);
		}
		bad += !ok;
		AKC_FREE(c0);
		AKC_FREE(c1);
		AKC_FREE(g[0]);
		AKC_FREE(g[1]);
		if (v0)
			AKC_FREE(v0);
		if (v1)
			AKC_FREE(v1);
		AKC_FREE(act);
		AKC_FREE(sel);
	}
	AKC_FREE(blocks);
	AKC_FREE(pool);
	AKC_FREE(ph);
	return bad;
}

#endif							/* SIFT_AGGKERN_CASES_SBBF_H */
