use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, SIFT_COL_MAX_COLS};
use crate::abi::consts_shared::ERRCODE_UNDEFINED_OBJECT;
use crate::col::pg_prim::{sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current};
use crate::conn::keys_probe::sift_conn_keys_sort_unique;
use crate::conn::pg::dispatch::{
    conn_probe_begin_on_rs, conn_probe_close_rs, conn_probe_codec_rs, conn_probe_key_rs, conn_probe_open_rs,
    conn_probe_reads_rs, conn_scan_pairs_rs, conn_slot_code_rs, sift_conn_rows_of,
};
use crate::leaf::pg;
use crate::scan::point_scope::sift_scope_pairs_distinct;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLD_DERIVED;
use sift_abi::ffi::CSiftScopePair;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use std::ffi::CString;
#[repr(C)]
struct SiftScopeSpecsC {
    n: c_int,
    _pad: u32,
    s: [*mut c_void; SIFT_SCOPE_MAX],
}
struct PairScanRs {
    btree: u32,
    member: i16,
    skey: i16,
    kma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut sift_abi::HostSnap,
    keys: Vec<i64>,
    has_keys: bool,
    out: Vec<CSiftScopePair>,
}
impl PairScanRs {
    fn new(snap: *mut sift_abi::HostSnap, keys: &[i64], has_keys: bool) -> Self {
        Self {
            btree: 0,
            member: 0,
            skey: 0,
            kma: ptr::null_mut(),
            km: ptr::null_mut(),
            snap,
            keys: keys.to_vec(),
            has_keys,
            out: Vec::new(),
        }
    }
}
unsafe fn sc_ord(sp: *const SiftScopeSpecsC, kn: *const c_char) -> c_int {
    unsafe {
        if sp.is_null() || kn.is_null() {
            return -1;
        }
        let want = CStr::from_ptr(kn);
        let n = ((*sp).n.max(0) as usize).min(SIFT_SCOPE_MAX);
        for i in 0..n {
            let s = (*sp).s[i];
            if s.is_null() {
                continue;
            }
            let name_p = *s.cast::<*const c_char>();
            if !name_p.is_null() && CStr::from_ptr(name_p) == want {
                return i as c_int;
            }
        }
        -1
    }
}
unsafe fn sc_leads(bt: u32, att: i16) -> Result<bool, SiftError> {
    unsafe {
        let rel =
            crate::common::host_out(ptr::null_mut(), |out, err| sift_cpg_index_open(bt, ACCESS_SHARE_LOCK, out, err))?;
        let (_, kq) = crate::leaf::helpers::index_attribute(&*rel, 0);
        let first_att = kq.1 as i16;
        sift_cpg_index_close(rel, NO_LOCK);
        Ok(first_att == att)
    }
}
unsafe fn sc_pairs_of_keys(rel: &HostRel, ps: &mut PairScanRs) -> Result<(), SiftError> {
    unsafe {
        let use_probe = if ps.has_keys {
            sc_leads(ps.btree, ps.skey)? && (ps.keys.len() as f64) * 3500.0 < sift_conn_rows_of(rel.as_ptr()) * 130.0
        } else {
            false
        };
        if use_probe {
            let p = conn_probe_begin_on_rs(
                sift_pg_base::pg::context(sift_cpg_mcxt_current()),
                rel.as_ptr().cast(),
                ps.btree,
                ps.skey,
                &*ps.snap,
            )?;
            if !ps.km.is_null() {
                conn_probe_codec_rs(&mut *p, ps.km);
            }
            conn_probe_reads_rs(&mut *p, ps.member, ps.skey);
            let mut scan = conn_probe_open_rs(&*p)?;
            if !ps.km.is_null() {
                if let Err(e) = pg::run(|eb| pg::raw::reader_keymap_release(false, ps.km, eb)) {
                    let _ = conn_probe_close_rs(&mut scan);
                    return Err(e);
                }
            }
            let mut res = Ok(());
            let (member, kma, out) = (ps.member, ps.kma, &mut ps.out);
            for &key in &ps.keys {
                let mut add = |slot: *mut c_void| {
                    let row = sift_pg_base::pg::TableRow::new(&mut *slot.cast());
                    out.extend(conn_slot_code_rs(row, member, kma)?.map(|member| CSiftScopePair { member, key }));
                    Ok(true)
                };
                res = conn_probe_key_rs(&*p, &mut scan, key, &mut add);
                if res.is_err() {
                    break;
                }
            }
            if !ps.km.is_null() {
                let _ = pg::run(|eb| pg::raw::reader_keymap_release(true, ps.km, eb));
            }
            let cres = conn_probe_close_rs(&mut scan);
            res.and(cres)?;
        } else {
            let (keys, out) = (ps.has_keys.then_some(&ps.keys), &mut ps.out);
            let mut add = |member, key| {
                if keys.is_none_or(|keys| keys.binary_search(&key).is_ok()) {
                    out.push(CSiftScopePair { member, key });
                }
                Ok(())
            };
            conn_scan_pairs_rs(rel.as_ptr(), ps.btree, ps.member, ps.kma, ps.skey, ps.km, ps.snap, &mut add)?;
        }
        let n = ps.out.len() as c_int;
        if n > 0 {
            let new_n =
                sift_scope_pairs_distinct(opt_slice_mut(ps.out.as_mut_ptr(), (n as u64) as usize), n as u64) as c_int;
            ps.out.truncate(new_n.max(0) as usize);
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn sc_hop(
    heap: &HostRel,
    idx: &HostRel,
    spec: *mut sift_abi::handles::SiftAggSpec,
    hop: c_int,
    ps: &mut PairScanRs,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    mm: *mut sift_pg_base::abi::engine::CSiftKeyMap,
) -> Result<(), SiftError> {
    let c = pg::run(|err| unsafe {
        pg::raw::scope_relation_index(i64::from(hop), heap.as_ptr(), idx.as_ptr().cast(), spec.cast(), err)
    })?;
    ps.btree = c.0 as u32;
    let rel = unsafe { sift_pg_base::pg::OpenRel::from_open(c.1.cast()) }
        .ok_or_else(|| SiftError::invariant("scope scan did not open its relation"))?;
    if hop == 0 || hop == 1 {
        ps.member = c.2 as i16;
        ps.skey = c.3 as i16;
        ps.km = km;
        if hop == 0 {
            ps.kma =
                pg::run(|err| unsafe { pg::raw::keymap_transient(rel.as_ptr().cast(), i64::from(ps.member), err) })?
                    .cast();
        }
    } else {
        ps.skey = c.2 as i16;
        ps.member = c.3 as i16;
        ps.kma = mm;
    }
    unsafe { sc_pairs_of_keys(&rel, ps) }
}
unsafe fn sc_pair_vals_palloc(pairs: &[CSiftScopePair], key: bool) -> Result<(*mut i64, u32), SiftError> {
    unsafe {
        let cnt = pairs.len();
        let v =
            crate::common::pg_alloc_aligned(ptr::null_mut(), cnt.max(1) * size_of::<i64>(), 8, false)?.cast::<i64>();
        for (i, p) in pairs.iter().enumerate() {
            *v.add(i) = if key { p.key } else { p.member };
        }
        let uniq = sift_conn_keys_sort_unique(opt_slice_mut(v, cnt), cnt as u32);
        Ok((v, uniq))
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn sc_key_pairs(
    heap: &HostRel,
    idx: &HostRel,
    kn: *const c_char,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: Option<&sift_abi::HostSnap>,
    keys: *const i64,
    nkeys: c_int,
) -> Result<Vec<CSiftScopePair>, SiftError> {
    unsafe {
        let sc = pg::run(|err| pg::raw::scope_specs(idx.as_ptr().cast(), err))?;
        let sp = sc as *const SiftScopeSpecsC;
        let ord = sc_ord(sp, kn);
        if ord < 0 {
            let rq = pg::index_state(idx.as_ptr().cast());
            let rname = sift_pg_base::cstr::cstr_lossy(rq.3.cast());
            let kname = sift_pg_base::cstr::cstr_lossy(kn);
            let msg = CString::new(format!("index \"{rname}\" has no scope \"{kname}\"")).unwrap_or_default();
            pg::run(|err| {
                pg::raw::report(
                    21,
                    i64::from(ERRCODE_UNDEFINED_OBJECT),
                    msg.as_ptr().cast(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    err,
                )
            })?;
        }
        let spec = (*sp).s[ord as usize];
        if nkeys == 0 {
            return Ok(Vec::new());
        }
        let mut sorted = Vec::new();
        let has_keys = !keys.is_null();
        if has_keys && nkeys > 0 {
            sorted.extend_from_slice(crate::guard::opt_slice(keys, nkeys.max(0) as usize));
            sorted.sort_unstable();
            sorted.dedup();
        }
        let mut ps = PairScanRs::new(
            match snap {
                Some(r) => r.as_ptr(),
                None => ::core::ptr::null_mut(),
            },
            &sorted,
            has_keys,
        );
        sc_hop(heap, idx, spec.cast(), 0, &mut ps, km, ptr::null_mut())?;
        let joined = *(spec.byte_add(SCOPE_SPEC_JOINED_OFF).cast::<*mut c_void>());
        if !joined.is_null() {
            let run_hop = |hop: i32, scan: &mut PairScanRs| -> Result<(), SiftError> {
                sc_hop(heap, idx, spec.cast(), hop, scan, km, ps.kma)
            };
            let mut g = PairScanRs::new(
                match snap {
                    Some(r) => r.as_ptr(),
                    None => ::core::ptr::null_mut(),
                },
                &sorted,
                has_keys,
            );
            run_hop(1, &mut g)?;
            let mut vias: Vec<i64> = g.out.iter().map(|p| p.member).collect();
            vias.sort_unstable();
            vias.dedup();
            let mut v = PairScanRs::new(
                match snap {
                    Some(r) => r.as_ptr(),
                    None => ::core::ptr::null_mut(),
                },
                &vias,
                true,
            );
            run_hop(2, &mut v)?;
            for vp in &v.out {
                let lo = g.out.partition_point(|gp| gp.member < vp.key);
                for gp in g.out[lo..].iter().take_while(|gp| gp.member == vp.key) {
                    ps.out.push(CSiftScopePair { member: vp.member, key: gp.key });
                }
            }
            let n = ps.out.len() as c_int;
            if n > 0 {
                let new_n = sift_scope_pairs_distinct(opt_slice_mut(ps.out.as_mut_ptr(), (n as u64) as usize), n as u64)
                    as c_int;
                ps.out.truncate(new_n.max(0) as usize);
            }
        }
        Ok(ps.out)
    }
}
const SCOPE_SPEC_JOINED_OFF: usize = 56;
pub(crate) unsafe fn scope_columns_try(
    index: &HostRel,
    key_name: *const c_char,
    kept: *mut c_int,
    all: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let sc = pg::run(|eb| pg::raw::scope_specs(index.as_ptr().cast(), eb))?;
            let sp = sc as *const SiftScopeSpecsC;
            let scope = sc_ord(sp, key_name);
            let (_, nq) = crate::leaf::helpers::index_attribute(index, 0);
            let natts = nq.6 as c_int;
            let rc = pg::run(|eb| pg::raw::private_relation(index.as_ptr().cast(), false, core::ptr::null_mut(), eb))?;
            let schema = crate::abi::views::F1SchemaView::from_ref(&*rc.2);
            let scope_cols = core::ptr::with_exposed_provenance::<[bool; SIFT_COL_MAX_COLS]>(rc.0 as usize);
            let mut k = 0;
            if scope >= 0 {
                let row = &*scope_cols.add(scope as usize);
                for a in 1..=natts {
                    for (i, d) in schema.cols().iter().enumerate() {
                        if i32::from(d.attno) == a && (d.flags & SIFT_COLD_DERIVED) == 0 && row[i] {
                            k += 1;
                            break;
                        }
                    }
                }
            }
            *all = natts;
            *kept = k;
            Ok(())
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scope_groups_try(
    heap: &HostRel,
    index: &HostRel,
    ord: c_int,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: Option<&sift_abi::HostSnap>,
    keys: *const i64,
    nkeys: u32,
    n: *mut u32,
    out: *mut *mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let sc = pg::run(|eb| pg::raw::scope_specs(index.as_ptr().cast(), eb))?;
            let sp = sc as *const SiftScopeSpecsC;
            let spec = (*sp).s[ord as usize];
            let ks = if keys.is_null() { &[] } else { crate::guard::opt_slice(keys, nkeys as usize) };
            let mut g = PairScanRs::new(snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), ks, !keys.is_null());
            sc_hop(heap, index, spec.cast(), 1, &mut g, km, ptr::null_mut())?;
            let (p, uniq) = sc_pair_vals_palloc(&g.out, false)?;
            *n = uniq;
            *out = p;
            Ok(())
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scope_members_try(
    heap: &HostRel,
    index: &HostRel,
    key_name: *const c_char,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: &sift_abi::HostSnap,
    keys: *const i64,
    nkeys: c_int,
    n: *mut u32,
    out: *mut *mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let pairs = sc_key_pairs(heap, index, key_name, km, Some(snap), keys, nkeys)?;
            let (p, uniq) = sc_pair_vals_palloc(&pairs, false)?;
            *n = uniq;
            *out = p;
            Ok(())
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scope_key_pairs_try(
    heap: &HostRel,
    index: &HostRel,
    key_name: *const c_char,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: Option<&sift_abi::HostSnap>,
    keys: *const i64,
    nkeys: c_int,
    n: &mut u32,
    out: *mut *mut CSiftScopePair,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let pairs = sc_key_pairs(heap, index, key_name, km, snap, keys, nkeys)?;
            let cnt = pairs.len();
            let raw = if cnt > 0 {
                let p = crate::common::pg_alloc_aligned(ptr::null_mut(), cnt * size_of::<CSiftScopePair>(), 8, false)?;
                sift_pg_base::guard::copy_opt(pairs.as_ptr(), p.cast::<CSiftScopePair>(), cnt);
                p
            } else {
                ptr::null_mut()
            };
            *n = cnt as u32;
            *out = raw.cast();
            Ok(())
        })
    }
}
