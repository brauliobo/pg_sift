/* ---------------------------------------------------------------------------
 * Test 3: SIFT_SMETA_OFF64 > 4 GiB round-trip for L0_SLICE, L1, L2 (+ 32-bit compat)
 * ------------------------------------------------------------------------- */
typedef struct VirtRegion
{
	uint64		off;
	const char *data;
	uint64		len;
} VirtRegion;

typedef struct VirtSection
{
	VirtRegion	regs[8];
	uint32		nregs;
	uint64		forbid_lo[3];
	uint64		forbid_hi[3];
	uint32		nforbid;
	uint32		forbid_hits;
} VirtSection;

static void
virt_read(void *arg, uint64 off, uint64 len, void *dst)
{
	VirtSection *vs = arg;

	for (uint32 i = 0; i < vs->nforbid; i++)
		if (off < vs->forbid_hi[i] && off + len > vs->forbid_lo[i])
			vs->forbid_hits++;
	memset(dst, 0, (size_t) len);
	for (uint32 i = 0; i < vs->nregs; i++)
	{
		const VirtRegion *r = &vs->regs[i];
		uint64		a = Max(off, r->off);
		uint64		b = Min(off + len, r->off + r->len);

		if (a < b)
			memcpy((char *) dst + (a - off), r->data + (a - r->off), (size_t) (b - a));
	}
}

typedef struct Off64Sink
{
	SiftScopeWrite *out;
	const char *trigger;
	uint32		trigger_len;
	bool		jumped;
	uint64		jump_delta;
	uint64		virt_off[16];
	StringInfoData chunks[16];
	uint32		nchunks;
} Off64Sink;

static void
off64_sink_write(void *arg, const void *bytes, uint64 n)
{
	Off64Sink  *s = arg;
	uint64		at = s->out->len;

	if (n == 0)
		return;
	if (s->nchunks == 0 || s->virt_off[s->nchunks - 1] + (uint64) s->chunks[s->nchunks - 1].len != at)
	{
		SIFT_CHECK(s->nchunks < lengthof(s->chunks));
		s->virt_off[s->nchunks] = at;
		initStringInfo(&s->chunks[s->nchunks]);
		s->nchunks++;
	}
	appendBinaryStringInfo(&s->chunks[s->nchunks - 1], bytes, (int) n);
	if (!s->jumped && s->trigger != NULL && n == s->trigger_len && memcmp(bytes, s->trigger, n) == 0)
	{
		s->jumped = true;
		s->out->len += s->jump_delta;
	}
}

static void
off64_sink_free(Off64Sink *s)
{
	for (uint32 i = 0; i < s->nchunks; i++)
		pfree(s->chunks[i].data);
}

static void
test_off64_roundtrip(void)
{
	const uint64 big_jump = UINT64CONST(0x100000080);
	SiftScopeShape sh = {.nmeas = 1};
	SiftScopeCubeAcc c_all,
				c_mo,
				c_l0,
				c_excl;
	int64		mval = 777,
				eval = 333;
	int64		ts = sift_scope_month_start(2025 * 12 + 5);
	SiftScopeRows sr = {.n = 1, .time = &ts, .meas = {[0] = &mval}};
	SiftScopeRows er = {.n = 1, .time = &ts, .meas = {[0] = &eval}};
	SiftScopeMonthTable mt,
				mt_excl;
	StringInfoData l0_cube,
				l1_blk0,
				l1_blk1,
				l2_blk0,
				l2_blk1;
	SiftScopeL1Node nd0 = {0},
				nd1 = {0};
	SiftScopeL2Root rt0 = {0},
				rt1 = {0};
	SiftKeyNodeRec kn0 = {0},
				kn1 = {0};
	SiftKeyRec	recs[2];
	SiftEmit	em = {0};
	SiftScopeGranRef ref1 = {.global_granule_idx = 42, .slice_id = SIFT_SCOPE_PURE_GRANULE};
	int64		mem1 = 999;

	sift_scube_init(&c_all, sh);
	sift_scube_add_row(&c_all, &sr, 0, NULL, NULL);
	sift_scube_init(&c_mo, sh);
	sift_scube_add_row(&c_mo, &sr, 0, NULL, NULL);
	sift_scube_init(&c_l0, sh);
	sift_scube_add_row(&c_l0, &sr, 0, NULL, NULL);
	sift_scube_init(&c_excl, sh);
	sift_scube_add_row(&c_excl, &er, 0, NULL, NULL);
	sift_smonth_init(&mt);
	sift_smonth_merge_cube(&mt, sh, 2025 * 12 + 5, &c_mo, NULL);
	sift_smonth_init(&mt_excl);
	sift_smonth_merge_cube(&mt_excl, sh, 2025 * 12 + 5, &c_excl, NULL);

	initStringInfo(&l0_cube);
	sift_scube_write(&l0_cube, &c_l0);

	SiftScopeDayTable dt_excl = {0};

	/* Build 2 L1 blocks (with DUAL_EXCL on nd1) and 2 L2 blocks */
	nd0.member_lo = nd0.member_hi = mem1;
	nd1.member_lo = nd1.member_hi = mem1;
	initStringInfo(&l1_blk0);
	sift_l1_encode(&l1_blk0, &nd0, &ref1, 1, &mem1, 1, &c_all, &mt, NULL, NULL, NULL, NULL);
	initStringInfo(&l1_blk1);
	sift_l1_encode(&l1_blk1, &nd1, &ref1, 1, &mem1, 1, &c_all, &mt, NULL, &c_excl, &mt_excl, &dt_excl);

	initStringInfo(&l2_blk0);
	sift_l2_block(&l2_blk0, &rt0, &c_all, &mt);
	initStringInfo(&l2_blk1);
	sift_l2_block(&l2_blk1, &rt1, &c_all, &mt);

	memset(recs, 0, sizeof(recs));
	kn0 = (SiftKeyNodeRec) {.node = nd0, .block = l1_blk0.data, .block_len = (uint32) l1_blk0.len};
	kn1 = (SiftKeyNodeRec) {.node = nd1, .block = l1_blk1.data, .block_len = (uint32) l1_blk1.len};
	rt0.scope_key = 10;
	rt0.flags = SIFT_L2_HAS_MONTHS | SIFT_L2_SINGLE_L1;
	rt1.scope_key = 20;
	rt1.flags = SIFT_L2_HAS_MONTHS | SIFT_L2_SINGLE_L1;
	recs[0] = (SiftKeyRec) {.root = rt0, .nodes = &kn0, .nnodes = 1, .l2block = l2_blk0.data, .l2block_len = (uint32) l2_blk0.len};
	recs[1] = (SiftKeyRec) {.root = rt1, .nodes = &kn1, .nnodes = 1, .l2block = l2_blk1.data, .l2block_len = (uint32) l2_blk1.len};

	/* 3a. L1 past 4 GiB via JumpSink (+ sift_scope_node_gross_cube & O(1) lazy open) */
	{
		Off64Sink	sk = {.trigger = l1_blk0.data, .trigger_len = (uint32) l1_blk0.len, .jump_delta = big_jump};
		SiftScopeWrite out = {.append = off64_sink_write, .arg = &sk};
		SiftKeyRec	r_copy[2] = {recs[0], recs[1]};
		VirtSection vs = {0};
		SiftScopeSection obj;
		SiftScopeMeta m,
					m_lazy;
		SiftScopeL2Root got_r;
		SiftScopeL1Node got_n;
		SiftScopeGranRef got_ref[2];
		SiftScopeCubeAcc got_c;
		SiftScopeQueryNeeds q_all = {.month = SIFT_SCOPE_NO_MONTH, .unfiltered_excl = true};
		SiftScopeQueryNeeds q_mo = {.month = 2025 * 12 + 5, .unfiltered_excl = true};

		sk.out = &out;
		em = (SiftEmit) {0};
		em.hdr.flags = SIFT_SMETA_DUAL_EXCL;
		em.hdr.reserved[1] = 2;
		em.hdr.time_leaf = 1;
		em.hdr.nkeys = 2;
		em.hdr.total_granules = 100;
		sift_emit_object(NULL, &out, &em, r_copy, 2);
		SIFT_CHECKF(sk.jumped, "L1 > 4 GiB jump trigger did not fire");

		for (uint32 i = 0; i < sk.nchunks; i++)
			vs.regs[vs.nregs++] = (VirtRegion) {sk.virt_off[i], sk.chunks[i].data, (uint64) sk.chunks[i].len};
		obj = (SiftScopeSection) {.len = out.len, .read = virt_read, .arg = &vs};
		SIFT_CHECKF(sift_scope_meta_open_range(&m, &obj, 0), "OFF64 L1 object failed to open");
		SIFT_CHECKF((m.hdr.flags & (SIFT_SMETA_OFF64 | SIFT_SMETA_L1_OFF64)) == (SIFT_SMETA_OFF64 | SIFT_SMETA_L1_OFF64),
					"OFF64/L1_OFF64 flags not set for L1 > 4 GiB");
		/* Verify SIFT_SMETA_OPEN_LAZY_TOPK reads 0 bytes from L0/L1/L2 footers even on > 4 GiB summary */
		vs.forbid_lo[0] = m.l0.off + m.l0.len - 16;
		vs.forbid_hi[0] = m.l0.off + m.l0.len;
		vs.forbid_lo[1] = m.l1.off + m.l1.len - 16;
		vs.forbid_hi[1] = m.l1.off + m.l1.len;
		vs.forbid_lo[2] = m.l2.off + m.l2.len - 16;
		vs.forbid_hi[2] = m.l2.off + m.l2.len;
		vs.nforbid = 3;
		vs.forbid_hits = 0;
		SIFT_CHECKF(sift_scope_meta_open_range(&m_lazy, &obj, SIFT_SMETA_OPEN_LAZY_TOPK), "OFF64 L1 lazy open failed");
		SIFT_CHECKF(vs.forbid_hits == 0, "lazy open read %u L0/L1/L2 footer bytes on > 4 GiB summary", vs.forbid_hits);
		SIFT_CHECK(m_lazy.slices_off == m.slices_off && m_lazy.nodes_off == m.nodes_off && m_lazy.roots_off == m.roots_off);
		sift_scope_meta_close(&m_lazy);
		vs.nforbid = 0;

		SIFT_CHECK(sift_scope_l2_find(&m, 20, &got_r) != NULL);
		SIFT_CHECK(sift_scope_node_at(&m, got_r.l1_first, &got_n) != NULL);
		SIFT_CHECK(sift_scope_node_refs(&m, &got_n, got_ref) == 1 && got_ref[0].global_granule_idx == 42);
		SIFT_CHECK(sift_scope_node_has_member(&m, &got_n, 999));
		SIFT_CHECK(!sift_scope_node_has_member(&m, &got_n, 1000));
		SIFT_CHECK(sift_scope_node_cube(&m, &got_n, SIFT_SCOPE_NO_MONTH, &got_c) && got_c.leaf[0].sum == 777);
		sift_scube_free(&got_c);
		SIFT_CHECK(sift_scope_node_cube(&m, &got_n, 2025 * 12 + 5, &got_c) && got_c.leaf[0].sum == 777);
		sift_scube_free(&got_c);
		SIFT_CHECKF(sift_scope_node_gross_cube(&m, &got_n, &q_all, &got_c) && got_c.leaf[0].sum == 1110,
					"L1 > 4 GiB sift_scope_node_gross_cube all-time mismatch");
		sift_scube_free(&got_c);
		SIFT_CHECKF(sift_scope_node_gross_cube(&m, &got_n, &q_mo, &got_c) && got_c.leaf[0].sum == 1110,
					"L1 > 4 GiB sift_scope_node_gross_cube month mismatch");
		sift_scube_free(&got_c);
		sift_scope_meta_close(&m);
		off64_sink_free(&sk);
	}

	/* 3b. L2 past 4 GiB via JumpSink (+ 1-granule monthmap & lazy open) */
	{
		Off64Sink	sk = {.trigger = l2_blk0.data, .trigger_len = (uint32) l2_blk0.len, .jump_delta = big_jump};
		SiftScopeWrite out = {.append = off64_sink_write, .arg = &sk};
		SiftKeyRec	r_copy[2] = {recs[0], recs[1]};
		VirtSection vs = {0};
		SiftScopeSection obj;
		SiftScopeMeta m;
		SiftScopeL2Root got_r;
		SiftScopeCubeAcc got_c;
		SiftScopeMonthBucket bk[2];
		uint32		gr[2];

		sk.out = &out;
		em = (SiftEmit) {0};
		em.hdr.time_leaf = 1;
		em.hdr.nkeys = 2;
		em.hdr.total_granules = 100;
		sift_emit_object(NULL, &out, &em, r_copy, 2);
		SIFT_CHECKF(sk.jumped, "L2 > 4 GiB jump trigger did not fire");

		for (uint32 i = 0; i < sk.nchunks; i++)
			vs.regs[vs.nregs++] = (VirtRegion) {sk.virt_off[i], sk.chunks[i].data, (uint64) sk.chunks[i].len};
		obj = (SiftScopeSection) {.len = out.len, .read = virt_read, .arg = &vs};
		SIFT_CHECKF(sift_scope_meta_open_range(&m, &obj, 0), "OFF64 L2 object failed to open");
		SIFT_CHECKF((m.hdr.flags & SIFT_SMETA_OFF64) != 0, "OFF64 flag not set for L2 > 4 GiB");
		SIFT_CHECK(sift_scope_l2_find(&m, 20, &got_r) != NULL);
		SIFT_CHECK(sift_scope_key_cube(&m, &got_r, SIFT_SCOPE_NO_MONTH, &got_c) && got_c.leaf[0].sum == 777);
		sift_scube_free(&got_c);
		SIFT_CHECK(sift_scope_key_cube(&m, &got_r, 2025 * 12 + 5, &got_c) && got_c.leaf[0].sum == 777);
		sift_scube_free(&got_c);
		SIFT_CHECKF(sift_scope_monthmap_nmonths(&m, &got_r) == 1, "L2 > 4 GiB 1-granule monthmap_nmonths failed");
		SIFT_CHECKF(sift_scope_monthmap_buckets(&m, &got_r, bk, 2) == 1 && bk[0].month_id == 2025 * 12 + 5,
					"L2 > 4 GiB 1-granule monthmap_buckets failed");
		SIFT_CHECKF(sift_scope_monthmap_granules(&m, &got_r, 2025 * 12 + 5, gr, 2) == 1 && gr[0] == 0,
					"L2 > 4 GiB 1-granule monthmap_granules failed");
		sift_scope_meta_close(&m);
		off64_sink_free(&sk);
	}

	/* 3c. L0_SLICE past 4 GiB via VirtSection + sift_scope_slice_cube + sift_scope_merge */
	{
		const uint64 slice1_off = UINT64CONST(0x100000040);
		SiftScopeL0SliceEntry sl[2] = {
			{.global_granule_idx = 1, .row_count = 1, .cube_off = 0, .cube_len = (uint32) l0_cube.len},
			{.global_granule_idx = 2, .row_count = 1, .cube_off = (uint32) slice1_off, .cube_len = (uint32) l0_cube.len}
		};
		uint32		hi[2] = {0, (uint32) (slice1_off >> 32)};
		uint64		pool_len = slice1_off + (uint64) l0_cube.len;
		uint64		pad_len = (8 - (pool_len & 7)) & 7;
		StringInfoData tail;
		uint32		ft[2] = {2, SIFT_SEC_FOOTER_OFF64};
		VirtSection l0_vs = {0};
		SiftScopeMeta m = {0};
		SiftScopeCubeAcc got_c;

		initStringInfo(&tail);
		appendBinaryStringInfo(&tail, sl, sizeof(sl));
		appendBinaryStringInfo(&tail, hi, sizeof(hi));
		appendBinaryStringInfo(&tail, ft, sizeof(ft));
		appendBinaryStringInfo(&tail, &pool_len, sizeof(pool_len));

		l0_vs.regs[l0_vs.nregs++] = (VirtRegion) {0, l0_cube.data, (uint64) l0_cube.len};
		l0_vs.regs[l0_vs.nregs++] = (VirtRegion) {slice1_off, l0_cube.data, (uint64) l0_cube.len};
		l0_vs.regs[l0_vs.nregs++] = (VirtRegion) {pool_len + pad_len, tail.data, (uint64) tail.len};
		m.hdr.flags = SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64;
		m.hdr.nl0_slices = 2;
		m.hdr.time_leaf = -1;
		m.ntopk_rings = 1;
		m.l0_off64 = true;
		m.l0 = (SiftScopeSection) {.len = pool_len + pad_len + (uint64) tail.len, .read = virt_read, .arg = &l0_vs};
		m.slices_off = pool_len + pad_len;

		SIFT_CHECKF(sift_scope_slice_cube(&m, 0, &got_c) && got_c.leaf[0].sum == 777, "L0 slice 0 read failed");
		sift_scube_free(&got_c);
		SIFT_CHECKF(sift_scope_slice_cube(&m, 1, &got_c) && got_c.leaf[0].sum == 777, "L0 slice 1 > 4 GiB read failed");
		sift_scube_free(&got_c);

		/* Merge a source whose L0 slice sits past 4 GiB + verify peak_bytes sampling */
		{
			SiftScopeBuildSpec mspec = {.shape = sh, .time_leaf = -1, .ntopk_rings = 1, .meta_epoch = 1};
			SiftScopePairMap *mpm = make_pm_1to1(1, 1);
			SiftScopePartMapEntry mpart = {.part_gen = 1, .base_granule_idx = 0, .ngranules = 4};
			SiftScopeMergeSrc msrc = {.meta = &m};
			StringInfoData merged_out;
			SiftScopeMeta merged_m;
			uint64		merge_peak = 0;

			initStringInfo(&merged_out);
			sift_scope_merge(&(SiftScopeMergeJob) {
				.spec = &mspec, .pm = mpm, .parts = &mpart, .nparts = 1,
				.src = &msrc, .nsrc = 1, .peak_bytes = &merge_peak
			}, &merged_out);
			SIFT_CHECKF(merge_peak > 0, "sift_scope_merge peak_bytes was not sampled");
			SIFT_CHECKF(sift_scope_meta_open(&merged_m, merged_out.data, merged_out.len), "merged L0 > 4 GiB failed to open");
			SIFT_CHECKF(sift_scope_slice_cube(&merged_m, 1, &got_c) && got_c.leaf[0].sum == 777,
						"sift_scope_merge dropped L0 slice > 4 GiB");
			sift_scube_free(&got_c);
			sift_scope_meta_close(&merged_m);
			pfree(merged_out.data);
			sift_spm_free(mpm);
		}
		pfree(tail.data);
	}

	sift_scube_free(&c_all);
	sift_scube_free(&c_mo);
	sift_scube_free(&c_l0);
	sift_scube_free(&c_excl);
	sift_smonth_free(&mt);
	sift_smonth_free(&mt_excl);
	pfree(l0_cube.data);
	pfree(l1_blk0.data);
	pfree(l1_blk1.data);
	pfree(l2_blk0.data);
	pfree(l2_blk1.data);
}

/* ---------------------------------------------------------------------------
 * Test 4: Repeated retire/add compactions compact tombstones & preserve ENTITY_MONTH
 * ------------------------------------------------------------------------- */
static void
test_tombstone_compaction_and_entity_month(void)
{
	SimWorld	w = {.shape = {.nmeas = 1}, .use_runs = true};
	SiftScopePairMap *pm = make_pm_1to1(4, 1);
	SiftScopeBuildSpec spec = {0};
	SiftScopeGranSource src;
	StringInfoData cur_out;
	SiftScopeMeta m;
	SiftScopeBuild *b;
	int64		t0 = sift_scope_month_start(2025 * 12);
	int32		mo0 = sift_scope_month_of(t0);
	uint64		live_gens[2] = {1, 2};
	uint32		live_base[2] = {0, 2};
	uint64		next_gen = 3;
	bool		compacted = false;

	/* 2 initial parts x 2 granules each = 4 granules, 64+ rows per entity-month so EM is not sparse */
	for (uint32 p = 0; p < 2; p++)
		for (uint32 g = 0; g < 2; g++)
		{
			uint32		gi = sim_add_gran(&w, 128);
			SimGran    *gr = &w.grans[gi];

			for (uint32 r = 0; r < 128; r++)
			{
				gr->entities[r] = 1 + (int64) (p * 2 + g);
				gr->event_dates[r] = t0 + (r % 20) * W_DAY_USEC;
				gr->metrics[r] = 5;
			}
		}

	spec.shape = w.shape;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.flags = SIFT_SMETA_ENTITY_MONTH;
	spec.meta_epoch = 1;
	src = sim_source(&w);

	initStringInfo(&cur_out);
	b = sift_scope_build_begin(&spec, pm);
	sift_scope_build_add_part(b, 1, 2);
	sift_scope_build_add_part(b, 2, 2);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, &cur_out, NULL);
	SIFT_CHECK(sift_scope_meta_open(&m, cur_out.data, cur_out.len));
	SIFT_CHECKF((m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0, "initial build missing SIFT_SMETA_ENTITY_MONTH");

	/* Run 5 retire-1 + add-1 compaction rounds */
	for (uint32 round = 0; round < 5; round++)
	{
		uint64		retire = live_gens[round & 1];
		uint64		add_gen = next_gen++;
		SiftScopeNewPart added = {.part_gen = add_gen, .ngranules = 2};
		SiftScopePartSwap swap = {.old_gens = &retire, .nold = 1, .added = &added, .nadded = 1};
		StringInfoData next_out;
		SiftScopeMeta next_m;
		uint32		dead_parts = 0,
					live_parts = 0;
		uint64		live_grans = 0;
		SiftScopeCubeAcc em_c;

		/* Add 2 new granules replacing the retired part's entities at m.hdr.total_granules */
		w.ngrans = (uint32) m.hdr.total_granules;
		for (uint32 g = 0; g < 2; g++)
		{
			uint32		gi = sim_add_gran(&w, 128);
			SimGran    *gr = &w.grans[gi];

			for (uint32 r = 0; r < 128; r++)
			{
				gr->entities[r] = 1 + (int64) ((round & 1) * 2 + g);
				gr->event_dates[r] = t0 + (r % 20) * W_DAY_USEC;
				gr->metrics[r] = (int64) (5 + round + 1);
			}
		}
		live_gens[round & 1] = add_gen;
		live_base[round & 1] = (uint32) m.hdr.total_granules;
		spec.meta_epoch = round + 2;
		initStringInfo(&next_out);
		sift_scope_refresh_parts(&m, &spec, pm, &swap, &src, &next_out, NULL);
		SIFT_CHECK(sift_scope_meta_open(&next_m, next_out.data, next_out.len));

		/* If full tombstone compaction ran, re-align SimWorld granule indices to next_m.parts[] */
		if (next_m.hdr.total_granules < m.hdr.total_granules)
		{
			SimGran		kept[4];
			uint32		nk = 0;

			compacted = true;
			for (uint32 i = 0; i < next_m.hdr.nparts; i++)
			{
				const SiftScopePartMapEntry *pe = sift_scope_part_at(&next_m, i, &(SiftScopePartMapEntry) {0});
				uint32		slot = pe->part_gen == live_gens[0] ? 0 : 1;

				SIFT_CHECK(pe->part_gen != 0 && pe->ngranules == 2);
				for (uint32 g = 0; g < 2; g++)
				{
					kept[nk++] = w.grans[live_base[slot] + g];
					w.grans[live_base[slot] + g] = (SimGran) {0};
				}
				live_base[slot] = pe->base_granule_idx;
			}
			for (uint32 g = 0; g < w.ngrans; g++)
			{
				free(w.grans[g].entities);
				free(w.grans[g].event_dates);
				free(w.grans[g].time_null);
				free(w.grans[g].metrics);
				free(w.grans[g].excl);
				w.grans[g] = (SimGran) {0};
			}
			for (uint32 g = 0; g < nk; g++)
				w.grans[g] = kept[g];
			w.ngrans = nk;
		}

		for (uint32 i = 0; i < next_m.hdr.nparts; i++)
		{
			const SiftScopePartMapEntry *pe = sift_scope_part_at(&next_m, i, &(SiftScopePartMapEntry) {0});

			if (pe->part_gen == 0)
				dead_parts++;
			else
			{
				live_parts++;
				live_grans += pe->ngranules;
			}
		}
		SIFT_CHECKF(dead_parts <= live_parts,
					"round %u: dead_parts=%u exceeded live_parts=%u (tombstones not compacted)",
					round, dead_parts, live_parts);
		SIFT_CHECKF(next_m.hdr.total_granules <= 2 * live_grans,
					"round %u: total_granules=%llu exceeded 2*live_granules=%llu",
					round, (unsigned long long) next_m.hdr.total_granules, (unsigned long long) (2 * live_grans));
		SIFT_CHECKF((next_m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0,
					"round %u: SIFT_SMETA_ENTITY_MONTH was cleared on partial compaction", round);
		SIFT_CHECK(sift_scope_entity_month_cube(&next_m, 1 + (int64) ((round & 1) * 2), mo0, mo0, true, false, w.shape, &em_c));
		SIFT_CHECKF(em_c.row_count == 128 && em_c.leaf[0].sum == (SiftCI128) 128 * (5 + round + 1),
					"round %u: entity_month cube mismatch (rows=%llu)", round, (unsigned long long) em_c.row_count);
		sift_scube_free(&em_c);

		sift_scope_meta_close(&m);
		pfree(cur_out.data);
		cur_out = next_out;
		m = next_m;
	}

	SIFT_CHECKF(compacted, "expected tombstone compaction to fire within 5 rounds");
	sift_scope_meta_close(&m);
	pfree(cur_out.data);
	sift_spm_free(pm);
	sim_free(&w);
}

/* ---------------------------------------------------------------------------
 * Test 5: route.c periodic dedup, write_parts/delta_merge/union, n > UINT32_MAX guard
 * ------------------------------------------------------------------------- */
static void
try_route_overflow(void *arg)
{
	StringInfoData out;
	SiftScopeWrite w = {.append = rawbuf_append, .arg = arg};

	(void) out;
	sift_ent_route_write_parts(&w, NULL, (uint64) UINT32_MAX + 1, 1);
}

static void
test_route_dedup_and_guard(void)
{
	SiftHomeSet hs;
	RawBuf		dummy = {0};
	bool		ok;

	/* 5a. n > UINT32_MAX guard */
	ok = pgshim_try(try_route_overflow, &dummy);
	SIFT_CHECKF(!ok && pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED,
				"route write_parts n > UINT32_MAX did not raise ERRCODE_PROGRAM_LIMIT_EXCEEDED");
	rawbuf_free(&dummy);

	/* 5b. Periodic dedup in sift_homes_keep_part + delta_merge/union roundtrip */
	sift_homes_init(&hs, CurrentMemoryContext);
	for (uint32 rep = 0; rep < 4000; rep++)
	{
		hs.nruns = 3;
		hs.runs[0] = (SiftEntHome) {10, 100};
		hs.runs[1] = (SiftEntHome) {20, 200};
		hs.runs[2] = (SiftEntHome) {30, 100};
		sift_homes_keep_part(&hs, 1 + (rep % 2));
	}
	/* 3 entities x 2 part_gens = 6 unique triples; periodic dedup must keep array bounded << 12000 */
	SIFT_CHECKF(hs.npart_recs <= 4096,
				"sift_homes_keep_part did not periodically dedup (npart_recs=%llu for 6 unique triples)",
				(unsigned long long) hs.npart_recs);

	{
		RawBuf		rb1 = {0},
					rb2 = {0},
					rbm = {0},
					rbu = {0};
		SiftScopeWrite w1 = {.append = rawbuf_append, .arg = &rb1};
		SiftScopeWrite w2 = {.append = rawbuf_append, .arg = &rb2};
		SiftScopeWrite wm = {.append = rawbuf_append, .arg = &rbm};
		SiftScopeWrite wu = {.append = rawbuf_append, .arg = &rbu};
		SiftEntRoutePartRec extra[2] = {{20, 200, 3}, {40, 400, 3}};
		SiftScopeSection s1,
					s2,
					sm,
					su;
		SiftScopeMeta m = {0};
		int64		homes[4];
		uint32		nh = 0;
		uint64		retire = 1;

		sift_ent_route_write_parts(&w1, hs.part_recs, hs.npart_recs, 2);
		sift_ent_route_write_parts(&w2, extra, 2, 3);
		s1 = (SiftScopeSection) {.p = rb1.data, .len = rb1.len};
		s2 = (SiftScopeSection) {.p = rb2.data, .len = rb2.len};
		sift_ent_route_delta_merge(&wm, &s1, &s2, &retire, 1, 3);
		sm = (SiftScopeSection) {.p = rbm.data, .len = rbm.len};
		SIFT_CHECK(sift_ent_route_check(&sm));
		m.ent_route = sm;
		SIFT_CHECK(sift_scope_ent_route(&m, 10, homes, 4, &nh) == SIFT_ROUTE_PURE && homes[0] == 100);
		SIFT_CHECK(sift_scope_ent_route(&m, 40, homes, 4, &nh) == SIFT_ROUTE_PURE && homes[0] == 400);

		{
			SiftScopeSection secs[2] = {s1, s2};

			sift_ent_route_union(&wu, secs, 2, 3);
			su = (SiftScopeSection) {.p = rbu.data, .len = rbu.len};
			SIFT_CHECK(sift_ent_route_check(&su));
			m.ent_route = su;
			SIFT_CHECK(sift_scope_ent_route(&m, 30, homes, 4, &nh) == SIFT_ROUTE_PURE && homes[0] == 100);
			SIFT_CHECK(sift_scope_ent_route(&m, 40, homes, 4, &nh) == SIFT_ROUTE_PURE && homes[0] == 400);
		}
		rawbuf_free(&rb1);
		rawbuf_free(&rb2);
		rawbuf_free(&rbm);
		rawbuf_free(&rbu);
	}
	if (hs.runs)
		pfree(hs.runs);
	if (hs.homes)
		pfree(hs.homes);
	if (hs.part_recs)
		pfree(hs.part_recs);
}

/* ---------------------------------------------------------------------------
 * Test 4b: Incremental O(retired) EM maintenance keeps the rows of NULL time
 * ------------------------------------------------------------------------- */
static void
test_em_incremental_and_null_time(void)
{
	SimWorld	w = {.shape = {.nmeas = 1}, .use_runs = true};
	SiftScopePairMap *pm = make_pm_1to1(8, 1);
	SiftScopeBuildSpec spec = {.shape = {.nmeas = 1}, .member_leaf = 0, .time_leaf = 1, .ntopk_rings = 1, .flags = SIFT_SMETA_ENTITY_MONTH, .meta_epoch = 1};
	SiftScopeGranSource src = sim_source(&w);
	StringInfoData base_out,
				ref_out;
	SiftScopeMeta m,
				m2;
	SiftScopeBuild *b;
	int64		t0 = sift_scope_month_start(2025 * 12);
	int32		mo0 = sift_scope_month_of(t0);
	SiftScopeCubeAcc c;
	/* 4 parts x 2 granules = 8 granules:
	 *   Part 1 (g 0..1): entities 1, 2 (untouched)
	 *   Part 2 (g 2..3): entities 3, 4 (untouched)
	 *   Part 3 (g 4..5): entity 5 (every other row without a time, the rest mo0), entity 6 (mo0)
	 *   Part 4 (g 6..7): entity 5 (mo0) + entity 6 (mo0) + entity 7 (mo0) -> retired! */
	const int64 ent_for_g[8] = {1, 2, 3, 4, 5, 6, 5, 6};

	for (uint32 g = 0; g < 8; g++)
	{
		uint32		gi = sim_add_gran(&w, 128);
		SimGran    *gr = &w.grans[gi];

		for (uint32 r = 0; r < 128; r++)
		{
			gr->entities[r] = (g == 7 && r >= 64) ? 7 : ent_for_g[g];
			gr->event_dates[r] = t0 + (r % 20) * W_DAY_USEC;
			gr->time_null[r] = g == 4 && r % 2 == 0;
			gr->metrics[r] = (int64) (g + 1);
		}
	}
	initStringInfo(&base_out);
	b = sift_scope_build_begin(&spec, pm);
	for (uint32 p = 0; p < 4; p++)
		sift_scope_build_add_part(b, p + 1, 2);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, &base_out, NULL);
	SIFT_CHECK(sift_scope_meta_open(&m, base_out.data, base_out.len));
	SIFT_CHECK((m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0);

	/* Retire Part 4 (gen 4), add Part 5 (1 granule: entity 6 with 64 rows * 10; entity 5 & 7 removed from Part 4) */
	{
		uint32		gi = sim_add_gran(&w, 64);
		SimGran    *gr = &w.grans[gi];
		uint64		retire = 4;
		SiftScopeNewPart added = {.part_gen = 5, .ngranules = 1};
		SiftScopePartSwap swap = {.old_gens = &retire, .nold = 1, .added = &added, .nadded = 1};

		for (uint32 r = 0; r < 64; r++)
		{
			gr->entities[r] = 6;
			gr->event_dates[r] = t0 + (r % 15) * W_DAY_USEC;
			gr->metrics[r] = 10;
		}
		memset(w.gran_reads, 0, sizeof(uint32) * w.ngrans);
		spec.meta_epoch = 2;
		initStringInfo(&ref_out);
		sift_scope_refresh_parts(&m, &spec, pm, &swap, &src, &ref_out, NULL);
		SIFT_CHECK(sift_scope_meta_open(&m2, ref_out.data, ref_out.len));
		SIFT_CHECK((m2.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0);
		/* Untouched Parts 1 & 2 (granules 0..3) MUST NOT be scanned! */
		SIFT_CHECKF(w.gran_reads[0] == 0 && w.gran_reads[1] == 0 && w.gran_reads[2] == 0 && w.gran_reads[3] == 0,
					"untouched parts scanned during partial compaction EM maintenance: %u,%u,%u,%u",
					w.gran_reads[0], w.gran_reads[1], w.gran_reads[2], w.gran_reads[3]);
		/* Untouched entities 1..4 preserved verbatim */
		for (uint32 e = 1; e <= 4; e++)
		{
			SIFT_CHECK(sift_scope_entity_month_cube(&m2, e, mo0, mo0, true, false, w.shape, &c));
			SIFT_CHECK(c.row_count == 128 && c.leaf[0].sum == (SiftCI128) 128 * e);
			sift_scube_free(&c);
		}
		/* Entity 5: only g4 remains, its 64 rows of NULL time under SIFT_SCOPE_NO_MONTH beside its 64 rows of mo0 */
		SIFT_CHECK(sift_scope_entity_month_cube(&m2, 5, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_NO_MONTH, true, false, w.shape, &c));
		SIFT_CHECKF(c.row_count == 128 && c.leaf[0].sum == 640, "entity 5 EM rows=%llu sum=%lld expected 128/640",
					(unsigned long long) c.row_count, (long long) c.leaf[0].sum);
		sift_scube_free(&c);
		SIFT_CHECK(sift_scope_entity_month_cube(&m2, 5, mo0, mo0, true, false, w.shape, &c));
		SIFT_CHECKF(c.row_count == 64, "entity 5 mo0 rows=%llu expected 64", (unsigned long long) c.row_count);
		sift_scube_free(&c);
		/* Entity 6: Part 3 (g5: 128 * 6 = 768) + Part 5 (64 * 10 = 640) = 1408 */
		SIFT_CHECK(sift_scope_entity_month_cube(&m2, 6, mo0, mo0, true, false, w.shape, &c));
		SIFT_CHECKF(c.row_count == 192 && c.leaf[0].sum == 1408, "entity 6 EM sum=%lld expected 1408", (long long) c.leaf[0].sum);
		sift_scube_free(&c);
		/* Entity 7: retired completely */
		SIFT_CHECK(!sift_scope_entity_month_cube(&m2, 7, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_NO_MONTH, true, false, w.shape, &c));
		sift_scope_meta_close(&m2);
		pfree(ref_out.data);
	}
	sift_scope_meta_close(&m);
	pfree(base_out.data);
	sift_spm_free(pm);
	sim_free(&w);
}
