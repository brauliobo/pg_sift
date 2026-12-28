//! Safe stateful `SiftInvBuf` driver owning all inverted-buffer storage,
//! capacity growth, field-dl accumulation, segment writing, and run spilling,
//! drained from `src/bm25/bridge/inv.c` into `#![forbid(unsafe_code)]` Rust.

use sift_host::SiftError;

use crate::doc_sort::accum_doc_field_dl;
use crate::inv_buf::{
    EncodeSpillDocsChunkArgs, EncodeSpillTermChunkArgs, INV_BLCKSZ, INV_BLOB_POSTING_BYTES,
    INV_CHUNK, INV_DICT_ENTRY_BYTES, INV_ERR_INVARIANT_ORDER, INV_ERR_INVARIANT_POS,
    INV_ERR_POOL_EXHAUSTED, INV_ERR_TERM_ADDR_OVERFLOW, INV_POOL_BLOCK, InvAdmitParams,
    InvExecState, InvPlanState, InvTerm, InvTermCursor, InvTermInput, IsFullArgs,
    ReadTermChunkArgs, SortTerm, add_doc_exec, admit_doc, doc_bytes, encode_spill_docs_chunk,
    encode_spill_term_chunk, encode_spill_term_header, is_full, maxdf_full, plan_add_doc,
    read_term_chunk, rehash_slots, resolve_terms, sort_terms, spill_space, write_fits,
};
use crate::{SIFT_MAX_DL, SIFT_MAX_FIELDS, SIFT_MAX_TF};

const INV_MAX_BUDGET: usize = 2usize << 30;
const SMALL_DOC_BYTES: usize = 1100;
const DOC_BATCH: usize = 256;

#[inline]
const fn doc_key(d: u64) -> u64 {
    d >> 16
}

#[inline]
const fn doc_dl(d: u64) -> u16 {
    d as u16
}

/// Host callbacks for `InvDriver` (`src/bm25/bridge/inv.c`).
pub trait InvHost {
    fn check_reserve(
        &mut self,
        build_limit: usize,
        extra_bytes: usize,
        rs_live: usize,
    ) -> Result<(), SiftError>;
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn segw_add_docs(
        &mut self,
        keys: &[u64],
        dl: &[u16],
        fdl: Option<&[u16]>,
        attrs: Option<&[i64]>,
        nulls: Option<&[u8]>,
    ) -> Result<(), SiftError>;
    fn segw_begin_term(&mut self, term: &[u8], haspos: bool) -> Result<(), SiftError>;
    fn segw_put_postings(
        &mut self,
        keys: &[u64],
        tf: &[u8],
        dl: &[u16],
        pos: &[u8],
        plen: &[u32],
        haspos: bool,
    ) -> Result<(), SiftError>;
    fn segw_end_term(&mut self) -> Result<(), SiftError>;
    fn run_sample(&mut self, term: &[u8]) -> Result<(), SiftError>;
    fn run_put(&mut self, data: &[u8]) -> Result<(), SiftError>;
}

/// Summary statistics returned by `InvDriver::spill_run`.
#[derive(Copy, Clone, Debug, Default)]
pub struct SpillRunMeta {
    pub ndocs: u32,
    pub sum_dl: u64,
    pub sum_fdl: [u64; SIFT_MAX_FIELDS],
    pub maxdf: u64,
    pub maxblob: u64,
    pub dict_bytes: u64,
}

/// Complete safe inverted-buffer engine (`SiftInvBuf`).
#[derive(Debug)]
pub struct InvDriver {
    pub budget: usize,
    pub fill: usize,
    pub build_limit: usize,
    pub nf: i32,
    pub attr_layout: u16,
    pub positions: bool,
    pub f21: bool,
    pub maxdf_full: u32,
    pub pool_room: u32,
    pub small_doc: usize,
    pub ndocs: u32,
    pub maxdocs: u32,
    pub sum_dl: u64,
    pub pos_bytes: u64,
    pub docs: Vec<u64>,
    pub fdl: Vec<u16>,
    pub attrs: Vec<i64>,
    pub nulls: Vec<u8>,
    pub nterms: u32,
    pub maxterms: u32,
    pub terms: Vec<InvTerm>,
    pub slots: Vec<u64>,
    pub mask: u32,
    pub tbytes: Vec<u8>,
    pub tlen: usize,
    pub tcap: usize,
    pub blocks: Vec<Vec<u8>>,
    pub used_blocks: u64,
    pub pool_next: u64,
    pub term_full: bool,
    pub parked: bool,
}

impl InvDriver {
    pub fn new(
        budget: usize,
        positions: bool,
        seg_postings: u64,
        blob_max: u64,
        pool_max: u32,
    ) -> Self {
        let clamped = budget.min(INV_MAX_BUDGET);
        let pool_room = (pool_max / 32).max(3);
        let small_doc = ((pool_room - 2) as usize) * INV_POOL_BLOCK / SMALL_DOC_BYTES;
        let mut d = Self {
            budget: clamped,
            fill: clamped,
            build_limit: 0,
            nf: 0,
            attr_layout: 0,
            positions,
            f21: false,
            maxdf_full: maxdf_full(seg_postings, blob_max),
            pool_room,
            small_doc,
            ndocs: 0,
            maxdocs: 0,
            sum_dl: 0,
            pos_bytes: 0,
            docs: Vec::new(),
            fdl: Vec::new(),
            attrs: Vec::new(),
            nulls: Vec::new(),
            nterms: 0,
            maxterms: 0,
            terms: Vec::new(),
            slots: Vec::new(),
            mask: 0,
            tbytes: Vec::new(),
            tlen: 0,
            tcap: 0,
            blocks: Vec::new(),
            used_blocks: 0,
            pool_next: 0,
            term_full: false,
            parked: false,
        };
        d.reset();
        d
    }

    #[inline]
    pub fn nattrs(&self) -> usize {
        usize::from(self.attr_layout & 0xff)
    }

    #[inline]
    pub(crate) fn dbytes(&self) -> usize {
        doc_bytes(self.nf, self.attr_layout)
    }

    pub fn allocated_bytes(&self) -> usize {
        if self.parked {
            return 0;
        }
        (self.maxdocs as usize) * self.dbytes()
            + (self.maxterms as usize) * core::mem::size_of::<InvTerm>()
            + ((self.mask as usize) + 1) * 8
            + self.tcap
            + self.blocks.len() * INV_POOL_BLOCK
    }

    pub fn park(&mut self) {
        self.docs = Vec::new();
        self.fdl = Vec::new();
        self.attrs = Vec::new();
        self.nulls = Vec::new();
        self.terms = Vec::new();
        self.slots = Vec::new();
        self.tbytes = Vec::new();
        self.blocks = Vec::new();
        self.ndocs = 0;
        self.maxdocs = 0;
        self.nterms = 0;
        self.maxterms = 0;
        self.mask = 0;
        self.tlen = 0;
        self.tcap = 0;
        self.used_blocks = 0;
        self.pool_next = 0;
        self.term_full = false;
        self.parked = true;
    }

    pub fn reset(&mut self) {
        self.parked = false;
        self.maxdocs = if self.build_limit != 0 { 256 } else { 1024 };
        self.docs = vec![0u64; self.maxdocs as usize];
        self.fdl = if self.nf > 0 {
            vec![0u16; (self.maxdocs as usize) * (self.nf as usize)]
        } else {
            Vec::new()
        };
        let na = self.nattrs();
        self.attrs = if na > 0 {
            vec![0i64; (self.maxdocs as usize) * na]
        } else {
            Vec::new()
        };
        self.nulls = if na > 0 {
            vec![0u8; self.maxdocs as usize]
        } else {
            Vec::new()
        };
        self.ndocs = 0;
        self.sum_dl = 0;
        self.pos_bytes = 0;
        self.maxterms = if self.build_limit != 0 { 256 } else { 1024 };
        self.terms = vec![InvTerm::default(); self.maxterms as usize];
        self.nterms = 0;
        self.mask = 2 * self.maxterms - 1;
        self.slots = vec![0u64; (self.mask as usize) + 1];
        self.tcap = if self.build_limit != 0 {
            INV_BLCKSZ
        } else {
            2 * INV_BLCKSZ
        };
        self.tbytes = vec![0u8; self.tcap];
        self.tlen = 0;
        self.blocks.clear();
        self.used_blocks = 0;
        self.pool_next = 0;
        self.term_full = false;
    }

    pub fn set_f21(&mut self, f21: bool, seg_postings: u64, blob_max: u64) {
        self.f21 = f21;
        self.maxdf_full = maxdf_full(seg_postings, blob_max);
    }

    pub fn set_fields(&mut self, nfields: i32) -> Result<(), SiftError> {
        if self.ndocs != 0 || !(0..=SIFT_MAX_FIELDS as i32).contains(&nfields) {
            return Err(SiftError::invariant(
                "sift: field lengths of an inverted buffer set after its first doc",
            ));
        }
        self.nf = nfields;
        self.reset();
        Ok(())
    }

    pub fn set_attrs(&mut self, layout: u16) -> Result<(), SiftError> {
        if self.ndocs != 0 {
            return Err(SiftError::invariant(
                "sift: attributes set after the first doc",
            ));
        }
        if layout != 0 {
            self.attr_layout = layout;
            self.reset();
        }
        Ok(())
    }

    pub fn set_build_limit(&mut self, bytes: usize, fill: usize) {
        self.park();
        self.build_limit = bytes;
        self.fill = fill.min(INV_MAX_BUDGET);
        self.reset();
    }

    pub fn is_full(&self, pool_max: u32, run_docs_limit: u32, dict_max: u64) -> bool {
        is_full(IsFullArgs {
            build_limit: self.build_limit,
            fill: self.fill,
            ndocs: self.ndocs,
            maxdocs: self.maxdocs,
            dbytes: self.dbytes(),
            nterms: self.nterms,
            maxterms: self.maxterms,
            mask: self.mask,
            tlen: self.tlen,
            tcap: self.tcap,
            nblocks: self.used_blocks,
            pool_room: self.pool_room,
            pool_max,
            run_docs_limit,
            term_full: self.term_full,
            dict_max,
        })
    }

    pub fn fits(&self, nterms: i32, textlen: usize, pool_max: u32) -> bool {
        (self.used_blocks as usize) * INV_POOL_BLOCK
            + (nterms.max(0) as usize) * 2048
            + 3 * textlen
            + 2 * INV_POOL_BLOCK
            <= (pool_max as usize) * INV_POOL_BLOCK
    }

    pub fn after(&self, key: u64) -> bool {
        self.ndocs == 0 || key > doc_key(self.docs[(self.ndocs - 1) as usize])
    }

    pub fn spill_space(&self) -> usize {
        spill_space(self.budget, self.nterms)
    }

    pub fn write_fits(&self, available: usize) -> bool {
        write_fits(
            self.pos_bytes,
            self.ndocs,
            self.dbytes(),
            self.nterms,
            self.tlen,
            available,
        )
    }

    pub fn admit(
        &self,
        incoming: &mut [InvTermInput<'_>],
        pool_max: u32,
        small_overhead: usize,
        available: usize,
    ) -> bool {
        let cur_terms = &self.terms[..self.nterms as usize];
        let cur_tbytes = &self.tbytes[..self.tlen];
        let ps = self.plan_state(0, 0, 0, pool_max);
        let p = InvAdmitParams {
            ndocs: ps.ndocs,
            maxdocs: ps.maxdocs,
            doc_bytes: self.dbytes(),
            inv_nterms: ps.nterms,
            maxterms: ps.maxterms,
            mask: ps.mask,
            tlen: ps.tlen,
            tcap: ps.tcap,
            nblocks: ps.nblocks,
            maxblocks: ps.maxblocks,
            pool_next: ps.pool_next,
            pool_max: ps.pool_max,
            positions: ps.positions,
            small_overhead,
            available,
        };
        admit_doc(&self.slots, cur_terms, cur_tbytes, incoming, &p)
    }

    fn plan_state(&self, key: u64, last_doc_key: u64, dl: u32, pool_max: u32) -> InvPlanState {
        InvPlanState {
            key,
            last_doc_key,
            dl,
            ndocs: self.ndocs,
            maxdocs: self.maxdocs,
            nterms: self.nterms,
            maxterms: self.maxterms,
            mask: self.mask,
            tlen: self.tlen,
            tcap: self.tcap,
            nblocks: self.used_blocks,
            maxblocks: self.blocks.capacity().max(64) as u64,
            pool_next: self.pool_next,
            pool_max,
            positions: self.positions,
        }
    }

    pub fn resolve_only(&self, incoming: &mut [InvTermInput<'_>]) {
        let cur_terms = &self.terms[..self.nterms as usize];
        let cur_tbytes = &self.tbytes[..self.tlen];
        let _ = resolve_terms(&self.slots, self.mask, cur_terms, cur_tbytes, incoming);
    }

    pub fn add_attrs<H: InvHost>(
        &mut self,
        host: &mut H,
        key: u64,
        incoming: &mut [InvTermInput<'_>],
        dl: u32,
        attrs: &[i64],
        nulls: u8,
        pool_max: u32,
        run_docs_limit: u32,
        dict_max: u64,
    ) -> Result<bool, SiftError> {
        let ord = self.ndocs as usize;
        let last_dk = if ord > 0 {
            doc_key(self.docs[ord - 1])
        } else {
            0
        };
        let ps = self.plan_state(key, last_dk, dl, pool_max);
        let plan = plan_add_doc(&ps, &self.terms[..self.nterms as usize], incoming);
        if plan.status == INV_ERR_INVARIANT_ORDER {
            return Err(SiftError::invariant(
                "sift: inverted buffer docs must have ascending keys and dl > 0 iff terms"
                    .to_owned(),
            ));
        }
        if plan.status == INV_ERR_TERM_ADDR_OVERFLOW {
            return Err(SiftError::limit(
                "sift: the distinct terms exceed the inverted buffer address range",
                "Split the document into several rows.",
            ));
        }
        if plan.status == INV_ERR_POOL_EXHAUSTED {
            return Err(SiftError::invariant("sift: inverted buffer pool exhausted"));
        }
        if plan.status == INV_ERR_INVARIANT_POS {
            return Err(SiftError::invariant(
                "sift: the postings of a term must all have positions or none",
            ));
        }

        let mut rehashed = false;
        let na = self.nattrs();
        if plan.need_maxdocs > self.maxdocs {
            let cap = plan.need_maxdocs as usize;
            host.check_reserve(
                self.build_limit,
                cap * self.dbytes(),
                self.allocated_bytes(),
            )?;
            self.docs.resize(cap, 0);
            if self.nf > 0 {
                self.fdl.resize(cap * (self.nf as usize), 0);
            }
            if na > 0 {
                self.attrs.resize(cap * na, 0);
                self.nulls.resize(cap, 0);
            }
            self.maxdocs = plan.need_maxdocs;
        }
        if plan.need_mask > self.mask {
            let new_len = (plan.need_mask as usize) + 1;
            host.check_reserve(self.build_limit, new_len * 8, self.allocated_bytes())?;
            let mut new_slots = vec![0u64; new_len];
            rehash_slots(&self.slots, &mut new_slots, plan.need_mask);
            self.slots = new_slots;
            self.mask = plan.need_mask;
            rehashed = true;
        }
        if plan.need_maxterms > self.maxterms {
            let cap = plan.need_maxterms as usize;
            host.check_reserve(
                self.build_limit,
                cap * core::mem::size_of::<InvTerm>(),
                self.allocated_bytes(),
            )?;
            self.terms.resize(cap, InvTerm::default());
            self.maxterms = plan.need_maxterms;
        }
        if plan.need_tcap > self.tcap {
            host.check_reserve(self.build_limit, plan.need_tcap, self.allocated_bytes())?;
            self.tbytes.resize(plan.need_tcap, 0);
            self.tcap = plan.need_tcap;
        }
        while (self.blocks.len() as u64) < plan.need_nblocks {
            host.check_reserve(self.build_limit, INV_POOL_BLOCK, self.allocated_bytes())?;
            self.blocks.push(vec![0u8; INV_POOL_BLOCK]);
        }

        if na > 0 {
            self.attrs[ord * na..(ord + 1) * na].copy_from_slice(&attrs[..na]);
            self.nulls[ord] = nulls;
        }
        if self.nf > 0 {
            let nfu = self.nf as usize;
            let row = &mut self.fdl[ord * nfu..(ord + 1) * nfu];
            row.fill(0);
            for t in incoming.iter() {
                accum_doc_field_dl(
                    t.term,
                    u32::from(t.tf),
                    nfu,
                    u32::from(SIFT_MAX_TF),
                    u32::from(SIFT_MAX_DL),
                    row,
                );
            }
        }

        let mut blk_slices: Vec<&mut [u8]> =
            self.blocks.iter_mut().map(Vec::as_mut_slice).collect();
        let rc = {
            let mut exec_st = InvExecState {
                docs: &mut self.docs,
                ndocs: &mut self.ndocs,
                sum_dl: &mut self.sum_dl,
                pos_bytes: &mut self.pos_bytes,
                terms: &mut self.terms,
                nterms: &mut self.nterms,
                slots: &mut self.slots,
                mask: self.mask,
                tbytes: &mut self.tbytes,
                tlen: &mut self.tlen,
                blocks: &mut blk_slices,
                used_blocks: &mut self.used_blocks,
                pool_next: &mut self.pool_next,
                term_full: &mut self.term_full,
                maxdf_full: self.maxdf_full,
                positions: self.positions,
            };
            add_doc_exec(&mut exec_st, key, dl, rehashed, incoming)
        };
        if rc != 0 {
            return Err(SiftError::invariant(
                "sift: the postings of a term must all have positions or none",
            ));
        }
        Ok(self.is_full(pool_max, run_docs_limit, dict_max))
    }

    pub fn write_segment<H: InvHost>(&mut self, host: &mut H) -> Result<(), SiftError> {
        let mut order = vec![SortTerm::default(); self.nterms as usize];
        sort_terms(
            &self.terms[..self.nterms as usize],
            &self.tbytes[..self.tlen],
            &mut order,
        );
        let ndocs = self.ndocs as usize;
        let nf = self.nf as usize;
        let na = self.nattrs();
        let mut dkeys = [0u64; DOC_BATCH];
        let mut ddl = [0u16; DOC_BATCH];
        let mut i = 0usize;
        while i < ndocs {
            let k = (ndocs - i).min(DOC_BATCH);
            for j in 0..k {
                dkeys[j] = doc_key(self.docs[i + j]);
                ddl[j] = doc_dl(self.docs[i + j]);
            }
            let fdl_opt = if nf > 0 {
                Some(&self.fdl[i * nf..(i + k) * nf])
            } else {
                None
            };
            let attr_opt = if na > 0 {
                Some(&self.attrs[i * na..(i + k) * na])
            } else {
                None
            };
            let null_opt = if na > 0 {
                Some(&self.nulls[i..i + k])
            } else {
                None
            };
            host.segw_add_docs(&dkeys[..k], &ddl[..k], fdl_opt, attr_opt, null_opt)?;
            i += k;
        }
        let blk_refs: Vec<&[u8]> = self.blocks[..self.used_blocks as usize]
            .iter()
            .map(Vec::as_slice)
            .collect();
        let mut keys = [0u64; INV_CHUNK];
        let mut tf = [0u8; INV_CHUNK];
        let mut dl = [0u16; INV_CHUNK];
        let mut plen = [0u32; INV_CHUNK];
        let mut pbuf = Vec::new();
        for (ti, st) in order.iter().enumerate() {
            let t = &self.terms[st.idx as usize];
            let toff = t.term_off as usize;
            let tslice = &self.tbytes[toff..toff + usize::from(t.len)];
            host.segw_begin_term(tslice, t.haspos)?;
            let mut cur = InvTermCursor::new(t);
            while cur.left > 0 {
                let n = read_term_chunk(ReadTermChunkArgs {
                    blocks: &blk_refs,
                    docs: &self.docs[..ndocs],
                    fdl: &self.fdl,
                    nf,
                    first_byte: tslice[0],
                    cursor: &mut cur,
                    keys_out: &mut keys,
                    tf_out: &mut tf,
                    dl_out: &mut dl,
                    pos_out: &mut pbuf,
                    plen_out: &mut plen,
                });
                host.segw_put_postings(
                    &keys[..n],
                    &tf[..n],
                    &dl[..n],
                    &pbuf,
                    &plen[..n],
                    t.haspos,
                )?;
            }
            host.segw_end_term()?;
            if ti.is_multiple_of(1024) {
                host.check_interrupts()?;
            }
        }
        self.reset();
        Ok(())
    }

    pub fn spill_run<H: InvHost>(&mut self, host: &mut H) -> Result<SpillRunMeta, SiftError> {
        let mut order = vec![SortTerm::default(); self.nterms as usize];
        sort_terms(
            &self.terms[..self.nterms as usize],
            &self.tbytes[..self.tlen],
            &mut order,
        );
        let ndocs = self.ndocs as usize;
        let nf = self.nf as usize;
        let mut meta = SpillRunMeta {
            ndocs: self.ndocs,
            sum_dl: self.sum_dl,
            dict_bytes: (self.tlen as u64) + u64::from(self.nterms) * (INV_DICT_ENTRY_BYTES as u64),
            ..SpillRunMeta::default()
        };
        let mut sbuf = Vec::with_capacity(4096);
        let mut prev = 0u64;
        let mut pos = 0usize;
        loop {
            let n = encode_spill_docs_chunk(EncodeSpillDocsChunkArgs {
                docs: &self.docs[..ndocs],
                start_doc: pos,
                max_docs: INV_CHUNK,
                prev_key: &mut prev,
                positions: self.positions,
                nf,
                attr_layout: self.attr_layout,
                fdl: &self.fdl,
                attrs: &self.attrs,
                nulls: &self.nulls,
                sum_fdl: &mut meta.sum_fdl,
                out: &mut sbuf,
            });
            host.run_put(&sbuf)?;
            pos += n;
            if ndocs == 0 || pos >= ndocs {
                break;
            }
        }
        let blk_refs: Vec<&[u8]> = self.blocks[..self.used_blocks as usize]
            .iter()
            .map(Vec::as_slice)
            .collect();
        let mut hdr = Vec::with_capacity(300);
        for (ti, st) in order.iter().enumerate() {
            let t = &self.terms[st.idx as usize];
            let toff = t.term_off as usize;
            let tslice = &self.tbytes[toff..toff + usize::from(t.len)];
            host.run_sample(tslice)?;
            encode_spill_term_header(tslice, t.df, t.haspos, &mut hdr);
            host.run_put(&hdr)?;
            prev = 0;
            let mut cur = InvTermCursor::new(t);
            let mut posbytes = 0u64;
            while cur.left > 0 {
                let (_, pb) = encode_spill_term_chunk(EncodeSpillTermChunkArgs {
                    blocks: &blk_refs,
                    docs: &self.docs[..ndocs],
                    fdl: &self.fdl,
                    nf,
                    first_byte: tslice[0],
                    cursor: &mut cur,
                    prev_key: &mut prev,
                    max_postings: INV_CHUNK,
                    out: &mut sbuf,
                });
                host.run_put(&sbuf)?;
                posbytes += pb;
            }
            meta.maxdf = meta.maxdf.max(u64::from(t.df));
            meta.maxblob = meta
                .maxblob
                .max(u64::from(t.df) * INV_BLOB_POSTING_BYTES + posbytes);
            if ti.is_multiple_of(1024) {
                host.check_interrupts()?;
            }
        }
        self.reset();
        Ok(meta)
    }
}
