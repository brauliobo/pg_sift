//! Joins the rows that several sources of one scope give for the same key and month.

use crate::f2::scope::common::{
    Datum, SCOPE_FCLAUSE_DIST_NOTNULL, ScopeSpecInfo, SpecView, pg_scope_phase_visit_merge_sort, read_spec_info,
};
use crate::scope::exec::run::cube::{OwnedCube, scube_dset_ids};
use crate::scope::leaf::merge_host::MergeHost;
use crate::shared::{SiftScopeCubeAccC, SiftScopeLeafAggC, SiftScopeShapeC};
use core::cmp::Ordering;
use core::mem::size_of;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR};
use sift_abi::handles::SiftAggSpec;
use sift_abi::pg::INT8OID;
use sift_f2_agg::scope::merge_lookup::{ScopeAggPlanItem, plan_scope_merge_shape};
use sift_f2_cube::shape::{SIFT_SLA_FLOAT, SIFT_SLA_SKIP};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

const MERGE_DSETS: usize = 2;

/// The distinct values of one set, or `None` when there are too many to keep.
type DsetIds = Option<Vec<i64>>;

#[derive(Debug)]
struct MergeRow {
    key: Datum,
    month: i32,
    count: u64,
    dsets: [DsetIds; MERGE_DSETS],
    leaf: Vec<SiftScopeLeafAggC>,
}

fn leaf_bytes(leaf: &[SiftScopeLeafAggC]) -> &[u8] {
    // SAFETY: a measure holds only numbers; the bytes are only copied back into measures.
    unsafe { opt_slice(leaf.as_ptr().cast(), size_of_val(leaf)) }
}

fn leaves_of(bytes: &[u8]) -> Vec<SiftScopeLeafAggC> {
    let leaf = bytes.chunks_exact(size_of::<SiftScopeLeafAggC>());
    // SAFETY: each piece is as long as a measure, which accepts any bytes.
    leaf.map(|b| unsafe { b.as_ptr().cast::<SiftScopeLeafAggC>().read_unaligned() }).collect()
}

impl MergeRow {
    fn bytes(&self) -> usize {
        let ids: usize = self.dsets.iter().flatten().map(Vec::len).sum();
        size_of::<Self>() + size_of_val(&self.leaf[..]) + ids * size_of::<i64>()
    }

    fn encode(&self) -> Vec<u8> {
        let lens = self.dsets.each_ref().map(|d| d.as_ref().map_or(-1, |ids| ids.len() as i64));
        let head = [self.count as i64].into_iter().chain(lens);
        let words = head.chain(self.dsets.iter().flatten().flatten().copied());
        let mut out: Vec<u8> = words.flat_map(i64::to_ne_bytes).collect();
        out.extend_from_slice(leaf_bytes(&self.leaf));
        out
    }

    fn decode(key: Datum, month: i32, mut bytes: &[u8]) -> Result<Self, SiftError> {
        let mut words = |n: usize| {
            let (head, tail) = bytes.split_at_checked(n * size_of::<i64>())?;
            bytes = tail;
            Some(head.as_chunks().0.iter().map(|w| i64::from_ne_bytes(*w)).collect::<Vec<_>>())
        };
        let torn = || SiftError::invariant("sift: a sorted scope row is too short");
        let head = words(1 + MERGE_DSETS).ok_or_else(torn)?;
        let mut dsets = [None, None];
        for (ids, &len) in dsets.iter_mut().zip(&head[1..]) {
            if let Ok(n) = usize::try_from(len) {
                *ids = Some(words(n).ok_or_else(torn)?);
            }
        }
        Ok(Self { key, month, count: head[0] as u64, dsets, leaf: leaves_of(bytes) })
    }

    fn cube(&self, shape: SiftScopeShapeC) -> Result<OwnedCube, SiftError> {
        let mut cube = OwnedCube::with_leaves(shape, self.count, &self.leaf)?;
        for (d, ids) in self.dsets.iter().enumerate().take(usize::from(shape.ndsets)) {
            cube.add_dset(d, ids.as_deref());
        }
        Ok(cube)
    }
}

/// The rows of one key and month.
struct MergeGroup {
    key: Datum,
    month: i32,
    nkeys: i64,
    cube: OwnedCube,
}

#[derive(Debug)]
pub struct ScopeMerge {
    host: MergeHost,
    rows: Vec<MergeRow>,
    used_bytes: usize,
    dset1_meas: i32,
    shape: SiftScopeShapeC,
}

unsafe fn dset_of(cube: &SiftScopeCubeAccC, d: usize) -> DsetIds {
    if d >= usize::from(cube.shape.ndsets) {
        return None;
    }
    // SAFETY: the caller passes an initialized cube; its sets are null or hold as many values as they count.
    unsafe {
        if cube.dset[d].as_ref().is_some_and(|set| set.overflow) {
            return None;
        }
        let mut n = 0;
        let ids = scube_dset_ids(cube, d as u32, &mut n);
        Some(opt_slice(ids, n as usize).to_vec())
    }
}
pub(super) fn read_scope_agg_items(sv: &SpecView<'_>) -> (ScopeSpecInfo, Vec<ScopeAggPlanItem>) {
    let info = sv.spec_info(None);
    let aggs = sv
        .agg_descs()
        .into_iter()
        .map(|ad| ScopeAggPlanItem { kind: ad.kind, fclause: ad.fclause, attno: ad.attno, is_map: ad.is_map })
        .collect();
    (info, aggs)
}

impl ScopeMerge {
    /// # Safety
    /// `spec` is null or the aggregate specification of a scope.
    pub(crate) unsafe fn new(spec: *const SiftAggSpec) -> Result<Self, SiftError> {
        // SAFETY: the caller's promise about `spec` is passed on.
        let (info, aggs) =
            unsafe { SpecView::from_opaque(spec) }.as_ref().map(read_scope_agg_items).unwrap_or_default();
        let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
        let plan = plan_scope_merge_shape(info.by_member, info.map_each, &info.map_slots[..nmap], &aggs);
        let key_type = if info.by_member { Some(INT8OID) } else { info.by_key.then_some(info.key_type) };
        Ok(Self {
            host: MergeHost::new(key_type)?,
            rows: Vec::new(),
            used_bytes: 0,
            dset1_meas: plan.dset1_meas,
            shape: SiftScopeShapeC { nmeas: plan.nmeas, ndsets: plan.ndsets, ..SiftScopeShapeC::default() },
        })
    }

    pub(crate) fn dset1_meas(&self) -> i32 {
        self.dset1_meas
    }

    unsafe fn dsets_of(&self, cube: &SiftScopeCubeAccC, dset_filter_meas: i32) -> [DsetIds; MERGE_DSETS] {
        let none = || Some(Vec::new());
        // SAFETY: the caller passes an initialized cube, whose measures are null or as many as its shape says.
        unsafe {
            let first = if self.shape.ndsets > 0 { dset_of(cube, 0) } else { none() };
            if self.shape.ndsets < 2 {
                return [first, none()];
            }
            let of_measure = usize::try_from(self.dset1_meas).ok();
            let second = if of_measure.is_some() && cube.shape.ndsets >= 2 && dset_filter_meas == self.dset1_meas {
                dset_of(cube, 1)
            } else {
                let leaf = of_measure.and_then(|m| opt_slice(cube.leaf, usize::from(cube.shape.nmeas)).get(m));
                let covers = leaf.is_some_and(|l| l.zflags & SIFT_SLA_SKIP == 0 && l.nnull == 0);
                if covers { first.clone() } else { None }
            };
            [first, second]
        }
    }

    unsafe fn leaves_from(&mut self, cube: &SiftScopeCubeAccC, spec: *const SiftAggSpec) -> Vec<SiftScopeLeafAggC> {
        let mut leaf = vec![SiftScopeLeafAggC::default(); usize::from(self.shape.nmeas)];
        let mut info = ScopeSpecInfo::default();
        // SAFETY: the caller passes the specification that the cube was read for, and the cube has the measures it names.
        unsafe {
            read_spec_info(spec.cast(), None, &mut info);
            let nmap = if info.map_each { (info.nmap_active.max(0) as usize).min(info.map_slots.len()) } else { 0 };
            let aggs = SpecView::from_opaque(spec).map(|sv| sv.agg_descs()).unwrap_or_default();
            let plain = aggs.into_iter().filter(|ad| {
                let counts_rows = ad.kind == SAGG_COUNT_STAR
                    || (ad.kind == SAGG_COUNT_DISTINCT && ad.fclause != SCOPE_FCLAUSE_DIST_NOTNULL);
                !ad.is_map && !counts_rows
            });
            let measures = plain.filter_map(|ad| usize::try_from(ad.attno).ok());
            for att in measures.chain(info.map_slots[..nmap].iter().map(|&slot| usize::from(slot))) {
                if let Some(out) = leaf.get_mut(att).filter(|_| !cube.leaf.is_null()) {
                    *out = *cube.leaf.add(att);
                    if out.zflags & SIFT_SLA_FLOAT != 0 {
                        self.shape.float_meas.w[att / 64] |= 1u64 << (att & 63);
                    }
                }
            }
        }
        leaf
    }

    /// Adds the cube that one source has for a key and a month.
    ///
    /// # Safety
    /// `key` is a value of the key type of the scope, and `cube` an initialized cube that was read for `spec`.
    pub(crate) unsafe fn add(
        &mut self,
        key: Datum,
        month: i32,
        spec: *const SiftAggSpec,
        dset_filter_meas: i32,
        cube: &SiftScopeCubeAccC,
    ) -> Result<(), SiftError> {
        if cube.row_count == 0 {
            return Ok(());
        }
        // SAFETY: the caller's promises are passed on; the keys of `rows` are copies that live until they are dropped.
        unsafe {
            let dsets = self.dsets_of(cube, dset_filter_meas);
            let mut row = MergeRow { key, month, count: cube.row_count, dsets, leaf: self.leaves_from(cube, spec) };
            if self.host.is_sorting() {
                return self.host.put(row.key, row.month, &row.encode());
            }
            let (own, key_bytes) = self.host.keep_row_key(key)?;
            row.key = own;
            self.used_bytes += row.bytes() + key_bytes;
            self.rows.push(row);
            if self.used_bytes > self.host.budget {
                pg_scope_phase_visit_merge_sort();
                self.host.start_sort()?;
                for row in self.rows.drain(..) {
                    self.host.put(row.key, row.month, &row.encode())?;
                }
                self.host.drop_row_keys()?;
            }
            Ok(())
        }
    }

    fn sort_rows(&mut self) -> Result<(), SiftError> {
        let (host, mut failed) = (&self.host, None);
        sift_host::sort::sort_by(&mut self.rows[..], &mut |a, b| {
            if failed.is_some() {
                return Ordering::Equal;
            }
            // SAFETY: both keys were added as values of the key type.
            let order = unsafe { host.compare(a.key, b.key) }.unwrap_or_else(|e| {
                failed = Some(e);
                0
            });
            order.cmp(&0).then(a.month.cmp(&b.month))
        });
        failed.map_or(Ok(()), Err)
    }

    /// Passes the joined cube of each key and month to `emit`, in their order, with the number of rows that it joins.
    pub(crate) fn emit(
        mut self,
        mut emit: impl FnMut(Datum, i32, &OwnedCube, i64) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        if self.host.is_sorting() {
            self.host.finish_input()?;
        } else {
            self.sort_rows()?;
        }
        let mut rows = core::mem::take(&mut self.rows).into_iter();
        let mut group: Option<MergeGroup> = None;
        loop {
            let row = if self.host.is_sorting() {
                self.host.next()?.map(|(key, month, bytes)| MergeRow::decode(key, month, bytes)).transpose()?
            } else {
                rows.next()
            };
            // SAFETY: the key of the group is a copy that lives until the group ends, and the key of the row lives until the next row.
            if let (Some(g), Some(r)) = (&mut group, &row)
                && g.month == r.month
                && unsafe { self.host.compare(g.key, r.key)? } == 0
            {
                g.nkeys += 1;
                g.cube.merge(&r.cube(self.shape)?)?;
                continue;
            }
            if let Some(g) = group.take() {
                emit(g.key, g.month, &g.cube, g.nkeys)?;
                self.host.end_group()?;
            }
            let Some(r) = row else { return Ok(()) };
            // SAFETY: the key was added as a value of the key type.
            let key = unsafe { self.host.keep_group_key(r.key)? };
            group = Some(MergeGroup { key, month: r.month, nkeys: 1, cube: r.cube(self.shape)? });
        }
    }
}
