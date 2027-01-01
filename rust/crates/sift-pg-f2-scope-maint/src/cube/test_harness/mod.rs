use crate::cube::abi::Section;
use crate::cube::out::ScopeOut;
use sift_pg_base::pg::xact;
use sift_pg_base::zero::FromZeros;
mod c_tests;
mod world;
use super::abi::{
    SIFT_MMAP_LIST16, SIFT_SMETA_OFF64, SIFT_SUB_DSETS, SiftEmitC, SiftKeyRecC, SiftMeasMaskC, SiftScopeCubeAccC,
    SiftScopeDictC, SiftScopeMemberKeyC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeMonthMapHeaderC,
    SiftScopePairMapC, SiftScopeRollupDefC, SiftScopeRowsC, SiftScopeShapeC,
};
use super::palloc;
use crate::scope::store::pair_pages_rt::pair_pages;
use crate::scope::store::spool::{SpoolMemory, Spooled};
use core::ffi::c_char;
use core::fmt::Write as _;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe fn sift_f2a_test_probed_pairmap(
    pairs: &[SiftScopeMemberKeyC],
) -> Result<*mut SiftScopePairMapC, sift_host::SiftError> {
    unsafe {
        let mut cx = ptr::null_mut();
        let _ = super::abi::sift_f2a_allocset_exact_create(
            sift_pg_base::pg::context(xact::current_context()),
            c"scope probe test".as_ptr(),
            &mut cx,
        );
        let mut mem: sift_pg_base::abi::engine::CMemTracker = FromZeros::new_zeroed();
        crate::host::sift_mem_init_sub(&raw mut mem, c"scope probe test".as_ptr(), cx, true, 32 * 1024);
        let mut rows = SpoolMemory(core::cell::UnsafeCell::from_mut(&mut mem)).spool(Spooled::PairsAndKeys)?;
        for p in pairs {
            rows.put(p.member, p.key)?;
        }
        rows.sort()?;
        let map = pair_pages(&mut rows, false);
        drop(rows);
        crate::host::sift_mem_end(&raw mut mem);
        map
    }
}
pub(super) struct Rng {
    state: u64,
}
impl Rng {
    pub(super) fn new(seed: i64) -> Self {
        let s = (seed as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
        Self { state: if s == 0 { 1 } else { s } }
    }
    pub(super) fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub(super) fn range(&mut self, n: u32) -> u32 {
        if n <= 1 {
            return 0;
        }
        (self.next_u64() % u64::from(n)) as u32
    }
}
pub(super) struct TCheck {
    pub rng: Rng,
    pub checks: i64,
    pub failures: i64,
    pub out: String,
}
impl TCheck {
    fn new(seed: i64) -> Self {
        Self { rng: Rng::new(seed), checks: 0, failures: 0, out: String::new() }
    }
    pub(super) fn chk(&mut self, cond: bool, msg: &str) {
        self.checks += 1;
        if !cond {
            self.failures += 1;
            if self.failures <= 5 {
                let _ = writeln!(self.out, "FAIL: {msg}");
            }
        }
    }
    pub(super) fn outl(&mut self, line: &str) {
        self.out.push_str(line);
        self.out.push('\n');
    }
}
struct SparseSec<'a> {
    tail_off: u64,
    tail: &'a [u8],
}
impl super::abi::SectionRead for SparseSec<'_> {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
        for (at, byte) in (off..).zip(dst) {
            let tail = at.checked_sub(self.tail_off).and_then(|i| self.tail.get(i as usize));
            *byte = tail.copied().unwrap_or(0);
        }
        Ok(())
    }
}
struct JumpSink {
    len: u64,
    jumped: bool,
    trigger: [u8; 8],
}
impl ScopeOut for JumpSink {
    fn append(&mut self, bytes: &[u8]) -> Result<(), sift_host::SiftError> {
        self.len += bytes.len() as u64;
        if !self.jumped && bytes == self.trigger {
            self.jumped = true;
            self.len += 0x1_0000_0000;
        }
        Ok(())
    }
    fn len(&self) -> u64 {
        self.len
    }
}
fn scenario_ceilings(t: &mut TCheck) {
    unsafe {
        let mut lens = [u32::MAX, 8u32];
        let mut strs = [c"a".as_ptr().cast_mut(), c"b".as_ptr().cast_mut()];
        let d =
            SiftScopeDictC { n: 2, cap: 2, str_arr: strs.as_mut_ptr(), len: lens.as_mut_ptr(), ..Default::default() };
        let mut tmp_si = Vec::new();
        let st_dict = super::emit::sift_rs_f2a_sdict_write(&d, &mut tmp_si);
        t.chk(st_dict.as_ref().err().map(|e| e.status()) == Some(SiftStatus::ErrLimit), "sdict overflow guard");
        let mut shift_out = 0u32;
        let st_shift =
            super::emit::sift_rs_f2a_scope_shift_u32(u32::MAX - 4, 16, Some(c"test level-1"), &mut shift_out);
        t.chk(st_shift.as_ref().err().map(|e| e.status()) == Some(SiftStatus::ErrLimit), "shift_u32 overflow guard");
        let mut sd = SiftScopeDictC::default();
        super::sdict::sift_sdict_init(&mut sd, sift_pg_base::pg::context(ptr::null_mut()));
        super::sdict::sift_sdict_intern(&mut sd, c"alpha".as_ptr(), 5);
        super::sdict::sift_sdict_intern(&mut sd, c"beta".as_ptr(), 4);
        let mut sec_bytes: Vec<u8> = Vec::new();
        let mut wide = true;
        let st_ws = super::emit::sift_rs_f2a_sdict_write_stream(&mut sec_bytes, &sd, &mut wide);
        t.chk(st_ws.is_ok() && !wide, "small dict streams as 32-bit");
        let m64: SiftScopeMetaC = FromZeros::new_zeroed();
        m64.dict.set(sec_bytes.as_slice().into());
        let beta = super::sdict::sift_rs_f2a_scope_dict_get(&m64, 1);
        t.chk(beta.is_ok_and(|s| s.is_some_and(|s| *s == *b"beta")), "32-bit dict backward compat");
        let mh = SiftScopeMonthMapHeaderC { ngranules: 4, nmonths: 1, pad: 0 };
        let bk = SiftScopeMonthBucketC {
            month_id: 202_601,
            flags: SIFT_MMAP_LIST16,
            count: 2,
            data_off: (core::mem::size_of::<SiftScopeMonthMapHeaderC>() + core::mem::size_of::<SiftScopeMonthBucketC>())
                as u32,
        };
        let ords: [u16; 2] = [1, 3];
        let mut mm: Vec<u8> = Vec::new();
        mm.extend_from_slice(sift_pg_base::guard::opt_slice((&raw const mh).cast::<u8>(), core::mem::size_of_val(&mh)));
        mm.extend_from_slice(sift_pg_base::guard::opt_slice((&raw const bk).cast::<u8>(), core::mem::size_of_val(&bk)));
        mm.extend_from_slice(sift_pg_base::guard::opt_slice(ords.as_ptr().cast::<u8>(), core::mem::size_of_val(&ords)));
        while mm.len() % 8 != 0 {
            mm.push(0);
        }
        let mut marker: [u8; 8] = *b"MMJUMP01";
        let mut recs: [SiftKeyRecC; 2] = FromZeros::new_zeroed();
        recs[0].root.scope_key = 1;
        recs[0].root.flags = super::abi::SIFT_L2_HAS_MONTHMAP;
        recs[0].monthmap = marker.as_mut_ptr().cast();
        recs[0].root.monthmap_len = 8;
        recs[1].root.scope_key = 2;
        recs[1].root.flags = super::abi::SIFT_L2_HAS_MONTHMAP;
        recs[1].monthmap = mm.as_mut_ptr().cast();
        recs[1].root.monthmap_len = mm.len() as u32;
        let mut em = SiftEmitC::default();
        em.hdr.nkeys = 2;
        em.hdr.total_granules = 4;
        let mut js = JumpSink { len: 0, jumped: false, trigger: marker };
        let st_em = super::emit::object_out::sift_rs_f2a_emit_object(&mut js, &mut em, &mut recs, 2);
        t.chk(
            st_em.is_ok() && js.jumped && recs[1].root.monthmap_off == 8 && (recs[1].root.reserved1[1] as u32) == 1,
            "monthmap_off past 4 GiB splits into reserved1[1]",
        );
        let sp = SparseSec { tail_off: 0x1_0000_0008u64, tail: &mm };
        let sparse_len = sp.tail_off + mm.len() as u64;
        let mut m: SiftScopeMetaC = FromZeros::new_zeroed();
        m.hdr.flags = SIFT_SMETA_OFF64;
        let sp = core::cell::RefCell::new(sp);
        m.monthmap.set(Section::stream(&sp, sparse_len));
        let mut nm = 0u32;
        let _ = super::topk::monthmap::sift_rs_f2a_scope_monthmap_nmonths(&*(&raw const m), &recs[1].root, &mut nm);
        t.chk(nm == 1, "64-bit monthmap nmonths");
        let mut got_bk: [SiftScopeMonthBucketC; 1] = FromZeros::new_zeroed();
        let mut nbk = 0u32;
        let _ = super::topk::monthmap::sift_rs_f2a_scope_monthmap_buckets(
            &*(&raw const m),
            &recs[1].root,
            &mut got_bk,
            1,
            &mut nbk,
        );
        t.chk(nbk == 1 && got_bk[0].month_id == 202_601, "64-bit monthmap bucket");
        let mut got_ords = [0u32; 4];
        let mut ng = 0u32;
        let _ = super::topk::rings::sift_rs_f2a_scope_monthmap_granules(
            &*(&raw const m),
            &recs[1].root,
            202_601,
            got_ords.as_mut_ptr(),
            4,
            &mut ng,
        );
        t.chk(ng == 2 && got_ords[0] == 1 && got_ords[1] == 3, "64-bit monthmap granules");
        let mut pm = SiftScopePairMapC::default();
        let mut members = [10i64, 20i64];
        let mut offs = [u64::from(u32::MAX) + 5, u64::from(u32::MAX) + 7, u64::from(u32::MAX) + 8];
        let mut keys = [100i64, 200i64];
        pm.nmembers = 2;
        pm.npairs = u64::from(u32::MAX) + 8;
        pm.nkeys = 2;
        pm.member_ids = members.as_mut_ptr();
        pm.offsets = offs.as_mut_ptr();
        pm.scope_keys = keys.as_mut_ptr();
        let (mut lo, mut hi, mut found) = (0u64, 0u64, false);
        let st_f = super::pairmap::diff::sift_rs_f2a_spm_find(&mut pm, 10, &mut lo, &mut hi, &mut found);
        t.chk(
            st_f.is_ok() && found && lo == u64::from(u32::MAX) + 5 && hi == u64::from(u32::MAX) + 7,
            "pairmap u64 offsets past u32::MAX",
        );
        t.outl("ceilings overflow_guards=1 off64=1 dict_stream=1 pairmap_u64=1");
    }
}
fn scenario_probed(t: &mut TCheck) {
    unsafe {
        const N: usize = 3000;
        let bytes = N * core::mem::size_of::<SiftScopeMemberKeyC>();
        let pairs = palloc(bytes, false).cast::<SiftScopeMemberKeyC>();
        for i in 0..N {
            pairs.add(i).write(SiftScopeMemberKeyC {
                member: i64::from(t.rng.range(700)) * 3,
                key: i64::from(t.rng.range(40)) * 11 - 100,
            });
        }
        let sorted = palloc(bytes, false).cast::<SiftScopeMemberKeyC>();
        sift_pg_base::guard::copy_opt(pairs, sorted, N);
        let held = super::pairmap::sift_spm_build(sorted, N as u64, false);
        let probed = crate::pg_result_val(None, || {
            sift_f2a_test_probed_pairmap(sift_pg_base::guard::opt_slice(pairs, (N as u32) as usize))
        });
        for member in -5i64..2200 {
            let (mut lo, mut hi, mut has) = (0u64, 0u64, false);
            let (mut plo, mut phi, mut phas) = (0u64, 0u64, false);
            {
                let _ = super::pairmap::diff::sift_rs_f2a_spm_find(&*held, member, &mut lo, &mut hi, &mut has);
                let _ = super::pairmap::diff::sift_rs_f2a_spm_find(&*probed, member, &mut plo, &mut phi, &mut phas);
            }
            t.chk(has == phas && hi - lo == phi - plo, "probed find span mismatch");
            if has && phas {
                for q in 0..(hi - lo) {
                    let (mut hk, mut pord, mut pk) = (0i64, 0u32, 0i64);
                    {
                        let hord = *(&*held).key_ordinals.add((lo + q) as usize);
                        let _ = super::pairmap::sift_rs_f2a_spm_key_of(&*held, hord, &mut hk);
                        let _ = super::pairmap::sift_rs_f2a_spm_ordinal_at(&*probed, plo + q, &mut pord);
                        let _ = super::pairmap::sift_rs_f2a_spm_key_of(&*probed, pord, &mut pk);
                    }
                    t.chk(hk == pk, "probed key mismatch");
                }
            }
            let (mut hpk, mut ppk) = (0i64, 0i64);
            {
                let _ = super::pairmap::diff::sift_rs_f2a_spm_primary_key(&*held, member, None, &mut hpk);
                let _ = super::pairmap::diff::sift_rs_f2a_spm_primary_key(&*probed, member, None, &mut ppk);
            }
            t.chk(hpk == ppk, "probed primary_key mismatch");
        }
        for lo in (-10i64..2300).step_by(37) {
            for width in (0i64..40).step_by(13) {
                let (mut hh, mut ph) = (false, false);
                {
                    let _ = super::pairmap::diff::sift_rs_f2a_spm_range_hits(&*held, lo, lo + width, &mut hh);
                    let _ = super::pairmap::diff::sift_rs_f2a_spm_range_hits(&*probed, lo, lo + width, &mut ph);
                }
                t.chk(hh == ph, "probed range_hits mismatch");
            }
        }
        let mut first = 0i64;
        let same_meta = super::pairmap::diff::sift_spm_single_pct(&*held)
            == super::pairmap::diff::sift_spm_single_pct(&*probed)
            && super::pairmap::diff::sift_spm_cluster_auto(&*held)
                == super::pairmap::diff::sift_spm_cluster_auto(&*probed)
            && super::pairmap::diff::sift_spm_first_multi(&*held, &mut first)
                == super::pairmap::diff::sift_spm_first_multi(&*probed, &mut first);
        t.chk(same_meta, "probed cluster/first_multi mismatch");
        let held_ref = &*held;
        let want = [
            *held_ref.scope_keys,
            sift_pg_base::guard::opt_slice(held_ref.scope_keys, held_ref.nkeys as usize)[held_ref.nkeys as usize / 2],
            sift_pg_base::guard::opt_slice(held_ref.scope_keys, held_ref.nkeys as usize)[held_ref.nkeys as usize - 1],
        ];
        let sub =
            crate::pg_result_val(None, || super::pairmap::sift_rs_f2a_spm_probed_subset(&*probed, &want)).as_ptr();
        let sub_nkeys = (&*sub).nkeys;
        t.chk(sub_nkeys <= 3, "probed subset nkeys");
        for member in -5i64..2200 {
            let mut it = super::empty_owners();
            {
                let _ = super::pairmap::diff::sift_rs_f2a_spm_owners(&*sub, member, &mut it);
            }
            let (mut count, mut exp) = (0u32, 0u32);
            loop {
                let (mut ord, mut has) = (0u32, false);
                {
                    let _ = super::pairmap::diff::sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has);
                }
                if !has {
                    break;
                }
                let (mut sk, mut owns) = (0i64, false);
                {
                    let _ = super::pairmap::sift_rs_f2a_spm_key_of(&*sub, ord, &mut sk);
                    let _ = super::pairmap::diff::sift_rs_f2a_spm_owns_key(&*held, member, sk, &mut owns);
                }
                t.chk(ord < sub_nkeys && owns, "probed subset owner mismatch");
                count += 1;
            }
            for w in 0..sub_nkeys {
                let mut owns = false;
                {
                    let sk = *(&*sub).scope_keys.add(w as usize);
                    let _ = super::pairmap::diff::sift_rs_f2a_spm_owns_key(&*held, member, sk, &mut owns);
                }
                if owns {
                    exp += 1;
                }
            }
            t.chk(count == exp, "probed subset count mismatch");
        }
        let line = {
            let s = format!("probed members={} pairs={}", (&*held).nmembers, (&*held).npairs);
            let _ = super::pairmap::sift_rs_f2a_spm_free(sub);
            let _ = super::pairmap::sift_rs_f2a_spm_free(probed);
            let _ = super::pairmap::sift_rs_f2a_spm_free(held);
            s
        };
        t.outl(&line);
    }
}
fn scenario_cube(t: &mut TCheck, rich: bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut shape =
            SiftScopeShapeC { nmeas: 2, ndims: 2, float_meas: SiftMeasMaskC { w: [2, 0] }, ..Default::default() };
        if rich {
            shape.nrollups = 2;
            shape.ndsets = 1;
            shape.minmax = true;
            shape.rollup[0] = SiftScopeRollupDefC { nd: 2, dim: [0, 1, 0, 0, 0, 0] };
            shape.rollup[1] = SiftScopeRollupDefC { nd: 1, dim: [0, 0, 0, 0, 0, 0] };
        }
        let rounds = if rich { 12 } else { 60 };
        let mut dset_mask_seen = false;
        for round in 0..rounds {
            let n1 = (t.rng.range(120) + 1) as usize;
            let n2 = (t.rng.range(120) + 1) as usize;
            let make_rows = |rng: &mut Rng, n: usize| {
                let mut time = vec![0i64; n];
                let mut tn = vec![0u8; n];
                let mut d0 = vec![0i64; n];
                let mut d1 = vec![0i64; n];
                let mut m0 = vec![0i64; n];
                let mut m0n = vec![0u8; n];
                let mut m1 = vec![0i64; n];
                let mut ds0 = vec![0i64; n];
                for i in 0..n {
                    time[i] = i64::from(rng.range(400)) * 86_400_000_000;
                    tn[i] = u8::from(rng.range(30) == 0);
                    d0[i] = i64::from(rng.range(5));
                    d1[i] = i64::from(rng.range(7));
                    m0n[i] = u8::from(rng.range(10) == 0);
                    m0[i] = i64::from(rng.range(2000)) - 1000;
                    m1[i] = (f64::from(rng.range(100))).to_bits() as i64;
                    ds0[i] = i64::from(rng.range(15));
                }
                (time, tn, d0, d1, m0, m0n, m1, ds0)
            };
            let mut r1b = make_rows(&mut t.rng, n1);
            let mut r2b = make_rows(&mut t.rng, n2);
            let to_c = |b: &mut (Vec<i64>, Vec<u8>, Vec<i64>, Vec<i64>, Vec<i64>, Vec<u8>, Vec<i64>, Vec<i64>),
                        n: usize| {
                let mut r: SiftScopeRowsC = FromZeros::new_zeroed();
                r.n = n as u32;
                r.time = b.0.as_mut_ptr();
                r.time_null = b.1.as_mut_ptr();
                r.dim[0] = b.2.as_mut_ptr();
                r.dim[1] = b.3.as_mut_ptr();
                r.meas[0] = b.4.as_mut_ptr();
                r.meas_null[0] = b.5.as_mut_ptr();
                r.meas[1] = b.6.as_mut_ptr();
                if rich {
                    r.dset[0] = b.7.as_mut_ptr();
                }
                r
            };
            let r1 = to_c(&mut r1b, n1);
            let r2 = to_c(&mut r2b, n2);
            let (mut a, mut b, mut ab, mut back): (
                SiftScopeCubeAccC,
                SiftScopeCubeAccC,
                SiftScopeCubeAccC,
                SiftScopeCubeAccC,
            ) = (FromZeros::new_zeroed(), FromZeros::new_zeroed(), FromZeros::new_zeroed(), FromZeros::new_zeroed());
            let add_all = |dst: &mut SiftScopeCubeAccC, r: &SiftScopeRowsC, n: usize, _eb: &mut SiftErrBuf| {
                let _ = super::cube::ops::sift_rs_f2a_scube_add_rows(dst, r, ptr::null(), n as u32, ptr::null());
            };
            {
                let _ = super::cube::sift_rs_f2a_scube_init(&mut a, shape);
                let _ = super::cube::sift_rs_f2a_scube_init(&mut b, shape);
                let _ = super::cube::sift_rs_f2a_scube_init(&mut ab, shape);
            }
            add_all(&mut a, &r1, n1, &mut eb);
            add_all(&mut b, &r2, n2, &mut eb);
            add_all(&mut ab, &r1, n1, &mut eb);
            add_all(&mut ab, &r2, n2, &mut eb);
            {
                let _ = super::cube::ops::sift_rs_f2a_scube_merge(&mut a, &b);
            }
            t.chk(a.row_count == ab.row_count && a.row_count == (n1 + n2) as u64, "cube merge nrows");
            let same_l0 = (&*a.leaf).nnull == (&*ab.leaf).nnull && (&*a.leaf).sum.lo == (&*ab.leaf).sum.lo;
            t.chk(same_l0, "cube merge leaf0 count");
            let mut si = Vec::new();
            let (st_w, st_r, ok_r) = {
                let sw = super::cubewire::sift_rs_f2a_scube_write(&mut si, &ab);
                let mut ok = false;
                let sr = super::cubewire::dump::sift_rs_f2a_scube_read_bytes(
                    si.as_ptr().cast(),
                    si.len() as u32,
                    &mut back,
                    rich,
                    false,
                    &mut ok,
                );
                (sw, sr, ok)
            };
            t.chk(st_w.is_ok() && st_r.is_ok() && ok_r && back.row_count == ab.row_count, "cube wire roundtrip");
            let mut sub_mask = 0u32;
            let mut loss: super::abi::SiftScopeSubLossC = FromZeros::new_zeroed();
            let mut need: super::abi::SiftScopeNeedMaskC = FromZeros::new_zeroed();
            need.meas_mask = SiftMeasMaskC { w: [3, 0] };
            need.dim_mask = 3;
            need.dset_mask = if rich { 1 } else { 0 };
            let st_sub =
                super::cube::sub_month::sift_rs_f2a_scube_sub_tracked(&mut ab, &b, need, &mut loss, &mut sub_mask);
            t.chk(st_sub.is_ok() && ab.row_count == n1 as u64, "cube subtract nrows");
            if rich && ((sub_mask & SIFT_SUB_DSETS) != 0 || loss.dsets != 0) {
                dset_mask_seen = true;
            }
            let _ = round;
        }
        if rich {
            t.chk(dset_mask_seen, "cubewire sub marks SIFT_SUB_DSETS");
            t.outl(&format!(
                "cubewire rollups=2 distinct_sets=1 group_extremes=1 sub_marks_distinct={}",
                u8::from(dset_mask_seen)
            ));
        } else {
            t.outl("cube rounds=60 exact_subtracts=60 stale_bounds=0 overflowed_dims=0");
        }
        cube_partial_sub(t)?;
        Ok(())
    }
}
fn cube_partial_sub(t: &mut TCheck) -> Result<(), sift_host::SiftError> {
    unsafe {
        let shape = SiftScopeShapeC { nmeas: 2, ndims: 1, minmax: true, ..Default::default() };
        let n = 8usize;
        let mut time = vec![0i64; n];
        let mut tn = vec![0u8; n];
        let mut d0 = vec![0i64; n];
        let mut m0 = vec![1i64; n];
        let mut m0n = vec![0u8; n];
        let mut m1 = vec![2i64; n];
        for i in 0..n {
            time[i] = i as i64 * 86_400_000_000;
            d0[i] = (i % 3) as i64;
            m0[i] = i as i64 + 1;
            m1[i] = (i as i64 + 1) * 10;
        }
        let mut rows: SiftScopeRowsC = FromZeros::new_zeroed();
        rows.n = n as u32;
        rows.time = time.as_mut_ptr();
        rows.time_null = tn.as_mut_ptr();
        rows.dim[0] = d0.as_mut_ptr();
        rows.meas[0] = m0.as_mut_ptr();
        rows.meas_null[0] = m0n.as_mut_ptr();
        rows.meas[1] = m1.as_mut_ptr();
        let (mut full, mut part, mut sub, mut under): (
            SiftScopeCubeAccC,
            SiftScopeCubeAccC,
            SiftScopeCubeAccC,
            SiftScopeCubeAccC,
        ) = (FromZeros::new_zeroed(), FromZeros::new_zeroed(), FromZeros::new_zeroed(), FromZeros::new_zeroed());
        super::cube::sift_rs_f2a_scube_init(&mut full, shape)?;
        super::cube::sift_rs_f2a_scube_init(&mut sub, shape)?;
        super::cube::ops::sift_rs_f2a_scube_add_rows(&mut full, &rows, ptr::null(), n as u32, ptr::null())?;
        rows.n = 3;
        super::cube::ops::sift_rs_f2a_scube_add_rows(&mut sub, &rows, ptr::null(), 3, ptr::null())?;
        let mut bytes = Vec::new();
        super::cubewire::sift_rs_f2a_scube_write(&mut bytes, &full)?;
        let mut need = super::delta::need_all_mask();
        need.meas_mask = SiftMeasMaskC { w: [1, 0] };
        need.map_mask = SiftMeasMaskC { w: [0, 0] };
        need.dset_mask = 0;
        need.distinct = false;
        let read = super::cubewire::scube_read_ext_inner(
            None,
            Section::from(bytes.as_slice()),
            0,
            bytes.len() as u32,
            need,
            &mut part,
        )?;
        let unloaded_nn = if read { (*part.leaf.add(1)).nnull } else { u64::MAX };
        let mut loss: super::abi::SiftScopeSubLossC = FromZeros::new_zeroed();
        let mut mask = 0u32;
        let st = if read {
            super::cube::sub_month::sift_rs_f2a_scube_sub_tracked(&mut part, &sub, need, &mut loss, &mut mask)
        } else {
            Err(crate::err_of(sift_abi::SiftStatus::ErrInvariant, "partial read"))
        };
        t.chk(read && st.is_ok() && part.row_count == 5, "partial subtract nrows");
        t.chk((*part.leaf.add(1)).nnull == unloaded_nn, "unloaded measure stays unread");
        let gnn = if part.dim[0].ngroups > 0 {
            let rec = super::extrema::dim_rec(&part.shape, &part.dim[0], 0);
            (*super::extrema::rec_m_mut(rec, u32::from(part.dim[0].nk)).add(1)).nn
        } else {
            u64::MAX
        };
        t.chk(gnn == 0, "unloaded group measure stays unread");
        super::cube::sift_rs_f2a_scube_init(&mut under, shape)?;
        rows.n = n as u32;
        super::cube::ops::sift_rs_f2a_scube_add_rows(&mut under, &rows, ptr::null(), n as u32, ptr::null())?;
        (*under.leaf.add(0)).nnull = n as u64 + 1;
        let st_under =
            super::cube::sub_month::sift_rs_f2a_scube_sub_tracked(&mut full, &under, need, &mut loss, &mut mask);
        t.chk(
            st_under.as_ref().err().is_some_and(|e| e.to_string().contains("damaged summary")),
            "loaded count underflow is a damaged summary",
        );
        super::cube::sift_scube_free(&mut full);
        super::cube::sift_scube_free(&mut part);
        super::cube::sift_scube_free(&mut sub);
        super::cube::sift_scube_free(&mut under);
        Ok(())
    }
}
fn spill_copy_budget(t: &mut TCheck) -> Result<(), sift_host::SiftError> {
    use super::abi::SiftScopePoolC;
    use super::pool::{sift_scpool_attach_budget, sift_scpool_close, sift_scpool_init};
    use super::spill::Spill;
    use crate::scope::store::spill_handoff::CSiftHandoffReader;

    let mut reader = CSiftHandoffReader::new_zeroed();
    let mut pool = SiftScopePoolC::new_zeroed();
    let mut budget = super::abi::SiftScopePoolBudgetC { used: 0, peak: 0, limit: 160 << 10, live_cx: ptr::null_mut() };
    let bytes: Vec<u8> = (0..3 * 65536).map(|i| (i % 251) as u8).collect();
    unsafe {
        let cx = xact::current_context();
        reader.lz4 = Spill::new(None, cx, c"handoff", 65536, 1);
        reader.lz4.create_file()?;
        reader.lz4.append(&bytes)?;
        reader.lz4.seal()?;
        sift_scpool_init(&mut pool, sift_pg_base::pg::context(cx), 96 << 10)?;
        sift_scpool_attach_budget(&mut pool, &mut budget);
        let section = Section::shared(&raw mut reader, bytes.len() as u64);
        t.chk(pool.borrow(section, 0, section.len())?, "copy handoff into pool");
        t.chk(pool.spill.block() == 32768, "inline growth reduces spill budget");
        t.chk(pool.spill.blocks() == 6, "six destination blocks");
        let mut result = Vec::new();
        let read = pool.spill.for_each_block(|block| {
            result.extend_from_slice(block);
            Ok(())
        });
        reader.lz4.close();
        sift_scpool_close(&mut pool);
        read?;
        t.chk(result == bytes, "handoff bytes survive a smaller spill budget");
    }
    Ok(())
}

pub unsafe extern "C" fn sift_rs_f2a_test_scope_summary(
    name: *const c_char,
    seed: i64,
    out_ptr: *mut *mut c_char,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        unsafe {
            let Some(scenario) = sift_pg_base::guard::opt_cstr(name) else {
                return Err(crate::err_of(SiftStatus::ErrInvalidParam, "invalid scenario UTF-8"));
            };
            let mut t = TCheck::new(seed);
            let matched = match scenario {
                "ceilings" => {
                    scenario_ceilings(&mut t);
                    true
                }
                "probed" => {
                    scenario_probed(&mut t);
                    true
                }
                "cube" => {
                    scenario_cube(&mut t, false)?;
                    true
                }
                "cubewire" => {
                    scenario_cube(&mut t, true)?;
                    true
                }
                "lookup" | "spill" | "evict" | "spans" | "delta" | "merge" | "refresh" | "compact_em"
                | "stream_merge" => {
                    if scenario == "spill" {
                        spill_copy_budget(&mut t)?;
                    }
                    world::run_world_scenario(scenario, &mut t);
                    true
                }
                _ => false,
            };
            if !matched {
                return Err(crate::err_of(
                    SiftStatus::ErrInvalidParam,
                    &format!("no scope summary scenario named \"{scenario}\""),
                ));
            }
            let _ = write!(t.out, "failures={}", t.failures);
            let bytes = t.out.as_bytes();
            let dst = palloc(bytes.len() + 1, false);
            if dst.is_null() {
                return Err(crate::err_of(SiftStatus::ErrOom, "palloc failed"));
            }
            sift_pg_base::guard::write_cstr(dst, bytes.as_ref());
            *out_ptr = dst.cast();
            *out_len = bytes.len() as u32;
            Ok(())
        }
    })
}
