//! The Format 1 source of the unnest driver: its columns, its scan and its participants in a parallel run.
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::grow_cols;
use crate::host::agg_class_of_oid;
use crate::shared::{CSiftF2ElemStream, CSiftF2ExtBatch, CSiftF2PullGroup, CSiftF2PullSpec};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::ScanKeyData;
use sift_abi::{HostRel, HostSnap, PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::agg::CSiftAggVexpr;
use sift_pg_agg_exec::shared::f1_abi_src::{SiftAggInColC, SiftAggInputC};
use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;
use sift_pg_agg_plan::plan::cte::tree::{WalkCtrl, walk_expr};
use sift_pg_agg_plan::plan::expr::lower::{sift_agg_input_init_rel, sift_agg_input_init_table, sift_rs_vexpr_quals};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::{list_iter_ptr, list_len};
use sift_pg_base::pg::guard;
use sift_pg_base::pg::mcxt::{mcxt_current, pg_own_box};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::fold_driver::{sift_srcfold_heap_quals, sift_srcfold_scankey_quals};
use sift_pg_f1::abi::ws::{SiftF1ElemBatchC, SiftF1ElemSpecC, SiftF1RangeC};
use sift_pg_f1::engine::element_scan::{ElementScan, ElementScanSpec, element_scan_column, elements_stored};
pub use sift_pg_f1::engine::pg::src_jsonb::{
    sift_rs_f1_jb_key_leaf, sift_rs_f1_jb_member_leaf, sift_rs_f1_jb_path_declared,
};
use sift_pg_f1::engine::pg::unnest::{CellSinkSpec, cell_sink, required_element_test};
use sift_pg_sys::pg::{INDEX_VAR, IsA, List, PlanState, RelationData, Var, lappend, list_concat};
use sift_vec::{VEC_LEN, VEC_WORDS};

const INPUT_COLUMNS: usize = sift_pg_base::abi::consts_shared::SIFT_AGG_MAX_COLS;

pub(crate) struct Format1Source {
    host: *mut HostRel,
    snap: *mut HostSnap,
    input: SiftAggInputC,
    ncols: usize,
    elems: Vec<SiftF1ElemSpecC>,
    slots: Vec<Option<usize>>,
    joined: bool,
    quals: Option<Box<CSiftAggVexpr>>,
    required: *const sift_pg_f1::core::src_zone::SiftColPruneC,
    cells: *const c_void,
    tids: Option<(u64, u64)>,
    scan: Option<ElementScan>,
    batch: CSiftF2ExtBatch,
    streams: Vec<CSiftF2ElemStream>,
    poison: Vec<[u64; VEC_WORDS]>,
    unread: Vec<u64>,
    stats: CUnPullStats,
}

impl Format1Source {
    /// A source of `host` that PostgreSQL frees with the current memory context.
    pub(crate) unsafe fn new(host: *mut HostRel, is_table: bool, snap: *mut HostSnap) -> Result<*mut Self, SiftError> {
        let mut source = Self {
            host,
            snap,
            input: FromZeros::new_zeroed(),
            ncols: 0,
            elems: Vec::new(),
            slots: Vec::new(),
            joined: false,
            quals: None,
            required: ptr::null(),
            cells: ptr::null(),
            tids: None,
            scan: None,
            batch: FromZeros::new_zeroed(),
            streams: Vec::new(),
            poison: Vec::new(),
            unread: vec![0; VEC_LEN + 2],
            stats: CUnPullStats::default(),
        };
        // SAFETY: `host` is an open relation and the two input types have one layout.
        unsafe {
            let init = if is_table { sift_agg_input_init_table } else { sift_agg_input_init_rel };
            init((&raw mut source.input).cast(), host);
            source.input.ncols = 0;
            Ok(pg_own_box(ptr::null_mut(), source)?.0)
        }
    }
    pub(crate) fn columns(&self) -> &[SiftAggInColC] {
        &self.input.col[..self.ncols]
    }
    /// Reads `col` too, or returns `None` when the source reads as many columns as it can.
    pub(crate) fn push_column(&mut self, col: SiftAggInColC) -> Option<usize> {
        let at = self.ncols;
        *self.input.col[..INPUT_COLUMNS].get_mut(at)? = col;
        self.ncols += 1;
        self.input.ncols = self.ncols as c_int;
        Some(at)
    }
    /// Takes the element groups of `ps`. The rows of a `joined` source need the elements of all of them.
    pub(crate) unsafe fn bind_groups(&mut self, ps: &CSiftF2PullSpec, joined: bool) -> Result<(), SiftError> {
        let is_table = self.input.is_table;
        // SAFETY: a pull spec holds `ngroups` groups.
        for group in unsafe { opt_slice(ps.group, ps.ngroups.max(0) as usize) } {
            let spec = elem_spec(group);
            // SAFETY: `host` is an open Format 1 relation.
            let stored = unsafe { elements_stored(self.host, is_table, &spec)? };
            self.slots.push(stored.then_some(self.elems.len()));
            if stored {
                self.elems.push(spec);
            }
            let mut stream: CSiftF2ElemStream = FromZeros::new_zeroed();
            for (vector, child) in stream.child_type.iter_mut().zip(&group.child) {
                *vector = child.vec_type;
            }
            self.streams.push(stream);
        }
        self.poison = vec![[0; VEC_WORDS]; self.slots.len()];
        self.joined = joined;
        Ok(())
    }
    fn stores_all(&self) -> bool {
        self.elems.len() == self.slots.len()
    }
    pub(crate) unsafe fn begin(&mut self, range: Option<&SiftF1RangeC>) -> Result<(), SiftError> {
        self.stats = CUnPullStats::default();
        let spec = ElementScanSpec {
            input: &self.input,
            quals: self.quals.as_deref().map_or(ptr::null(), ptr::from_ref),
            elems: &self.elems,
            required: self.required,
            cells: self.cells,
            range,
            tids: self.tids,
        };
        // SAFETY: what `spec` points to belongs to this source, which outlives its scan.
        self.scan = Some(unsafe { ElementScan::open(self.snap, &spec)? });
        Ok(())
    }
    pub(crate) fn next(&mut self) -> Result<Option<&CSiftF2ExtBatch>, SiftError> {
        let Some(scan) = self.scan.as_mut() else { return Ok(None) };
        let more = scan.next()?;
        let Some(b) = more else { return Ok(None) };
        let words = usize::from(b.rows.n).div_ceil(64);
        let mut raised = [0u64; VEC_WORDS];
        for &map in &b.raises[..self.ncols.min(b.raises.len())] {
            // SAFETY: a raise map of the batch has a bit for each of its rows.
            for (all, &word) in raised.iter_mut().zip(unsafe { opt_slice(map, if map.is_null() { 0 } else { words }) })
            {
                *all |= word;
            }
        }
        for ((stream, slot), poison) in self.streams.iter_mut().zip(&self.slots).zip(&mut self.poison) {
            match *slot {
                // SAFETY: the scan yields a live element batch for each of its specs.
                Some(at) => unsafe { fill_stream(stream, &*b.elems[at], poison, words) },
                None => {
                    leave_unread(stream, u32::from(b.rows.n), &self.unread);
                    poison.fill(u64::MAX);
                }
            }
            for (word, r) in poison.iter_mut().zip(raised) {
                *word |= r;
            }
            stream.poison = poison.as_ptr();
        }
        if let (true, [first, others @ ..]) = (self.joined, &mut self.poison[..]) {
            for other in others {
                first.iter_mut().zip(other).for_each(|(word, o)| *word |= *o);
            }
        }
        self.batch.n = b.rows.n;
        self.batch.col = b.rows.col.cast();
        self.batch.masks = b.rows.masks.cast();
        self.batch.tid = b.rows.tag;
        self.batch.live = if b.rows.mask.is_null() { ALL_LIVE.as_ptr() } else { b.rows.mask };
        self.batch.elem = self.streams.as_ptr().cast();
        self.batch.visible = true;
        self.stats.granules_read = scan.units_read() as i64;
        Ok(Some(&self.batch))
    }
    pub(crate) fn end(&mut self) -> Result<(), SiftError> {
        if let Some(scan) = self.scan.take() {
            let counts = scan.close()?;
            self.stats.granules_read = counts.read as i64;
            self.stats.granules_zone_skipped = counts.pruned_zone as i64;
            self.stats.granules_skip_skipped = counts.pruned_skip as i64;
        }
        Ok(())
    }
    pub(crate) fn stats(&self) -> &CUnPullStats {
        &self.stats
    }
}
static ALL_LIVE: [u64; VEC_WORDS] = [u64::MAX; VEC_WORDS];

fn elem_spec(group: &CSiftF2PullGroup) -> SiftF1ElemSpecC {
    let mut spec: SiftF1ElemSpecC = FromZeros::new_zeroed();
    spec.objects = group.objects;
    spec.null_arrays = group.null_arrays;
    spec.none_is_null = group.absent_empty;
    spec.image = group.image;
    spec.group_leaf = group.leaf;
    spec.nchild = group.nchild;
    for (c, child) in group.child.iter().enumerate().take(group.nchild.max(0) as usize) {
        spec.child_leaf[c] = if group.image != 0 { group.leaf } else { child.leaf };
        spec.child_type[c] = child.vec_type as c_int;
        spec.child_kind[c] = child.kind;
        spec.child_null_raises[c] = child.null_raises;
        spec.child_int_bits[c] = child.int_bits;
    }
    spec
}
unsafe fn fill_stream(
    stream: &mut CSiftF2ElemStream,
    elems: &SiftF1ElemBatchC,
    poison: &mut [u64; VEC_WORDS],
    words: usize,
) {
    stream.layout = sift_abi::ffi::CSiftArrayLayout {
        n_parents: elems.layout.n_parents as u32,
        n_elems: elems.layout.n_elems,
        block_elem_off: elems.layout.block_elem_off,
        lengths: elems.layout.lengths,
        offsets: elems.layout.offsets,
    };
    stream.n_elems = elems.layout.n_elems;
    stream.elem_hi = elems.layout.n_elems;
    for (to, &from) in stream.child_data.iter_mut().zip(&elems.child_data) {
        *to = from;
    }
    for (to, &from) in stream.child_valid.iter_mut().zip(&elems.child_valid) {
        *to = from;
    }
    stream.doc_valid = elems.doc_valid;
    poison.fill(0);
    // SAFETY: the poison map of the batch has a bit for each of its rows.
    poison[..words].copy_from_slice(unsafe { opt_slice(elems.poison, words) });
}
fn leave_unread(stream: &mut CSiftF2ElemStream, n_parents: u32, zeros: &[u64]) {
    let none = zeros.as_ptr();
    stream.layout = sift_abi::ffi::CSiftArrayLayout {
        n_parents,
        n_elems: 0,
        block_elem_off: none.cast(),
        lengths: none.cast(),
        offsets: none.cast(),
    };
    stream.child_data = [none.cast(); _];
    stream.child_valid = [none; _];
    stream.doc_valid = none;
}

/// The column of the run that reads `col`, added when no column does.
pub(crate) unsafe fn column_index(u: &mut CUnRun, col: &CSiftAggCol, month: bool) -> Result<c_int, SiftError> {
    let input = element_scan_column(col)?;
    // SAFETY: the run owns its source and its `ncols` columns.
    unsafe {
        let source = &mut *u.format1;
        let cols = opt_slice(u.cols, u.ncols as usize);
        let same =
            |(c, uc): (&SiftAggInColC, &CUnCol)| (c.attno, c.scale, uc.month) == (input.attno, input.scale, month);
        if let Some(at) = source.columns().iter().zip(cols).position(same) {
            return Ok(at as c_int);
        }
        if source.push_column(input).is_none() {
            return Err(SiftError::limit(
                format!("the aggregate scan of an unnest reads at most {INPUT_COLUMNS} columns of the table"),
                "Aggregate fewer columns of the table that is unnested.",
            ));
        }
        grow_cols(u)?;
        let at = u.ncols;
        *u.cols.add(at as usize) = CUnCol {
            leaf: c_int::from(input.attno),
            cls: agg_class_of_oid(input.typid),
            month,
            typid: input.typid,
            read: true,
            ..Default::default()
        };
        u.ncols += 1;
        Ok(at)
    }
}

/// The keys of an index scan.
pub(crate) struct ScanKeys {
    pub first: *mut ScanKeyData,
    pub n: c_int,
}

/// Restricts the source of a run that shares its scan with no other run.
pub(crate) unsafe fn restrict_source(u: &mut CUnRun, keys: ScanKeys, counts: bool) -> Result<(), SiftError> {
    // SAFETY: the run is open, and owns its source.
    unsafe {
        let source = &mut *u.format1;
        let spec = &*u.spec;
        source.bind_groups(&u.ps, true)?;
        source.tids = spec.tid_range.then_some((spec.tid_lo, spec.tid_hi));
        if source.stores_all() {
            source.cells = cell_sink(&CellSinkSpec {
                emitter: (&raw mut u.em).cast(),
                elem_eval: u.eev.cast(),
                stats: u.stats.cast(),
                host: u.host,
                elems: &source.elems[0],
                elem_types: &u.st[0].etype,
                counts,
            })?;
            if !u.table {
                source.required = required_element_test(u.x.cast())?;
            }
        }
        let state = spec.exec.cast::<CSiftAggExec>().as_ref().map_or(ptr::null_mut(), |exec| exec.ps);
        let estate = state.cast::<PlanState>().as_ref().map_or(ptr::null_mut(), |ps| ps.state);
        let clauses = stored_clauses(u, keys)?;
        if clauses.is_null() {
            return Ok(());
        }
        let mut input = source.input;
        input.estate = estate.cast();
        let mut quals: Box<CSiftAggVexpr> = Box::new(FromZeros::new_zeroed());
        let mut ok = false;
        sift_rs_vexpr_quals(
            mcxt_current(),
            clauses,
            list_len(clauses.cast()) as c_int,
            1,
            estate.as_ref().map_or(ptr::null_mut(), |e| e.es_param_list_info).cast(),
            (&raw mut input).cast(),
            (&raw mut *quals).cast(),
            &mut ok,
        )?;
        if ok {
            source.input = input;
            source.quals = Some(quals);
        }
        Ok(())
    }
}
/// The clauses of `u` that a scan of its relation can test by itself.
unsafe fn stored_clauses(u: &CUnRun, keys: ScanKeys) -> Result<*mut PgList, SiftError> {
    // SAFETY: the run is open, its lists and keys belong to its plan, and a node tagged as a `Var` is one.
    unsafe {
        let natts = (*(*u.host.cast::<RelationData>()).rd_att).natts;
        let reads_virtual_column = |clause| {
            walk_expr(clause, false, &mut |node| {
                let virtual_column = IsA::<Var>(node.cast()) && {
                    let var = &*node.cast::<Var>();
                    var.varno == INDEX_VAR && c_int::from(var.varattno) > natts
                };
                Ok(if virtual_column { WalkCtrl::Stop } else { WalkCtrl::Recurse })
            })
        };
        let mut stored: Vec<*mut PgNode> = Vec::new();
        for clause in list_iter_ptr::<PgNode>((*u.x).r#where.cast()) {
            if !reads_virtual_column(clause)? {
                stored.push(clause);
            }
        }
        let filters = guard(|| stored.iter().fold(ptr::null_mut::<List>(), |list, &c| lappend(list, c.cast())))?;
        Ok(guard(|| {
            let filters = sift_srcfold_heap_quals(u.host, filters.cast());
            list_concat(filters.cast(), sift_srcfold_scankey_quals(u.host, keys.first, keys.n).cast()).cast()
        })?)
    }
}
