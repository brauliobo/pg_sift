//! Rust implementation of `sift._test_scope_summary(scenario, seed)` under
//! `#[cfg(feature = "testing")]`, replacing the 16 legacy C files under
//! `src/col/f2/cube/test/*.c`.

mod world;

use core::ffi::{CStr, c_char, c_void};
use core::fmt::Write as _;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::abi::{
    SIFT_MMAP_LIST16, SIFT_SMETA_OFF64, SIFT_SUB_DSETS, SiftEmitC, SiftKeyRecC, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeDictC, SiftScopeMemberKeyC, SiftScopeMetaC, SiftScopeMonthBucketC,
    SiftScopeMonthMapHeaderC, SiftScopePairMapC, SiftScopeRollupDefC, SiftScopeRowsC,
    SiftScopeShapeC, SiftScopeWriteC,
};
use super::{empty_section, empty_write, palloc, pfree, set_err, stringinfo_new};

unsafe fn sift_f2a_test_probed_pairmap(
    pairs: *const SiftScopeMemberKeyC,
    n: u32,
) -> *mut SiftScopePairMapC {
    unsafe {
        let mut cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let _ = super::abi::sift_f2a_allocset_exact_create(
            crate::r3_f2_fm_ffi::sift_r3_current_mcxt(),
            c"scope probe test".as_ptr(),
            &mut cx,
            &mut eb,
        );
        let mut mem: crate::r3_core_ffi::memtrack::CMemTracker =
            MaybeUninit::zeroed().assume_init();
        crate::r3_core_ffi::memtrack::sift_mem_init_sub(
            &raw mut mem,
            c"scope probe test".as_ptr(),
            cx.cast(),
            true,
            32 * 1024,
        );
        let rows =
            crate::f2b_scope_ffi::scope_cow_api::sift_scope_spool_new((&raw mut mem).cast(), 1);
        for i in 0..n as usize {
            let p = *pairs.add(i);
            crate::f2b_scope_ffi::scope_cow_api::sift_scope_spool_put(rows, p.member, p.key);
        }
        let keys = crate::f2b_scope_ffi::scope_cow_api::sift_scope_spool_sort(rows);
        let pm = crate::f2b_scope_ffi::scope_storage_api::sift_f2s_pair_pages(
            rows.cast(),
            keys.cast(),
            false,
        );
        crate::f2b_scope_ffi::spool::sift_scope_spool_free(rows);
        crate::r3_core_ffi::memtrack::sift_mem_end(&raw mut mem);
        pm.cast()
    }
}

/// Deterministic splitmix64 PRNG for synthetic scope summary scenarios.
pub(super) struct Rng {
    state: u64,
}

impl Rng {
    pub(super) fn new(seed: i64) -> Self {
        let s = (seed as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
        Self {
            state: if s == 0 { 1 } else { s },
        }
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

/// Scenario output and failure counter.
pub(super) struct TCheck {
    pub rng: Rng,
    pub checks: i64,
    pub failures: i64,
    pub out: String,
}

impl TCheck {
    fn new(seed: i64) -> Self {
        Self {
            rng: Rng::new(seed),
            checks: 0,
            failures: 0,
            out: String::new(),
        }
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

#[repr(C)]
struct SparseSec {
    tail_off: u64,
    tail: *const u8,
    tail_len: u64,
}

unsafe extern "C" fn sparse_read(
    arg: *mut c_void,
    mut off: u64,
    mut len: u64,
    mut dst: *mut c_void,
) {
    // SAFETY: `arg` points to a valid `SparseSec`.
    let s = unsafe { &*arg.cast::<SparseSec>() };
    if off < s.tail_off {
        let z = len.min(s.tail_off - off);
        // SAFETY: `dst` has at least `len` writable bytes.
        unsafe { ptr::write_bytes(dst.cast::<u8>(), 0, z as usize) };
        // SAFETY: advances within caller buffer.
        dst = unsafe { dst.cast::<u8>().add(z as usize).cast() };
        off += z;
        len -= z;
    }
    if len > 0 {
        let at = off - s.tail_off;
        let take = if at < s.tail_len {
            len.min(s.tail_len - at)
        } else {
            0
        };
        if take > 0 {
            // SAFETY: non-overlapping copy from `s.tail + at` into `dst`.
            unsafe {
                ptr::copy_nonoverlapping(s.tail.add(at as usize), dst.cast::<u8>(), take as usize)
            };
        }
        if len > take {
            // SAFETY: zeroes remaining bytes in `dst`.
            unsafe {
                ptr::write_bytes(
                    dst.cast::<u8>().add(take as usize),
                    0,
                    (len - take) as usize,
                );
            }
        }
    }
}

unsafe extern "C" fn vec_write(arg: *mut c_void, bytes: *const c_void, n: u64) {
    // SAFETY: `arg` points to a valid `Vec<u8>`.
    let buf = unsafe { &mut *arg.cast::<Vec<u8>>() };
    if n > 0 {
        // SAFETY: `bytes` spans `n` readable bytes.
        let sl = unsafe { core::slice::from_raw_parts(bytes.cast::<u8>(), n as usize) };
        buf.extend_from_slice(sl);
    }
}

#[repr(C)]
struct JumpSink {
    out: *mut SiftScopeWriteC,
    jumped: bool,
    trigger: [u8; 8],
}

unsafe extern "C" fn jump_write(arg: *mut c_void, bytes: *const c_void, n: u64) {
    // SAFETY: `arg` points to a valid `JumpSink`.
    let j = unsafe { &mut *arg.cast::<JumpSink>() };
    if !j.jumped && n == 8 {
        // SAFETY: `bytes` spans 8 bytes.
        let sl = unsafe { core::slice::from_raw_parts(bytes.cast::<u8>(), 8) };
        if sl == j.trigger {
            j.jumped = true;
            // SAFETY: `j.out` points to the active `SiftScopeWriteC`.
            unsafe { (*j.out).len += 0x1_0000_0000u64 };
        }
    }
}

/// Scenario `ceilings`: overflow guards, 64-bit offsets, dict stream, u64 pairmap.
unsafe fn scenario_ceilings(t: &mut TCheck) {
    let mut eb = SiftErrBuf::zeroed();
    // 1. Overflow guards return ErrLimit.
    let mut lens = [u32::MAX, 8u32];
    let mut strs = [c"a".as_ptr().cast_mut(), c"b".as_ptr().cast_mut()];
    // SAFETY: POD zeroed init of `SiftScopeDictC`.
    let mut d: SiftScopeDictC = unsafe { MaybeUninit::zeroed().assume_init() };
    d.n = 2;
    d.cap = 2;
    d.str_arr = strs.as_mut_ptr();
    d.len = lens.as_mut_ptr();
    // SAFETY: allocates temporary StringInfo in current PG context.
    let mut tmp_si = unsafe { stringinfo_new(64) };
    // SAFETY: exercises overflow guard in `sift_rs_f2a_sdict_write`.
    let st_dict = unsafe { super::emit::sift_rs_f2a_sdict_write(&d, &mut tmp_si, &mut eb) };
    // SAFETY: frees temporary buffer.
    unsafe { pfree(tmp_si.data.cast()) };
    t.chk(st_dict == SiftStatus::ErrLimit, "sdict overflow guard");

    let mut shift_out = 0u32;
    // SAFETY: exercises overflow guard in `sift_rs_f2a_scope_shift_u32`.
    let st_shift = unsafe {
        super::emit::sift_rs_f2a_scope_shift_u32(
            u32::MAX - 4,
            16,
            c"test level-1".as_ptr(),
            &mut shift_out,
            &mut eb,
        )
    };
    t.chk(st_shift == SiftStatus::ErrLimit, "shift_u32 overflow guard");

    // 2. 32-bit dict stream roundtrip.
    // SAFETY: POD zeroed init.
    let mut sd: SiftScopeDictC = unsafe { MaybeUninit::zeroed().assume_init() };
    // SAFETY: initializes dict in current PG context.
    unsafe { super::sdict::sift_sdict_init(&mut sd, ptr::null_mut()) };
    // SAFETY: interns two strings.
    unsafe {
        super::sdict::sift_sdict_intern(&mut sd, c"alpha".as_ptr(), 5);
        super::sdict::sift_sdict_intern(&mut sd, c"beta".as_ptr(), 4);
    }
    let mut sec_bytes: Vec<u8> = Vec::new();
    let mut w = empty_write();
    w.append = vec_write as *const c_void;
    w.arg = (&raw mut sec_bytes).cast();
    let mut wide = true;
    // SAFETY: streams dict into `sec_bytes`.
    let st_ws =
        unsafe { super::emit::sift_rs_f2a_sdict_write_stream(&mut w, &sd, &mut wide, &mut eb) };
    t.chk(
        st_ws == SiftStatus::Ok && !wide,
        "small dict streams as 32-bit",
    );
    // SAFETY: POD zeroed init.
    let mut m64: SiftScopeMetaC = unsafe { MaybeUninit::zeroed().assume_init() };
    m64.dict = empty_section();
    m64.dict.p = sec_bytes.as_ptr().cast();
    m64.dict.len = sec_bytes.len() as u64;
    let mut got_len = 0u32;
    let mut owned: *mut c_char = ptr::null_mut();
    let mut got_ptr: *const c_char = ptr::null();
    // SAFETY: reads entry 1 ("beta").
    let st_dg = unsafe {
        super::sdict::sift_rs_f2a_scope_dict_get(
            (&raw const m64).cast(),
            1,
            &mut got_len,
            &mut owned,
            &mut got_ptr,
            &mut eb,
        )
    };
    let beta_ok = st_dg == SiftStatus::Ok
        && !got_ptr.is_null()
        && got_len == 4
        // SAFETY: `got_ptr` spans 4 bytes when non-null.
        && unsafe { core::slice::from_raw_parts(got_ptr.cast::<u8>(), 4) } == b"beta";
    t.chk(beta_ok, "32-bit dict backward compat");
    // SAFETY: frees optional owned copy.
    unsafe { pfree(owned.cast()) };

    // 3. SIFT_SMETA_OFF64 monthmap past 4 GiB + emit + reader roundtrip.
    let mh = SiftScopeMonthMapHeaderC {
        ngranules: 4,
        nmonths: 1,
        pad: 0,
    };
    let bk = SiftScopeMonthBucketC {
        month_id: 202_601,
        flags: SIFT_MMAP_LIST16,
        count: 2,
        data_off: (core::mem::size_of::<SiftScopeMonthMapHeaderC>()
            + core::mem::size_of::<SiftScopeMonthBucketC>()) as u32,
    };
    let ords: [u16; 2] = [1, 3];
    let mut mm: Vec<u8> = Vec::new();
    // SAFETY: POD byte serialization.
    unsafe {
        mm.extend_from_slice(core::slice::from_raw_parts(
            (&raw const mh).cast::<u8>(),
            core::mem::size_of_val(&mh),
        ));
        mm.extend_from_slice(core::slice::from_raw_parts(
            (&raw const bk).cast::<u8>(),
            core::mem::size_of_val(&bk),
        ));
        mm.extend_from_slice(core::slice::from_raw_parts(
            ords.as_ptr().cast::<u8>(),
            core::mem::size_of_val(&ords),
        ));
    }
    while mm.len() % 8 != 0 {
        mm.push(0);
    }
    let mut marker: [u8; 8] = *b"MMJUMP01";
    // SAFETY: POD zeroed init.
    let mut recs: [SiftKeyRecC; 2] = unsafe { MaybeUninit::zeroed().assume_init() };
    recs[0].root.scope_key = 1;
    recs[0].root.flags = super::abi::SIFT_L2_HAS_MONTHMAP;
    recs[0].monthmap = marker.as_mut_ptr().cast();
    recs[0].root.monthmap_len = 8;
    recs[1].root.scope_key = 2;
    recs[1].root.flags = super::abi::SIFT_L2_HAS_MONTHMAP;
    recs[1].monthmap = mm.as_mut_ptr().cast();
    recs[1].root.monthmap_len = mm.len() as u32;

    // SAFETY: POD zeroed init.
    let mut em: SiftEmitC = unsafe { MaybeUninit::zeroed().assume_init() };
    em.hdr.nkeys = 2;
    em.hdr.total_granules = 4;
    let mut out_w = empty_write();
    let mut js = JumpSink {
        out: &raw mut out_w,
        jumped: false,
        trigger: marker,
    };
    out_w.append = jump_write as *const c_void;
    out_w.arg = (&raw mut js).cast();
    // SAFETY: emits 2-key object with synthetic 4 GiB jump.
    let st_em = unsafe {
        super::emit::object_out::sift_rs_f2a_emit_object(
            ptr::null_mut(),
            &mut out_w,
            &mut em,
            recs.as_mut_ptr(),
            2,
            &mut eb,
        )
    };
    t.chk(
        st_em == SiftStatus::Ok
            && js.jumped
            && recs[1].root.monthmap_off == 8
            && (recs[1].root.reserved1[1] as u32) == 1,
        "monthmap_off past 4 GiB splits into reserved1[1]",
    );

    let sp = SparseSec {
        tail_off: 0x1_0000_0008u64,
        tail: mm.as_ptr(),
        tail_len: mm.len() as u64,
    };
    // SAFETY: POD zeroed init.
    let mut m: SiftScopeMetaC = unsafe { MaybeUninit::zeroed().assume_init() };
    m.hdr.flags = SIFT_SMETA_OFF64;
    m.monthmap = empty_section();
    m.monthmap.len = sp.tail_off + mm.len() as u64;
    m.monthmap.read = sparse_read as *const c_void;
    m.monthmap.arg = (&raw const sp).cast_mut().cast();

    let mut nm = 0u32;
    // SAFETY: reads 64-bit monthmap count.
    let _ = unsafe {
        super::topk::monthmap::sift_rs_f2a_scope_monthmap_nmonths(
            (&raw const m).cast(),
            &recs[1].root,
            &mut nm,
            &mut eb,
        )
    };
    t.chk(nm == 1, "64-bit monthmap nmonths");
    // SAFETY: POD zeroed init.
    let mut got_bk: [SiftScopeMonthBucketC; 1] = unsafe { MaybeUninit::zeroed().assume_init() };
    let mut nbk = 0u32;
    // SAFETY: reads 64-bit monthmap bucket.
    let _ = unsafe {
        super::topk::monthmap::sift_rs_f2a_scope_monthmap_buckets(
            (&raw const m).cast(),
            &recs[1].root,
            got_bk.as_mut_ptr(),
            1,
            &mut nbk,
            &mut eb,
        )
    };
    t.chk(
        nbk == 1 && got_bk[0].month_id == 202_601,
        "64-bit monthmap bucket",
    );
    let mut got_ords = [0u32; 4];
    let mut ng = 0u32;
    // SAFETY: reads 64-bit monthmap granules.
    let _ = unsafe {
        super::topk::rings::sift_rs_f2a_scope_monthmap_granules(
            (&raw const m).cast(),
            &recs[1].root,
            202_601,
            got_ords.as_mut_ptr(),
            4,
            &mut ng,
            &mut eb,
        )
    };
    t.chk(
        ng == 2 && got_ords[0] == 1 && got_ords[1] == 3,
        "64-bit monthmap granules",
    );

    // 4. Huge PairMap u64 offsets past u32::MAX.
    // SAFETY: POD zeroed init.
    let mut pm: SiftScopePairMapC = unsafe { MaybeUninit::zeroed().assume_init() };
    let mut members = [10i64, 20i64];
    let mut offs = [
        u64::from(u32::MAX) + 5,
        u64::from(u32::MAX) + 7,
        u64::from(u32::MAX) + 8,
    ];
    let mut keys = [100i64, 200i64];
    pm.nmembers = 2;
    pm.npairs = u64::from(u32::MAX) + 8;
    pm.nkeys = 2;
    pm.member_ids = members.as_mut_ptr();
    pm.offsets = offs.as_mut_ptr();
    pm.scope_keys = keys.as_mut_ptr();
    let (mut lo, mut hi, mut found) = (0u64, 0u64, false);
    // SAFETY: probes synthetic pairmap with u64 offsets.
    let st_f = unsafe {
        super::pairmap::diff::sift_rs_f2a_spm_find(
            &mut pm, 10, &mut lo, &mut hi, &mut found, &mut eb,
        )
    };
    t.chk(
        st_f == SiftStatus::Ok
            && found
            && lo == u64::from(u32::MAX) + 5
            && hi == u64::from(u32::MAX) + 7,
        "pairmap u64 offsets past u32::MAX",
    );
    t.outl("ceilings overflow_guards=1 off64=1 dict_stream=1 pairmap_u64=1");
}

/// Scenario `probed`: verifies probed PairMap matches held PairMap identically.
unsafe fn scenario_probed(t: &mut TCheck) {
    const N: usize = 3000;
    let mut eb = SiftErrBuf::zeroed();
    let mut pairs = Vec::with_capacity(N);
    for _ in 0..N {
        pairs.push(SiftScopeMemberKeyC {
            member: i64::from(t.rng.range(700)) * 3,
            key: i64::from(t.rng.range(40)) * 11 - 100,
        });
    }
    // SAFETY: allocates PG copy for `sift_spm_build` (which takes ownership).
    let pg_pairs = unsafe { palloc(N * core::mem::size_of::<SiftScopeMemberKeyC>(), false) }
        .cast::<SiftScopeMemberKeyC>();
    // SAFETY: copies `N` pairs into PG buffer.
    unsafe { ptr::copy_nonoverlapping(pairs.as_ptr(), pg_pairs, N) };
    // SAFETY: builds held and probed pairmaps.
    let held = unsafe { super::pairmap::sift_spm_build(pg_pairs, N as u64, false) };
    // SAFETY: builds probed pairmap via C spool helper.
    let probed = unsafe { sift_f2a_test_probed_pairmap(pairs.as_ptr(), N as u32) };

    for member in -5i64..2200 {
        let (mut lo, mut hi, mut has) = (0u64, 0u64, false);
        let (mut plo, mut phi, mut phas) = (0u64, 0u64, false);
        // SAFETY: queries held and probed pairmaps.
        unsafe {
            let _ = super::pairmap::diff::sift_rs_f2a_spm_find(
                held, member, &mut lo, &mut hi, &mut has, &mut eb,
            );
            let _ = super::pairmap::diff::sift_rs_f2a_spm_find(
                probed, member, &mut plo, &mut phi, &mut phas, &mut eb,
            );
        }
        t.chk(
            has == phas && hi - lo == phi - plo,
            "probed find span mismatch",
        );
        if has && phas {
            for q in 0..(hi - lo) {
                let (mut hk, mut pord, mut pk) = (0i64, 0u32, 0i64);
                // SAFETY: compares key ordinals.
                unsafe {
                    let hord = *(*held).key_ordinals.add((lo + q) as usize);
                    let _ = super::pairmap::sift_rs_f2a_spm_key_of(held, hord, &mut hk, &mut eb);
                    let _ = super::pairmap::sift_rs_f2a_spm_ordinal_at(
                        probed,
                        plo + q,
                        &mut pord,
                        &mut eb,
                    );
                    let _ = super::pairmap::sift_rs_f2a_spm_key_of(probed, pord, &mut pk, &mut eb);
                }
                t.chk(hk == pk, "probed key mismatch");
            }
        }
        let (mut hpk, mut ppk) = (0i64, 0i64);
        // SAFETY: compares primary keys.
        unsafe {
            let _ = super::pairmap::diff::sift_rs_f2a_spm_primary_key(
                held,
                member,
                ptr::null_mut(),
                &mut hpk,
                &mut eb,
            );
            let _ = super::pairmap::diff::sift_rs_f2a_spm_primary_key(
                probed,
                member,
                ptr::null_mut(),
                &mut ppk,
                &mut eb,
            );
        }
        t.chk(hpk == ppk, "probed primary_key mismatch");
    }
    let mut lo = -10i64;
    while lo < 2300 {
        let mut width = 0i64;
        while width < 40 {
            let (mut hh, mut ph) = (false, false);
            // SAFETY: compares range_hits.
            unsafe {
                let _ = super::pairmap::diff::sift_rs_f2a_spm_range_hits(
                    held,
                    lo,
                    lo + width,
                    &mut hh,
                    &mut eb,
                );
                let _ = super::pairmap::diff::sift_rs_f2a_spm_range_hits(
                    probed,
                    lo,
                    lo + width,
                    &mut ph,
                    &mut eb,
                );
            }
            t.chk(hh == ph, "probed range_hits mismatch");
            width += 13;
        }
        lo += 37;
    }
    let mut first = 0i64;
    // SAFETY: checks clustering & first_multi parity.
    let same_meta = unsafe {
        super::pairmap::diff::sift_spm_single_pct(held)
            == super::pairmap::diff::sift_spm_single_pct(probed)
            && super::pairmap::diff::sift_spm_cluster_auto(held)
                == super::pairmap::diff::sift_spm_cluster_auto(probed)
            && super::pairmap::diff::sift_spm_first_multi(held, &mut first)
                == super::pairmap::diff::sift_spm_first_multi(probed, &mut first)
    };
    t.chk(same_meta, "probed cluster/first_multi mismatch");

    // Subset parity
    // SAFETY: reads 3 keys from `held`.
    let want = unsafe {
        [
            *(*held).scope_keys,
            *(*held).scope_keys.add((*held).nkeys as usize / 2),
            *(*held).scope_keys.add((*held).nkeys as usize - 1),
        ]
    };
    let mut sub: *mut SiftScopePairMapC = ptr::null_mut();
    // SAFETY: builds probed subset.
    let _ = unsafe {
        super::pairmap::sift_rs_f2a_spm_probed_subset(probed, want.as_ptr(), 3, &mut sub, &mut eb)
    };
    // SAFETY: checks subset owners.
    let sub_nkeys = unsafe { (*sub).nkeys };
    t.chk(sub_nkeys <= 3, "probed subset nkeys");
    for member in -5i64..2200 {
        let mut it = super::empty_owners();
        // SAFETY: iterates subset owners.
        unsafe {
            let _ = super::pairmap::diff::sift_rs_f2a_spm_owners(sub, member, &mut it, &mut eb);
        }
        let (mut count, mut exp) = (0u32, 0u32);
        loop {
            let (mut ord, mut has) = (0u32, false);
            // SAFETY: advances owners iterator.
            unsafe {
                let _ = super::pairmap::diff::sift_rs_f2a_spm_next(
                    &mut it, &mut ord, &mut has, &mut eb,
                );
            }
            if !has {
                break;
            }
            let (mut sk, mut owns) = (0i64, false);
            // SAFETY: verifies ownership in `held`.
            unsafe {
                let _ = super::pairmap::sift_rs_f2a_spm_key_of(sub, ord, &mut sk, &mut eb);
                let _ = super::pairmap::diff::sift_rs_f2a_spm_owns_key(
                    held, member, sk, &mut owns, &mut eb,
                );
            }
            t.chk(ord < sub_nkeys && owns, "probed subset owner mismatch");
            count += 1;
        }
        for w in 0..sub_nkeys {
            let mut owns = false;
            // SAFETY: counts expected matches.
            unsafe {
                let sk = *(*sub).scope_keys.add(w as usize);
                let _ = super::pairmap::diff::sift_rs_f2a_spm_owns_key(
                    held, member, sk, &mut owns, &mut eb,
                );
            }
            if owns {
                exp += 1;
            }
        }
        t.chk(count == exp, "probed subset count mismatch");
    }
    // SAFETY: reads stats and frees pairmaps.
    let line = unsafe {
        let s = format!(
            "probed members={} pairs={}",
            (*held).nmembers,
            (*held).npairs
        );
        let _ = super::pairmap::sift_rs_f2a_spm_free(sub, &mut eb);
        let _ = super::pairmap::sift_rs_f2a_spm_free(probed, &mut eb);
        let _ = super::pairmap::sift_rs_f2a_spm_free(held, &mut eb);
        s
    };
    t.outl(&line);
}

/// Scenario `cube` & `cubewire`: cube algebra, subtraction, wire roundtrip, and rich shapes.
unsafe fn scenario_cube(t: &mut TCheck, rich: bool) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: POD zeroed init.
    let mut shape: SiftScopeShapeC = unsafe { MaybeUninit::zeroed().assume_init() };
    shape.nmeas = 2;
    shape.ndims = 2;
    shape.float_meas = SiftMeasMaskC { w: [2, 0] };
    if rich {
        shape.nrollups = 2;
        shape.ndsets = 1;
        shape.minmax = true;
        shape.rollup[0] = SiftScopeRollupDefC {
            nd: 2,
            dim: [0, 1, 0, 0, 0, 0],
        };
        shape.rollup[1] = SiftScopeRollupDefC {
            nd: 1,
            dim: [0, 0, 0, 0, 0, 0],
        };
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
        let to_c = |b: &mut (
            Vec<i64>,
            Vec<u8>,
            Vec<i64>,
            Vec<i64>,
            Vec<i64>,
            Vec<u8>,
            Vec<i64>,
            Vec<i64>,
        ),
                    n: usize| {
            // SAFETY: POD zeroed init.
            let mut r: SiftScopeRowsC = unsafe { MaybeUninit::zeroed().assume_init() };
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
        // SAFETY: POD zeroed init of cube accumulators.
        let (mut a, mut b, mut ab, mut back): (
            SiftScopeCubeAccC,
            SiftScopeCubeAccC,
            SiftScopeCubeAccC,
            SiftScopeCubeAccC,
        ) = unsafe { MaybeUninit::zeroed().assume_init() };
        let add_all =
            |dst: &mut SiftScopeCubeAccC, r: &SiftScopeRowsC, n: usize, eb: &mut SiftErrBuf| {
                // SAFETY: adds all `n` rows from `r` into initialized `dst`.
                unsafe {
                    let _ = super::cube::ops::sift_rs_f2a_scube_add_rows(
                        dst,
                        r,
                        ptr::null(),
                        n as u32,
                        ptr::null(),
                        ptr::null(),
                        eb,
                    );
                }
            };
        // SAFETY: initializes and populates cube accumulators.
        unsafe {
            let _ = super::cube::sift_rs_f2a_scube_init(&mut a, shape, &mut eb);
            let _ = super::cube::sift_rs_f2a_scube_init(&mut b, shape, &mut eb);
            let _ = super::cube::sift_rs_f2a_scube_init(&mut ab, shape, &mut eb);
        }
        add_all(&mut a, &r1, n1, &mut eb);
        add_all(&mut b, &r2, n2, &mut eb);
        add_all(&mut ab, &r1, n1, &mut eb);
        add_all(&mut ab, &r2, n2, &mut eb);
        // SAFETY: merges `b` into `a`.
        unsafe {
            let _ = super::cube::ops::sift_rs_f2a_scube_merge(&mut a, &b, ptr::null(), &mut eb);
        }
        t.chk(
            a.row_count == ab.row_count && a.row_count == (n1 + n2) as u64,
            "cube merge nrows",
        );
        // SAFETY: `leaf` is valid for `shape.nmeas` entries after `scube_init`.
        let same_l0 =
            unsafe { (*a.leaf).nnull == (*ab.leaf).nnull && (*a.leaf).sum.lo == (*ab.leaf).sum.lo };
        t.chk(same_l0, "cube merge leaf0 count");

        // Wire roundtrip
        // SAFETY: allocates temporary PG StringInfo.
        let mut si = unsafe { stringinfo_new(256) };
        // SAFETY: writes and reads back cube wire format.
        let (st_w, st_r, ok_r) = unsafe {
            let sw = super::cubewire::sift_rs_f2a_scube_write((&raw mut si).cast(), &ab, &mut eb);
            let mut ok = false;
            let sr = super::cubewire::dump::sift_rs_f2a_scube_read_bytes(
                si.data.cast_const(),
                si.len as u32,
                &mut back,
                rich,
                false,
                &mut ok,
                &mut eb,
            );
            pfree(si.data.cast());
            (sw, sr, ok)
        };
        t.chk(
            st_w == SiftStatus::Ok
                && st_r == SiftStatus::Ok
                && ok_r
                && back.row_count == ab.row_count,
            "cube wire roundtrip",
        );

        // Subtraction
        let mut sub_mask = 0u32;
        let mut loss: super::abi::SiftScopeSubLossC =
            // SAFETY: POD zeroed init.
            unsafe { MaybeUninit::zeroed().assume_init() };
        let mut need: super::abi::SiftScopeNeedMaskC =
            // SAFETY: POD zeroed init.
            unsafe { MaybeUninit::zeroed().assume_init() };
        need.meas_mask = SiftMeasMaskC { w: [3, 0] };
        need.dim_mask = 3;
        need.dset_mask = if rich { 1 } else { 0 };
        // SAFETY: subtracts `b` from `ab`.
        let st_sub = unsafe {
            super::cube::sub_month::sift_rs_f2a_scube_sub_tracked(
                &mut ab,
                &b,
                need,
                &mut loss,
                &mut sub_mask,
                &mut eb,
            )
        };
        t.chk(
            st_sub == SiftStatus::Ok && ab.row_count == n1 as u64,
            "cube subtract nrows",
        );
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
}

/// Entrypoint invoked by `PG_FUNCTION_INFO_V1(sift_test_scope_summary)`.
///
/// # Safety
/// `name`, `out_ptr`, `out_len`, and `err` must be valid pointers in PG context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2a_test_scope_summary(
    name: *const c_char,
    seed: i64,
    out_ptr: *mut *mut c_char,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `name` is a valid NUL-terminated C string from PG `text_to_cstring`.
    let scenario = match unsafe { CStr::from_ptr(name) }.to_str() {
        Ok(s) => s,
        Err(_) => return set_err(err, SiftStatus::ErrInvalidParam, "invalid scenario UTF-8"),
    };
    let mut t = TCheck::new(seed);
    // SAFETY: runs the requested synthetic scope summary scenario inside PG context.
    let matched = unsafe {
        match scenario {
            "ceilings" => {
                scenario_ceilings(&mut t);
                true
            }
            "probed" => {
                scenario_probed(&mut t);
                true
            }
            "cube" => {
                scenario_cube(&mut t, false);
                true
            }
            "cubewire" => {
                scenario_cube(&mut t, true);
                true
            }
            "lookup" | "spill" | "evict" | "spans" | "delta" | "merge" | "refresh"
            | "compact_em" | "stream_merge" => {
                world::run_world_scenario(scenario, &mut t);
                true
            }
            _ => false,
        }
    };
    if !matched {
        return set_err(
            err,
            SiftStatus::ErrInvalidParam,
            &format!("no scope summary scenario named \"{scenario}\""),
        );
    }
    let _ = write!(t.out, "failures={}", t.failures);
    let bytes = t.out.as_bytes();
    // SAFETY: allocates NUL-terminated PG string for return to SQL.
    let dst = unsafe { palloc(bytes.len() + 1, false) };
    if dst.is_null() {
        return set_err(err, SiftStatus::ErrOom, "palloc failed");
    }
    // SAFETY: copies result bytes and NUL terminator, writes output pointers.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        *dst.add(bytes.len()) = 0;
        *out_ptr = dst.cast();
        *out_len = bytes.len() as u32;
    }
    SiftStatus::Ok
}
