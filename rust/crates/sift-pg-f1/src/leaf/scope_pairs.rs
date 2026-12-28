use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, SIFT_COL_MAX_COLS};
use crate::abi::consts_shared::ERRCODE_UNDEFINED_OBJECT;
use crate::col::pg_prim::{
    sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current, sift_cpg_palloc,
    sift_cpg_table_close,
};
use crate::conn::keys_probe::sift_conn_keys_sort_unique;
use crate::conn::pg::dispatch::{
    SiftConnProbeScanC, conn_probe_begin_on_rs, conn_probe_close_rs, conn_probe_codec_rs,
    conn_probe_key_rs, conn_probe_open_rs, conn_probe_reads_rs, conn_scan_pairs_rs,
    conn_slot_code_rs, sift_conn_rows_of,
};
use crate::leaf::pg;
use crate::scan::point_scope::sift_scope_pairs_distinct;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLD_DERIVED;
use sift_abi::ffi::CSiftScopePair;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use std::ffi::CString;
#[repr(C)]
struct SiftScopeSpecsC {
    n: c_int,
    _pad: u32,
    s: [*mut c_void; SIFT_SCOPE_MAX],
}
struct PairScanRs {
    rel: *mut HostRel,
    btree: u32,
    member: i16,
    skey: i16,
    kma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut sift_abi::HostSnap,
    keys: Vec<i64>,
    has_keys: bool,
    out: Vec<CSiftScopePair>,
    cur: i64,
}
impl PairScanRs {
    fn new(snap: *mut sift_abi::HostSnap, keys: &[i64], has_keys: bool) -> Self {
        Self {
            rel: ptr::null_mut(),
            btree: 0,
            member: 0,
            skey: 0,
            kma: ptr::null_mut(),
            km: ptr::null_mut(),
            snap,
            keys: keys.to_vec(),
            has_keys,
            out: Vec::new(),
            cur: 0,
        }
    }
}
unsafe fn sc_ord(sp: *const SiftScopeSpecsC, kn: *const c_char) -> c_int {
    unsafe {
        if sp.is_null() {
            return -1;
        }
        let want = CStr::from_ptr(kn);
        let n = ((*sp).n.max(0) as usize).min(SIFT_SCOPE_MAX);
        for i in 0..n {
            let s = (*sp).s[i];
            if s.is_null() {
                continue;
            }
            let name_p = { *s.cast::<*const c_char>() };
            if !name_p.is_null() && CStr::from_ptr(name_p) == want {
                return i as c_int;
            }
        }
        -1
    }
}
unsafe fn sc_leads(bt: u32, att: i16, err: &mut SiftErrBuf) -> Result<bool, SiftStatus> {
    unsafe {
        let mut rel = ptr::null_mut();
        let st = sift_cpg_index_open(bt, ACCESS_SHARE_LOCK, &mut rel, err);
        st.into_result()?;
        let (_, kq) = crate::leaf::helpers::index_attribute(rel, 0);
        let first_att = kq.1 as i16;
        sift_cpg_index_close(rel, NO_LOCK);
        Ok(first_att == att)
    }
}
unsafe extern "C" fn sc_scan_pair_cb(arg: *mut c_void, m: i64, k: i64) {
    let ps = unsafe { &mut *arg.cast::<PairScanRs>() };
    if !ps.has_keys || ps.keys.binary_search(&k).is_ok() {
        ps.out.push(CSiftScopePair { member: m, key: k });
    }
}
unsafe extern "C" fn sc_probe_key_cb(arg: *mut c_void, slot: *mut c_void) -> bool {
    unsafe {
        let ps = &mut *arg.cast::<PairScanRs>();
        let (mut m, mut ok) = (0i64, false);
        let mut eb = SiftErrBuf::default();
        if conn_slot_code_rs(slot.cast(), ps.member, ps.kma, &mut m, &mut ok, &mut eb)
            == SiftStatus::Ok
            && ok
        {
            ps.out.push(CSiftScopePair {
                member: m,
                key: ps.cur,
            });
        }
        true
    }
}
unsafe fn sc_pairs_of_keys(ps: &mut PairScanRs, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let use_probe = if ps.has_keys {
            match sc_leads(ps.btree, ps.skey, err) {
                Ok(leads) => {
                    leads && (ps.keys.len() as f64) * 3500.0 < sift_conn_rows_of(ps.rel) * 130.0
                }
                Err(st) => return st,
            }
        } else {
            false
        };
        if use_probe {
            let cur_cx = sift_cpg_mcxt_current();
            let mut p = ptr::null_mut();
            crate::try_status!(conn_probe_begin_on_rs(
                cur_cx,
                ps.rel.cast(),
                ps.btree,
                ps.skey,
                ps.snap,
                &mut p,
                err,
            ));
            if !ps.km.is_null() {
                conn_probe_codec_rs(p, ps.km, err);
            }
            conn_probe_reads_rs(&mut *p, ps.member, ps.skey);
            let mut scan = SiftConnProbeScanC::default();
            let st = conn_probe_open_rs(p, &mut scan, err);
            sift_pg_base::try_status!(st);
            if !ps.km.is_null() {
                let (st, _) = pg::raw::reader_keymap_release(false, ps.km, err);
                if st != SiftStatus::Ok {
                    let _ = conn_probe_close_rs(&mut scan, err);
                    return st;
                }
            }
            let mut res = SiftStatus::Ok;
            for i in 0..ps.keys.len() {
                ps.cur = ps.keys[i];
                res = conn_probe_key_rs(
                    p,
                    &mut scan,
                    ps.cur,
                    sc_probe_key_cb,
                    core::ptr::from_mut(ps).cast(),
                    err,
                );
                if res != SiftStatus::Ok {
                    break;
                }
            }
            if !ps.km.is_null() {
                pg::raw::reader_keymap_release(true, ps.km, err);
            }
            let cst = conn_probe_close_rs(&mut scan, err);
            sift_pg_base::try_status!(res);
            sift_pg_base::try_status!(cst);
        } else {
            crate::try_status!(conn_scan_pairs_rs(
                crate::conn::pg::probe::ConnScanPairsRsArgs {
                    rel: ps.rel,
                    pred_index: ps.btree,
                    key: ps.member,
                    km1: ps.kma,
                    key2: ps.skey,
                    km2: ps.km,
                    snap: ps.snap,
                    f: sc_scan_pair_cb,
                    arg: core::ptr::from_mut(ps).cast(),
                    err
                }
            ));
        }
        let n = ps.out.len() as c_int;
        if n > 0 {
            let new_n = sift_scope_pairs_distinct(
                opt_slice_mut(ps.out.as_mut_ptr(), (n as u64) as usize),
                n as u64,
            ) as c_int;
            ps.out.truncate(new_n.max(0) as usize);
        }
        SiftStatus::Ok
    }
}
struct ScHopArgs<'a0> {
    mm: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    err: &'a0 mut SiftErrBuf,
}
impl<'a0> ScHopArgs<'a0> {
    #[inline(always)]
    fn new(mm: *mut sift_pg_base::abi::engine::CSiftKeyMap, err: &'a0 mut SiftErrBuf) -> Self {
        Self { mm, err }
    }
}
unsafe fn sc_hop(
    heap: *mut HostRel,
    idx: *mut HostRel,
    spec: *mut sift_abi::handles::SiftAggSpec,
    hop: c_int,
    ps: &mut PairScanRs,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    ScHopArgs { mm, err }: ScHopArgs<'_>,
) -> SiftStatus {
    let c = crate::pg_value!(unsafe {
        pg::raw::scope_relation_index(i64::from(hop), heap, idx.cast(), spec.cast(), err)
    });
    ps.btree = c.0 as u32;
    ps.rel = c.1.cast();
    if hop == 1 {
        ps.member = c.2 as i16;
        ps.skey = c.3 as i16;
        ps.km = km;
    } else {
        ps.skey = c.2 as i16;
        ps.member = c.3 as i16;
        ps.kma = mm;
    }
    SiftStatus::Ok
}
unsafe fn sc_pair_vals_palloc(
    pairs: &[CSiftScopePair],
    key: bool,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> Result<*mut i64, SiftStatus> {
    unsafe {
        let (cnt, mut raw) = (pairs.len(), ptr::null_mut());
        let st = sift_cpg_palloc(
            ptr::null_mut(),
            cnt.max(1) * size_of::<i64>(),
            false,
            &mut raw,
            err,
        );
        st.into_result()?;
        let v = raw.cast::<i64>();
        for (i, p) in pairs.iter().enumerate() {
            *v.add(i) = if key { p.key } else { p.member };
        }
        let uniq = sift_conn_keys_sort_unique(opt_slice_mut(v, (cnt as u32) as usize), cnt as u32);
        *n_out = uniq;
        Ok(v)
    }
}
struct ScKeyPairsArgs<'a0> {
    heap: *mut HostRel,
    idx: *mut HostRel,
    kn: *const c_char,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: c_int,
    err: &'a0 mut SiftErrBuf,
}
unsafe fn sc_key_pairs(
    ScKeyPairsArgs {
        heap,
        idx,
        kn,
        km,
        snap,
        keys,
        nkeys,
        err,
    }: ScKeyPairsArgs<'_>,
) -> Result<Vec<CSiftScopePair>, SiftStatus> {
    unsafe {
        let (st, sc) = pg::raw::scope_specs(idx.cast(), err);
        st.into_result()?;
        let sp = sc as *const SiftScopeSpecsC;
        let ord = sc_ord(sp, kn);
        if ord < 0 {
            let rq = pg::index_state(idx.cast());
            let rname = CStr::from_ptr(rq.3.cast()).to_string_lossy();
            let kname = CStr::from_ptr(kn).to_string_lossy();
            let msg = CString::new(format!("index \"{rname}\" has no scope \"{kname}\""))
                .unwrap_or_default();
            return Err(pg::raw::report(
                21,
                i64::from(ERRCODE_UNDEFINED_OBJECT),
                msg.as_ptr().cast_mut().cast(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                err,
            )
            .0);
        }
        let spec = (*sp).s[ord as usize];
        if nkeys == 0 {
            return Ok(Vec::new());
        }
        let mut sorted = Vec::new();
        let has_keys = !keys.is_null();
        if has_keys && nkeys > 0 {
            sorted.extend_from_slice(core::slice::from_raw_parts(keys, nkeys as usize));
            sorted.sort_unstable();
            sorted.dedup();
        }
        let mut ps = PairScanRs::new(snap, &sorted, has_keys);
        let (st, rc) = pg::raw::scope_relation_index(0, heap, idx.cast(), spec.cast(), err);
        st.into_result()?;
        ps.btree = rc.0 as u32;
        ps.rel = rc.1.cast();
        ps.member = rc.2 as i16;
        ps.skey = rc.3 as i16;
        ps.km = km;
        let (st, tc) = pg::raw::keymap_transient(ps.rel.cast(), i64::from(ps.member), err);
        if st != SiftStatus::Ok {
            sift_cpg_table_close(ps.rel, NO_LOCK);
            return Err(st);
        }
        ps.kma = tc as *mut sift_pg_base::abi::engine::CSiftKeyMap;
        let st = sc_pairs_of_keys(&mut ps, err);
        sift_cpg_table_close(ps.rel, NO_LOCK);
        st.into_result()?;
        let joined = *(spec.byte_add(SCOPE_SPEC_JOINED_OFF).cast::<*mut c_void>());
        if !joined.is_null() {
            let mut run_hop = |hop: i32, scan: &mut PairScanRs| {
                sc_hop(
                    heap,
                    idx,
                    spec.cast(),
                    hop,
                    scan,
                    km,
                    ScHopArgs::new(ps.kma, err),
                )
                .into_result()?;
                let st = sc_pairs_of_keys(scan, err);
                sift_cpg_table_close(scan.rel, NO_LOCK);
                st.into_result()
            };
            let mut g = PairScanRs::new(snap, &sorted, has_keys);
            run_hop(1, &mut g)?;
            let mut vias: Vec<i64> = g.out.iter().map(|p| p.member).collect();
            vias.sort_unstable();
            vias.dedup();
            let mut v = PairScanRs::new(snap, &vias, true);
            run_hop(2, &mut v)?;
            for vp in &v.out {
                let mut lo = g.out.partition_point(|gp| gp.member < vp.key);
                while lo < g.out.len() && g.out[lo].member == vp.key {
                    ps.out.push(CSiftScopePair {
                        member: vp.member,
                        key: g.out[lo].key,
                    });
                    lo += 1;
                }
            }
            let n = ps.out.len() as c_int;
            if n > 0 {
                let new_n = sift_scope_pairs_distinct(
                    opt_slice_mut(ps.out.as_mut_ptr(), (n as u64) as usize),
                    n as u64,
                ) as c_int;
                ps.out.truncate(new_n.max(0) as usize);
            }
        }
        Ok(ps.out)
    }
}
const SCOPE_SPEC_JOINED_OFF: usize = 56;
pub(crate) unsafe fn scope_columns_try(
    index: *mut HostRel,
    key_name: *const c_char,
    kept: *mut c_int,
    all: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sc = crate::pg_value!(pg::raw::scope_specs(index.cast(), err));
        let sp = sc as *const SiftScopeSpecsC;
        let scope = sc_ord(sp, key_name);
        let (_, nq) = crate::leaf::helpers::index_attribute(index, 0);
        let natts = nq.6 as c_int;
        let rc = crate::pg_value!(pg::raw::private_relation(
            index.cast(),
            false,
            core::ptr::null_mut(),
            err
        ));
        let schema = rc.2;
        let scope_cols = rc.0 as usize as *const [bool; SIFT_COL_MAX_COLS];
        let (ncols, cols) = ((*schema).ncols.max(0) as usize, (*schema).cols);
        let mut k = 0;
        if scope >= 0 {
            let row = &*scope_cols.add(scope as usize);
            for a in 1..=natts {
                for (i, d) in opt_slice(cols, ncols).iter().enumerate() {
                    if i32::from(d.attno) == a && (d.flags & SIFT_COLD_DERIVED) == 0 && row[i] {
                        k += 1;
                        break;
                    }
                }
            }
        }
        *all = natts;
        *kept = k;
        SiftStatus::Ok
    }
}
pub(crate) struct ScopeGroupsTryArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) ord: c_int,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: u32,
    pub(crate) n: *mut u32,
    pub(crate) out: *mut *mut i64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn scope_groups_try(
    ScopeGroupsTryArgs {
        heap,
        index,
        ord,
        km,
        snap,
        keys,
        nkeys,
        n,
        out,
        err,
    }: ScopeGroupsTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let sc = crate::pg_value!(pg::raw::scope_specs(index.cast(), err));
        let sp = sc as *const SiftScopeSpecsC;
        let spec = (*sp).s[ord as usize];
        let ks = if keys.is_null() {
            &[]
        } else {
            core::slice::from_raw_parts(keys, nkeys as usize)
        };
        let mut g = PairScanRs::new(snap, ks, !keys.is_null());
        crate::try_status!(sc_hop(
            heap,
            index,
            spec.cast(),
            1,
            &mut g,
            km,
            ScHopArgs::new(ptr::null_mut(), err),
        ));
        let st = sc_pairs_of_keys(&mut g, err);
        sift_cpg_table_close(g.rel, NO_LOCK);
        sift_pg_base::try_status!(st);
        match sc_pair_vals_palloc(&g.out, false, &mut *(n), err) {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) struct ScopeMembersTryArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) key_name: *const c_char,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: c_int,
    pub(crate) n: *mut u32,
    pub(crate) out: *mut *mut i64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn scope_members_try(
    ScopeMembersTryArgs {
        heap,
        index,
        key_name,
        km,
        snap,
        keys,
        nkeys,
        n,
        out,
        err,
    }: ScopeMembersTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let pairs = sift_pg_base::try_status!(
            value,
            sc_key_pairs(crate::leaf::scope_pairs::ScKeyPairsArgs {
                heap,
                idx: index,
                kn: key_name,
                km,
                snap,
                keys,
                nkeys,
                err
            })
        );
        match sc_pair_vals_palloc(&pairs, false, &mut *(n), err) {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) struct ScopeKeyPairsTryArgs<'a0, 'a1> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) key_name: *const c_char,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: c_int,
    pub(crate) n: &'a0 mut u32,
    pub(crate) out: *mut *mut CSiftScopePair,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn scope_key_pairs_try(
    ScopeKeyPairsTryArgs {
        heap,
        index,
        key_name,
        km,
        snap,
        keys,
        nkeys,
        n,
        out,
        err,
    }: ScopeKeyPairsTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let pairs = sift_pg_base::try_status!(
            value,
            sc_key_pairs(crate::leaf::scope_pairs::ScKeyPairsArgs {
                heap,
                idx: index,
                kn: key_name,
                km,
                snap,
                keys,
                nkeys,
                err
            })
        );
        let (cnt, mut raw) = (pairs.len(), ptr::null_mut());
        if cnt > 0 {
            crate::try_status!(sift_cpg_palloc(
                ptr::null_mut(),
                cnt * size_of::<CSiftScopePair>(),
                false,
                &mut raw,
                err,
            ));
            ptr::copy_nonoverlapping(pairs.as_ptr(), raw.cast::<CSiftScopePair>(), cnt);
        }
        *n = cnt as u32;
        *out = raw.cast();
        SiftStatus::Ok
    }
}
