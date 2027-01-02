use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::abi::consts::SIFT_COL_MAX_COLS;
use crate::abi::consts_shared::ERRCODE_UNDEFINED_OBJECT;
use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::conn::pg::dispatch::{
    conn_probe_begin_on_rs, conn_probe_close_rs, conn_probe_codec_rs, conn_probe_key_rs, conn_probe_open_rs,
    conn_probe_reads_rs, conn_scan_pairs_rs, conn_slot_code_rs, sift_conn_rows_of,
};
use crate::leaf::pg;
use crate::scope::SiftScopePairC;
use core::ffi::{CStr, c_char, c_int, c_void};
use sift_abi::col::SIFT_COLD_DERIVED;
use sift_abi::handles::SiftScopeSpec;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel};
use std::ffi::CString;
#[repr(C)]
struct SiftScopeSpecHead {
    key_name: *const c_char,
    _fk: *const c_char,
    _rel_ptrs: [usize; 5],
    joined: *mut c_void,
}
#[repr(C)]
struct SiftScopeSpecsC<'a> {
    n: c_int,
    _pad: u32,
    s: [Option<PgRef<'a, SiftScopeSpec>>; SIFT_SCOPE_MAX],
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
fn specs(index: &HostRel) -> Result<Option<&SiftScopeSpecsC<'_>>, SiftError> {
    unsafe { Ok(pg::scope_specs(index)?.cast::<SiftScopeSpecsC<'_>>().as_ref()) }
}
impl SiftScopeSpecsC<'_> {
    fn ordinal(&self, want: &CStr) -> Option<usize> {
        self.s.iter().take(self.n.max(0) as usize).position(|&spec| unsafe {
            spec.is_some_and(|spec| {
                let name = (*spec.as_ptr().cast::<SiftScopeSpecHead>()).key_name;
                !name.is_null() && CStr::from_ptr(name) == want
            })
        })
    }
}
fn sc_leads(bt: u32, att: i16) -> Result<bool, SiftError> {
    let rel = OpenRel::<IndexRel>::open(bt, LockMode::ACCESS_SHARE)?.locked_to_commit();
    let (_, kq) = crate::leaf::helpers::index_attribute(&rel, 0);
    Ok(kq.1 as i16 == att)
}
fn sc_pairs_of_keys(rel: &HostRel, ps: &mut PairScanRs<'_>) -> Result<(), SiftError> {
    unsafe {
        let probe = if let (Some(keys), Some(snap)) = (ps.keys, ps.snap) {
            (sc_leads(ps.btree, ps.skey)? && (keys.len() as f64) * 3500.0 < sift_conn_rows_of(Some(rel)) * 130.0)
                .then_some((keys, snap))
        } else {
            None
        };
        if let Some((keys, snap)) = probe {
            let p = conn_probe_begin_on_rs(
                sift_pg_base::pg::context(sift_cpg_mcxt_current()),
                rel,
                ps.btree,
                ps.skey,
                snap,
            )?;
            if let Some(km) = ps.km {
                conn_probe_codec_rs(&mut *p, km);
            }
            conn_probe_reads_rs(&mut *p, ps.member, ps.skey);
            let mut scan = conn_probe_open_rs(&*p)?;
            let (member, kma, out) = (ps.member, ps.kma, &mut ps.out);
            let result = crate::conn::pg::probe::with_keymap(ps.km, || {
                for &key in keys {
                    conn_probe_key_rs(p, &mut scan, key, &mut |slot| {
                        let row = sift_pg_base::pg::TableRow::new(slot);
                        out.extend(conn_slot_code_rs(row, member, kma)?.map(|member| SiftScopePairC { member, key }));
                        Ok(true)
                    })?;
                }
                Ok(())
            });
            result.and(conn_probe_close_rs(&mut scan))?;
        } else {
            let (keys, out) = (ps.keys, &mut ps.out);
            let mut add = |member, key| {
                if keys.is_none_or(|keys| keys.binary_search(&key).is_ok()) {
                    out.push(SiftScopePairC { member, key });
                }
                Ok(())
            };
            conn_scan_pairs_rs(Some(rel), ps.btree, ps.member, ps.kma, ps.skey, ps.km, ps.snap, &mut add)?;
        }
        ps.distinct();
        Ok(())
    }
}
fn sc_hop<'a>(
    heap: &HostRel,
    idx: &HostRel,
    spec: PgRef<'_, SiftScopeSpec>,
    hop: c_int,
    ps: &mut PairScanRs<'a>,
    km: Option<PgRef<'a, CSiftKeyMap>>,
    mm: Option<PgRef<'a, CSiftKeyMap>>,
) -> Result<(), SiftError> {
    unsafe {
        let c = pg::scope_relation_index(i64::from(hop), heap, idx, &mut *spec.as_ptr())?;
        ps.btree = c.0 as u32;
        let rel = sift_pg_base::pg::OpenRel::from_open(c.1.cast())
            .ok_or_else(|| SiftError::invariant("scope scan did not open its relation"))?;
        if hop == 0 || hop == 1 {
            ps.member = c.2 as i16;
            ps.skey = c.3 as i16;
            ps.km = km;
            if hop == 0 {
                let map = pg::keymap_transient(&rel, i64::from(ps.member))?;
                ps.kma = PgRef::from_raw(map.cast());
            }
        } else {
            ps.skey = c.2 as i16;
            ps.member = c.3 as i16;
            ps.kma = mm;
        }
        sc_pairs_of_keys(&rel, ps)
    }
}
pub(crate) fn scope_key_pairs(
    heap: &HostRel,
    idx: &HostRel,
    name: Option<&CStr>,
    km: Option<PgRef<'_, CSiftKeyMap>>,
    snap: Option<&HostSnap>,
    keys: Option<&[i64]>,
) -> Result<Vec<SiftScopePairC>, SiftError> {
    unsafe {
        let spec = specs(idx)?.and_then(|sp| name.and_then(|n| sp.ordinal(n)).and_then(|i| sp.s[i]));
        let Some(spec) = spec else {
            let rq = pg::index_state(idx);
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
        let joined = (*spec.as_ptr().cast::<SiftScopeSpecHead>()).joined;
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
pub(crate) fn scope_columns(index: &HostRel, name: Option<&CStr>) -> Result<(c_int, c_int), SiftError> {
    unsafe {
        let scope = specs(index)?.and_then(|sp| name.and_then(|n| sp.ordinal(n)));
        let (_, nq) = crate::leaf::helpers::index_attribute(index, 0);
        let natts = nq.6 as c_int;
        let rc = pg::run(|eb| pg::raw::private_relation(index.as_ptr().cast(), false, core::ptr::null_mut(), eb))?;
        let schema = crate::abi::views::F1SchemaView::from_ref(&*rc.2);
        let scope_cols = core::ptr::with_exposed_provenance::<[bool; SIFT_COL_MAX_COLS]>(rc.0 as usize);
        let mut k = 0;
        if let Some(scope) = scope {
            let row = &crate::guard::opt_slice(scope_cols, scope + 1)[scope];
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
pub(crate) fn scope_groups(
    heap: &HostRel,
    index: &HostRel,
    ord: c_int,
    km: Option<PgRef<'_, CSiftKeyMap>>,
    snap: &HostSnap,
    keys: Option<&[i64]>,
) -> Result<Vec<SiftScopePairC>, SiftError> {
    let spec = specs(index)?
        .and_then(|sp| sp.s.get(ord as usize))
        .copied()
        .flatten()
        .ok_or_else(|| SiftError::invariant("missing scope for group lookup"))?;
    let mut scan = PairScanRs { snap: Some(snap), keys, ..Default::default() };
    sc_hop(heap, index, spec, 1, &mut scan, km, None)?;
    Ok(scan.out)
}
