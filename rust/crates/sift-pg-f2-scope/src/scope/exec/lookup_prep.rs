pub(crate) use crate::f2::scope::common::SCOPE_LOOKUP_MAX_KEYS;
use crate::f2::scope::common::{Datum, Oid, ScopeAggAccC, ScopeAggDesc, ScopeSpecInfo, read_spec_info};
use crate::scope::exec::run::lookup::{LookupHost, LookupRead, LookupRow};
use crate::shared::SiftMeasMaskC;
use core::mem::size_of;
use sift_f2_agg::scope::merge_lookup::{
    SCOPE_LKEY_DIM_INT, SCOPE_LKEY_MEMBER, fmix64, lookup_table_array_bytes, mix_hash_component,
};
const SIFT_SCOPE_LOOKUP_MAX_ROWS: usize = 16384;
pub(crate) use crate::f2::scope::common::SIFT_SCOPE_LAYOUT_MEAS;
#[inline]
const fn lkey_is_int(kind: u8) -> bool {
    kind == SCOPE_LKEY_DIM_INT || kind == SCOPE_LKEY_MEMBER
}
#[derive(Copy, Clone, Debug, Default)]
pub struct LookupJoinSpec {
    pub nkeys: i32,
    pub nout: i32,
    pub left: bool,
    pub key_kind: [u8; SCOPE_LOOKUP_MAX_KEYS],
    pub key_dim: [i32; SCOPE_LOOKUP_MAX_KEYS],
    pub key_coll: [Oid; SCOPE_LOOKUP_MAX_KEYS],
}
#[derive(Copy, Clone, Debug, Default)]
pub struct LookupGroupSpec {
    pub lookup: i32,
    pub attr: i32,
    pub is_key: bool,
    pub has_map_key: bool,
    pub typid: Oid,
    pub coll: Oid,
}
#[derive(Debug)]
pub(crate) struct LookupTable {
    pub(crate) nkeys: usize,
    pub(crate) nout: usize,
    pub(crate) key_kind: [u8; SCOPE_LOOKUP_MAX_KEYS],
    pub(crate) key_coll: [Oid; SCOPE_LOOKUP_MAX_KEYS],
    pub(crate) cap: usize,
    pub(crate) nrows: usize,
    pub(crate) has_dups: bool,
    pub(crate) used: Vec<u8>,
    pub(crate) ikeys: Vec<i64>,
    pub(crate) tkeys: Vec<Datum>,
    pub(crate) vals: Vec<Datum>,
    pub(crate) nulls: Vec<bool>,
}
#[derive(Debug)]
pub struct LookupState {
    pub(crate) host: LookupHost,
    pub(crate) tables: Vec<LookupTable>,
    pub(crate) group_specs: Vec<LookupGroupSpec>,
    pub(crate) group_null_val: Vec<Datum>,
    pub(crate) group_null_isnull: Vec<bool>,
    pub(crate) map_key_datums: Vec<Datum>,
    pub(crate) map_null_vals: Vec<Vec<Datum>>,
    pub(crate) map_null_nulls: Vec<Vec<bool>>,
}
pub(crate) struct LookupBucket {
    pub(crate) map_grp: i32,
    pub(crate) bucket: i32,
    pub(crate) member_id: i64,
    pub(crate) dvals: Vec<Datum>,
    pub(crate) dnulls: Vec<bool>,
    pub(crate) lvals: Vec<Datum>,
    pub(crate) lnulls: Vec<bool>,
    pub(crate) has_rows: bool,
    pub(crate) map_gen: u32,
    pub(crate) aggs: Vec<ScopeAggAccC>,
}
pub(crate) struct LookupAccum {
    pub(crate) key: Datum,
    pub(crate) grain: u32,
    pub(crate) slot_grp: [i32; SIFT_SCOPE_LAYOUT_MEAS],
    pub(crate) grp_rep: [i32; SIFT_SCOPE_LAYOUT_MEAS],
    pub(crate) ht_cap: usize,
    pub(crate) ht: Vec<u32>,
    pub(crate) buckets: Vec<LookupBucket>,
    pub(crate) entry_sz: usize,
    pub(crate) budget: usize,
    pub(crate) dvals: Vec<Datum>,
    pub(crate) dnulls: Vec<bool>,
    pub(crate) lvals: Vec<Datum>,
    pub(crate) lnulls: Vec<bool>,
    pub(crate) float_meas: SiftMeasMaskC,
    pub(crate) has_float_meas: bool,
    pub(crate) has_dist: bool,
    pub(crate) member_seq: i32,
    pub(crate) map_gen: u32,
    pub(crate) aggs_desc: Vec<ScopeAggDesc>,
    pub(crate) lookup_specs: Vec<LookupJoinSpec>,
}
pub(crate) use crate::f2::scope::exec::run::execution::*;
pub(crate) fn table_tuple_hash(
    host: &LookupHost,
    tbl: &LookupTable,
    ik: &[i64],
    tk: &[Datum],
) -> Result<u32, sift_host::SiftError> {
    let mut hash = 0u32;
    for j in 0..tbl.nkeys {
        let h = if lkey_is_int(tbl.key_kind[j]) {
            fmix64(ik[j] as u64) as u32
        } else {
            // SAFETY: a key that is no number is a text.
            unsafe { host.text_hash(tbl.key_coll[j], tk[j]) }?
        };
        hash = mix_hash_component(hash, h, ((j + 1) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    }
    Ok(hash)
}
pub(crate) fn table_tuple_eq(
    host: &LookupHost,
    tbl: &LookupTable,
    slot: usize,
    ik: &[i64],
    tk: &[Datum],
) -> Result<bool, sift_host::SiftError> {
    let base = slot * tbl.nkeys;
    for j in 0..tbl.nkeys {
        if lkey_is_int(tbl.key_kind[j]) {
            if tbl.ikeys[base + j] != ik[j] {
                return Ok(false);
            }
        // SAFETY: a key that is no number is a text.
        } else if !unsafe { host.text_eq(tbl.key_coll[j], tbl.tkeys[base + j], tk[j]) }? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn table_insert(
    host: &LookupHost,
    tbl: &mut LookupTable,
    used_bytes: &mut usize,
    budget: usize,
    row: &LookupRow,
) -> Result<bool, sift_host::SiftError> {
    let LookupRow { ints: ik, texts: tk, vals, nulls } = row;
    let (nk, no) = (tbl.nkeys, tbl.nout);
    if tbl.nrows * 2 >= tbl.cap {
        let old_cap = tbl.cap;
        let new_cap = old_cap * 2;
        let old_bytes = lookup_table_array_bytes(old_cap as u32, nk, no);
        let new_bytes = lookup_table_array_bytes(new_cap as u32, nk, no);
        if *used_bytes + new_bytes > budget {
            return Ok(false);
        }
        let mut nused = vec![0u8; new_cap];
        let mut nik = vec![0i64; new_cap * nk];
        let mut ntk = vec![0usize; new_cap * nk];
        let mut nv = vec![0usize; new_cap * no];
        let mut nn = vec![false; new_cap * no];
        let nmask = new_cap - 1;
        for i in 0..old_cap {
            if tbl.used[i] == 0 {
                continue;
            }
            let h0 = table_tuple_hash(host, tbl, &tbl.ikeys[i * nk..(i + 1) * nk], &tbl.tkeys[i * nk..(i + 1) * nk])?;
            let mut h = (h0 as usize) & nmask;
            while nused[h] != 0 {
                h = (h + 1) & nmask;
            }
            nused[h] = 1;
            nik[h * nk..(h + 1) * nk].copy_from_slice(&tbl.ikeys[i * nk..(i + 1) * nk]);
            ntk[h * nk..(h + 1) * nk].copy_from_slice(&tbl.tkeys[i * nk..(i + 1) * nk]);
            if no > 0 {
                nv[h * no..(h + 1) * no].copy_from_slice(&tbl.vals[i * no..(i + 1) * no]);
                nn[h * no..(h + 1) * no].copy_from_slice(&tbl.nulls[i * no..(i + 1) * no]);
            }
        }
        tbl.used = nused;
        tbl.ikeys = nik;
        tbl.tkeys = ntk;
        tbl.vals = nv;
        tbl.nulls = nn;
        tbl.cap = new_cap;
        *used_bytes = *used_bytes + new_bytes - old_bytes;
    }
    let allow_dups = nk == 1 && tbl.key_kind[0] == SCOPE_LKEY_MEMBER;
    let mask = tbl.cap - 1;
    let mut h = (table_tuple_hash(host, tbl, ik, tk)? as usize) & mask;
    while tbl.used[h] != 0 {
        if (!allow_dups || !tbl.has_dups) && table_tuple_eq(host, tbl, h, ik, tk)? {
            if !allow_dups {
                return Ok(false);
            }
            tbl.has_dups = true;
        }
        h = (h + 1) & mask;
    }
    tbl.used[h] = 1;
    tbl.ikeys[h * nk..(h + 1) * nk].copy_from_slice(&ik[..nk]);
    tbl.tkeys[h * nk..(h + 1) * nk].copy_from_slice(&tk[..nk]);
    if no > 0 {
        tbl.vals[h * no..(h + 1) * no].copy_from_slice(&vals[..no]);
        tbl.nulls[h * no..(h + 1) * no].copy_from_slice(&nulls[..no]);
    }
    tbl.nrows += 1;
    Ok(true)
}
/// Reads all rows of lookup relation `k`; `None` when they are too many or cannot be used.
fn read_table(
    host: &LookupHost,
    k: usize,
    spec: &LookupJoinSpec,
    map_keys: &[Datum],
    used_bytes: &mut usize,
) -> Result<Option<LookupTable>, sift_host::SiftError> {
    let (nkeys, nout, cap) = (spec.nkeys.max(0) as usize, spec.nout.max(0) as usize, 16usize);
    *used_bytes += lookup_table_array_bytes(cap as u32, nkeys, nout);
    if *used_bytes > host.budget {
        return Ok(None);
    }
    let Some(source) = host.open(k)? else { return Ok(None) };
    let mut tbl = LookupTable {
        nkeys,
        nout,
        key_kind: spec.key_kind,
        key_coll: spec.key_coll,
        cap,
        nrows: 0,
        has_dups: false,
        used: vec![0; cap],
        ikeys: vec![0; cap * nkeys],
        tkeys: vec![0; cap * nkeys],
        vals: vec![0; cap * nout],
        nulls: vec![false; cap * nout],
    };
    loop {
        crate::f2::scope::common::check_interrupts_rs()?;
        match host.next_row(&source, k, map_keys, used_bytes)? {
            LookupRead::End => return Ok(Some(tbl)),
            LookupRead::Skipped => {}
            LookupRead::Unusable => return Ok(None),
            LookupRead::Row(row) => {
                let fits = tbl.nrows < SIFT_SCOPE_LOOKUP_MAX_ROWS;
                if !fits || !table_insert(host, &mut tbl, used_bytes, host.budget, &row)? {
                    return Ok(None);
                }
            }
        }
    }
}

impl LookupState {
    /// Reads the lookup relations of a scope; `None` when the scope cannot be answered with them.
    ///
    /// # Safety
    /// `css` is the running scan and `sp` its scope; both and the current memory context outlive the result.
    pub(crate) unsafe fn prepare(
        css: *mut sift_abi::PgCustomScanState,
        sp: *const sift_abi::handles::SiftAggSpec,
    ) -> Result<Option<Self>, sift_host::SiftError> {
        let mut info = ScopeSpecInfo::default();
        // SAFETY: the caller's promise about both is passed on.
        let (mut host, spec) = unsafe {
            read_spec_info(sp.cast(), None, &mut info);
            (LookupHost::new(css, sp.cast())?, super::views::SpecView::from_opaque(sp))
        };
        let join = |k: usize| spec.as_ref().and_then(|v| v.lookup_join_spec(k)).unwrap_or_default();
        let nlookups = info.nlookups.max(0) as usize;
        let nlg = info.nlookup_groups.max(0) as usize;
        let nmap = info.nmap_active.max(0) as usize;
        let map_key_datums = if info.map_each { host.map_keys()? } else { Vec::new() };
        let mut used_bytes = size_of::<Self>()
            + nlookups * size_of::<LookupTable>()
            + nlg * 32
            + map_key_datums.len() * size_of::<Datum>();
        let mut tables = Vec::with_capacity(nlookups);
        for k in 0..nlookups {
            let Some(table) = read_table(&host, k, &join(k), &map_key_datums, &mut used_bytes)? else {
                return Ok(None);
            };
            tables.push(table);
        }
        if !host.load_groups()? {
            return Ok(None);
        }
        let group_specs: Vec<LookupGroupSpec> =
            (0..nlg).map(|s| spec.as_ref().and_then(|v| v.lookup_group_spec(s)).unwrap_or_default()).collect();
        let (mut group_null_val, mut group_null_isnull) = (vec![0usize; nlg], vec![false; nlg]);
        let (mut map_null_vals, mut map_null_nulls) = (vec![Vec::new(); nlg], vec![Vec::new(); nlg]);
        for (s, gs) in group_specs.iter().enumerate() {
            if !usize::try_from(gs.lookup).is_ok_and(|k| join(k).left) {
                continue;
            }
            if gs.has_map_key {
                for _ in 0..nmap {
                    let (value, isnull) = host.next_null_value(s)?;
                    map_null_vals[s].push(value);
                    map_null_nulls[s].push(isnull);
                }
            } else {
                (group_null_val[s], group_null_isnull[s]) = host.next_null_value(s)?;
            }
        }
        Ok(Some(Self {
            host,
            tables,
            group_specs,
            group_null_val,
            group_null_isnull,
            map_key_datums,
            map_null_vals,
            map_null_nulls,
        }))
    }
}
