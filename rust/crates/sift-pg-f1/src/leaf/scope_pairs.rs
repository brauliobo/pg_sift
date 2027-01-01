use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, SIFT_COL_MAX_COLS};
use crate::abi::consts_shared::ERRCODE_UNDEFINED_OBJECT;
use crate::col::pg_prim::{sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current};
use crate::conn::pg::dispatch::{
    conn_probe_begin_on_rs, conn_probe_close_rs, conn_probe_codec_rs, conn_probe_key_rs, conn_probe_open_rs,
    conn_probe_reads_rs, conn_scan_pairs_rs, conn_slot_code_rs, sift_conn_rows_of,
};
use crate::leaf::pg;
use crate::scope::SiftScopePairC;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLD_DERIVED;
use sift_abi::handles::SiftScopeSpec;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::borrow::PgRef;
use std::ffi::CString;
#[repr(C)]
struct SiftScopeSpecsC {
    n: c_int,
    _pad: u32,
    s: [*mut c_void; SIFT_SCOPE_MAX],
}
#[derive(Default)]
struct PairScanRs<'a> {
    btree: u32,
    member: i16,
    skey: i16,
    kma: Option<PgRef<'a, CSiftKeyMap>>,
    km: Option<PgRef<'a, CSiftKeyMap>>,
    snap: Option<&'a HostSnap>,
    keys: Option<&'a [i64]>,
    out: Vec<SiftScopePairC>,
}
impl PairScanRs<'_> {
    fn distinct(&mut self) {
        self.out.sort_unstable();
        self.out.dedup();
    }
}
unsafe fn specs(index: &HostRel) -> Result<Option<&SiftScopeSpecsC>, SiftError> {
    unsafe { Ok(pg::run(|eb| pg::raw::scope_specs(index.as_ptr().cast(), eb))?.cast::<SiftScopeSpecsC>().as_ref()) }
}
impl SiftScopeSpecsC {
    fn ordinal(&self, want: &CStr) -> Option<usize> {
        self.s.iter().take(self.n.max(0) as usize).position(|&spec| unsafe {
            spec.cast::<*const c_char>().as_ref().is_some_and(|&p| !p.is_null() && CStr::from_ptr(p) == want)
        })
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
unsafe fn sc_pairs_of_keys(rel: &HostRel, ps: &mut PairScanRs<'_>) -> Result<(), SiftError> {
    unsafe {
        let probe = if let (Some(keys), Some(snap)) = (ps.keys, ps.snap) {
            (sc_leads(ps.btree, ps.skey)? && (keys.len() as f64) * 3500.0 < sift_conn_rows_of(rel.as_ptr()) * 130.0)
                .then_some((keys, snap))
        } else {
            None
        };
        if let Some((keys, snap)) = probe {
            let p = conn_probe_begin_on_rs(
                sift_pg_base::pg::context(sift_cpg_mcxt_current()),
                rel.as_ptr().cast(),
                ps.btree,
                ps.skey,
                snap,
            )?;
            if let Some(km) = ps.km {
                conn_probe_codec_rs(&mut *p, km.as_ptr());
            }
            conn_probe_reads_rs(&mut *p, ps.member, ps.skey);
            let mut scan = conn_probe_open_rs(&*p)?;
            if let Some(km) = ps.km {
                if let Err(e) = pg::run(|eb| pg::raw::reader_keymap_release(false, km.as_ptr(), eb)) {
                    let _ = conn_probe_close_rs(&mut scan);
                    return Err(e);
                }
            }
            let mut res = Ok(());
            let (member, kma, out) = (ps.member, ps.kma.map_or(ptr::null_mut(), PgRef::as_ptr), &mut ps.out);
            for &key in keys {
                let mut add = |slot: *mut c_void| {
                    let row = sift_pg_base::pg::TableRow::new(&mut *slot.cast());
                    out.extend(conn_slot_code_rs(row, member, kma)?.map(|member| SiftScopePairC { member, key }));
                    Ok(true)
                };
                res = conn_probe_key_rs(&*p, &mut scan, key, &mut add);
                if res.is_err() {
                    break;
                }
            }
            if let Some(km) = ps.km {
                let _ = pg::run(|eb| pg::raw::reader_keymap_release(true, km.as_ptr(), eb));
            }
            let cres = conn_probe_close_rs(&mut scan);
            res.and(cres)?;
        } else {
            let (keys, out) = (ps.keys, &mut ps.out);
            let mut add = |member, key| {
                if keys.is_none_or(|keys| keys.binary_search(&key).is_ok()) {
                    out.push(SiftScopePairC { member, key });
                }
                Ok(())
            };
            conn_scan_pairs_rs(
                rel.as_ptr(),
                ps.btree,
                ps.member,
                ps.kma.map_or(ptr::null_mut(), PgRef::as_ptr),
                ps.skey,
                ps.km.map_or(ptr::null_mut(), PgRef::as_ptr),
                ps.snap.map_or(ptr::null_mut(), |s| s.as_ptr()),
                &mut add,
            )?;
        }
        ps.distinct();
        Ok(())
    }
}
unsafe fn sc_hop<'a>(
    heap: &HostRel,
    idx: &HostRel,
    spec: PgRef<'_, SiftScopeSpec>,
    hop: c_int,
    ps: &mut PairScanRs<'a>,
    km: Option<PgRef<'a, CSiftKeyMap>>,
    mm: Option<PgRef<'a, CSiftKeyMap>>,
) -> Result<(), SiftError> {
    let c = pg::run(|err| unsafe {
        pg::raw::scope_relation_index(i64::from(hop), heap.as_ptr(), idx.as_ptr().cast(), spec.as_ptr(), err)
    })?;
    ps.btree = c.0 as u32;
    let rel = unsafe { sift_pg_base::pg::OpenRel::from_open(c.1.cast()) }
        .ok_or_else(|| SiftError::invariant("scope scan did not open its relation"))?;
    if hop == 0 || hop == 1 {
        ps.member = c.2 as i16;
        ps.skey = c.3 as i16;
        ps.km = km;
        if hop == 0 {
            let map =
                pg::run(|err| unsafe { pg::raw::keymap_transient(rel.as_ptr().cast(), i64::from(ps.member), err) })?;
            ps.kma = unsafe { PgRef::from_raw(map.cast()) };
        }
    } else {
        ps.skey = c.2 as i16;
        ps.member = c.3 as i16;
        ps.kma = mm;
    }
    unsafe { sc_pairs_of_keys(&rel, ps) }
}
pub(crate) unsafe fn scope_key_pairs(
    heap: &HostRel,
    idx: &HostRel,
    name: Option<&CStr>,
    km: Option<PgRef<'_, CSiftKeyMap>>,
    snap: Option<&HostSnap>,
    keys: Option<&[i64]>,
) -> Result<Vec<SiftScopePairC>, SiftError> {
    unsafe {
        let spec = specs(idx)?.and_then(|sp| {
            name.and_then(|n| sp.ordinal(n)).and_then(|i| PgRef::<SiftScopeSpec>::from_raw(sp.s[i].cast()))
        });
        let Some(spec) = spec else {
            let rq = pg::index_state(idx.as_ptr().cast());
            let rname = sift_pg_base::cstr::cstr_lossy(rq.3.cast());
            let kname = name.unwrap_or(c"").to_string_lossy();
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
            return Err(SiftError::invariant("missing scope was not reported"));
        };
        if keys.is_some_and(<[i64]>::is_empty) {
            return Ok(Vec::new());
        }
        let mut sorted = keys.map(<[i64]>::to_vec);
        if let Some(values) = &mut sorted {
            values.sort_unstable();
            values.dedup();
        }
        let mut ps = PairScanRs { snap, keys: sorted.as_deref(), ..Default::default() };
        sc_hop(heap, idx, spec, 0, &mut ps, km, None)?;
        let joined = *spec.as_ptr().byte_add(SCOPE_SPEC_JOINED_OFF).cast::<*mut c_void>();
        if !joined.is_null() {
            let mut g = PairScanRs { snap, keys: sorted.as_deref(), ..Default::default() };
            sc_hop(heap, idx, spec, 1, &mut g, km, ps.kma)?;
            let mut vias: Vec<i64> = g.out.iter().map(|p| p.member).collect();
            vias.dedup();
            let mut v = PairScanRs { snap, keys: Some(&vias), ..Default::default() };
            sc_hop(heap, idx, spec, 2, &mut v, km, ps.kma)?;
            for vp in &v.out {
                let lo = g.out.partition_point(|gp| gp.member < vp.key);
                for gp in g.out[lo..].iter().take_while(|gp| gp.member == vp.key) {
                    ps.out.push(SiftScopePairC { member: vp.member, key: gp.key });
                }
            }
            ps.distinct();
        }
        Ok(ps.out)
    }
}
const SCOPE_SPEC_JOINED_OFF: usize = 56;
pub(crate) unsafe fn scope_columns(index: &HostRel, name: Option<&CStr>) -> Result<(c_int, c_int), SiftError> {
    unsafe {
        let scope = specs(index)?.and_then(|sp| name.and_then(|n| sp.ordinal(n)));
        let (_, nq) = crate::leaf::helpers::index_attribute(index, 0);
        let natts = nq.6 as c_int;
        let rc = pg::run(|eb| pg::raw::private_relation(index.as_ptr().cast(), false, core::ptr::null_mut(), eb))?;
        let schema = crate::abi::views::F1SchemaView::from_ref(&*rc.2);
        let scope_cols = core::ptr::with_exposed_provenance::<[bool; SIFT_COL_MAX_COLS]>(rc.0 as usize);
        let mut k = 0;
        if let Some(scope) = scope {
            let row = &*scope_cols.add(scope);
            for a in 1..=natts {
                for (i, d) in schema.cols().iter().enumerate() {
                    if i32::from(d.attno) == a && (d.flags & SIFT_COLD_DERIVED) == 0 && row[i] {
                        k += 1;
                        break;
                    }
                }
            }
        }
        Ok((k, natts))
    }
}
pub(crate) unsafe fn scope_groups(
    heap: &HostRel,
    index: &HostRel,
    ord: c_int,
    km: Option<PgRef<'_, CSiftKeyMap>>,
    snap: &HostSnap,
    keys: Option<&[i64]>,
) -> Result<Vec<SiftScopePairC>, SiftError> {
    unsafe {
        let spec = specs(index)?
            .and_then(|sp| sp.s.get(ord as usize))
            .and_then(|p| PgRef::from_raw(p.cast()))
            .ok_or_else(|| SiftError::invariant("missing scope for group lookup"))?;
        let mut scan = PairScanRs { snap: Some(snap), keys, ..Default::default() };
        sc_hop(heap, index, spec, 1, &mut scan, km, None)?;
        Ok(scan.out)
    }
}
