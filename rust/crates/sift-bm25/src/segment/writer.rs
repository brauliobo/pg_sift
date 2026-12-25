//! Immutable BM25 segment writer (`FMT1..FMT11`) writing `DOCMAP`, `POSTINGS`, `DICT`,
//! `DICTIDX`, root prefix array, `FST1` trailer, `LIVE`/`LIVE2` (+ `BND2` capacity),
//! and `SEGHEADER` page via [`PageSink`].
//!
//! Mirrors `src/bm25/writer.c` byte-for-byte.

use sift_abi::SIFT_RS_BLCKSZ;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_host::SiftError;

use crate::analyze::field_term_index;
use crate::bitmap::{ContainerType, SiftTid, chunk_encode, tid_blk, tid_gid, tid_off};
use crate::dict::DictWriter;
use crate::posting::{PostingWriter, ScoreRef};
use crate::segment::live::{write_live1, write_live2};
use crate::segment::{
    DocSbRef, FieldDlRef, FieldDlTrailer, SIFT_ATTR_HAS_FIELDDL, SIFT_BM25_SEGFMT_MAX,
    SIFT_DL_CODE_SHIFT, SIFT_FIELDDL_MAGIC, SIFT_NSECTIONS, SIFT_SEC_DICT, SIFT_SEC_DICTIDX,
    SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEG_POSITIONS, SIFT_SEGFMT_ATTR, SIFT_SEGFMT_F21,
    SIFT_SEGFMT_FIELDDL, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_FMT11, SIFT_SEGFMT_LIVEROWS,
    SIFT_SEGFMT_PACKED, SIFT_SEGFMT_POSBLK, SectionRef, SegHeaderData, SiftSegEntry, encode_dl_row,
    validate_nfields,
};
use crate::stream::{
    PageSink, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SiftPageType, StreamWriter, page_init,
    page_set_used,
};
use crate::{SIFT_MAX_FIELDS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};

/// Streaming immutable segment writer (`SiftSegmentWriter`).
#[derive(Debug)]
pub struct SegmentWriter<'a, S: PageSink> {
    sw: StreamWriter<'a, S>,
    seg_gen: u64,
    fmt: u8,
    positions: bool,
    score_ref: ScoreRef,
    nfields: usize,
    grouped_min_df: Option<usize>,

    // Doc accumulation state
    ndocs: u64,
    sum_dl: u64,
    last_key: SiftTid,
    sb_lo: u32,
    sb_hi: u32,
    cur_sb: u32,
    sb_ndocs: u32,
    sb_maxdl: u16,
    pagemask: [u64; SIFT_PAGEMASK_WORDS],
    maxoff: [usize; SIFT_SB_PAGES],
    offmask: Vec<[u64; SIFT_OFFMASK_WORDS]>,
    page_dl: Vec<Vec<u16>>,
    page_fdl: Vec<Vec<Vec<u16>>>, // [field][page_in_sb][slot]
    sbdir: Vec<DocSbRef>,

    // LIVE2 region tracking
    live2_regions: Vec<(u32, u64)>, // (sb_idx + 1, end_byte)
    live2_rows: Vec<u8>,

    // Field DL trailer & records
    field_recs: Vec<u8>,
    field_dir: Vec<FieldDlRef>,
    ft: FieldDlTrailer,

    // Section offsets & term phase
    docs_finished: bool,
    sections: [SectionRef; SIFT_NSECTIONS],
    pw: Option<PostingWriter>,
    dw: Option<DictWriter>,
    cur_term: Option<Vec<u8>>,
}

impl<'a, S: PageSink> SegmentWriter<'a, S> {
    /// Starts a new segment in `FMT11` (Format 2.4+ with FST1, BMW128, random-access sidecars).
    pub fn begin(sink: &'a mut S, seg_gen: u64, score_ref: ScoreRef, positions: bool) -> Self {
        Self::begin_format(sink, seg_gen, score_ref, positions, SIFT_SEGFMT_FMT11)
    }

    /// Starts a new segment targeting a specific segment format (`1..=11`).
    pub fn begin_format(
        sink: &'a mut S,
        seg_gen: u64,
        score_ref: ScoreRef,
        positions: bool,
        fmt: u8,
    ) -> Self {
        let clamped_fmt = fmt.clamp(1, SIFT_BM25_SEGFMT_MAX);
        Self {
            sw: StreamWriter::new(sink, seg_gen),
            seg_gen,
            fmt: clamped_fmt,
            positions,
            score_ref,
            nfields: 0,
            grouped_min_df: None,
            ndocs: 0,
            sum_dl: 0,
            last_key: 0,
            sb_lo: 0,
            sb_hi: 0,
            cur_sb: 0,
            sb_ndocs: 0,
            sb_maxdl: 0,
            pagemask: [0u64; SIFT_PAGEMASK_WORDS],
            maxoff: [0usize; SIFT_SB_PAGES],
            offmask: vec![[0u64; SIFT_OFFMASK_WORDS]; SIFT_SB_PAGES],
            page_dl: vec![Vec::new(); SIFT_SB_PAGES],
            page_fdl: Vec::new(),
            sbdir: Vec::new(),
            live2_regions: Vec::new(),
            live2_rows: Vec::new(),
            field_recs: Vec::new(),
            field_dir: Vec::new(),
            ft: FieldDlTrailer::default(),
            docs_finished: false,
            sections: [SectionRef::default(); SIFT_NSECTIONS],
            pw: None,
            dw: None,
            cur_term: None,
        }
    }

    /// Overrides the `df` threshold for selecting `GROUPED` vs `LIST` posting blobs (useful for tests).
    pub fn set_grouped_min_df(&mut self, min_df: usize) {
        self.grouped_min_df = Some(min_df);
    }

    /// Enables per-field document length tracking (`sift_segw_fields`). Must be called before first doc.
    pub fn set_fields(&mut self, nfields: usize) -> Result<(), SiftError> {
        if self.ndocs > 0 {
            return Err(SiftError::Invariant {
                msg: "set_fields called after documents were added".to_owned(),
            });
        }
        validate_nfields(nfields)?;
        if nfields == 0 {
            return Ok(());
        }
        self.nfields = nfields;
        if self.fmt < SIFT_SEGFMT_FIELDDL {
            self.fmt = SIFT_SEGFMT_FIELDLIVE;
        }
        self.page_fdl = (0..nfields)
            .map(|_| vec![Vec::new(); SIFT_SB_PAGES])
            .collect();
        self.ft = FieldDlTrailer {
            magic: SIFT_FIELDDL_MAGIC,
            nfields: nfields as u32,
            ..FieldDlTrailer::default()
        };
        Ok(())
    }

    fn dl_code(&self, maxdl: u16) -> u8 {
        if self.fmt < SIFT_SEGFMT_PACKED || maxdl > 255 {
            0
        } else if maxdl > 15 {
            1
        } else {
            2
        }
    }

    fn flush_sb(&mut self) -> Result<(), SiftError> {
        if self.sb_ndocs == 0 {
            return Ok(());
        }
        let mut om_flat = Vec::new();
        let mut np = 0u32;
        let mut nw = 1usize;
        for p in 0..SIFT_SB_PAGES {
            if ((self.pagemask[p / 64] >> (p % 64)) & 1) != 0 {
                om_flat.extend_from_slice(&self.offmask[p]);
                np += 1;
                nw = nw.max(self.maxoff[p].div_ceil(64));
            }
        }

        if self.fmt >= SIFT_SEGFMT_LIVEROWS {
            let w_bytes = (nw * 8) as u32;
            self.live2_rows.extend_from_slice(&w_bytes.to_le_bytes());
            self.live2_rows.extend_from_slice(&np.to_le_bytes());
            for &pw in &self.pagemask {
                self.live2_rows.extend_from_slice(&pw.to_le_bytes());
            }
            for k in 0..np as usize {
                for q in 0..nw {
                    self.live2_rows
                        .extend_from_slice(&om_flat[k * SIFT_OFFMASK_WORDS + q].to_le_bytes());
                }
            }
            let sb_idx = self.cur_sb - self.sb_lo;
            self.live2_regions
                .push((sb_idx + 1, self.live2_rows.len() as u64));
        }

        let code = self.dl_code(self.sb_maxdl);
        let chunk = chunk_encode(&self.pagemask, &om_flat, ContainerType::Auto);

        if self.nfields > 0 {
            for f in 0..self.nfields {
                let mut f_max = 0u16;
                for p in 0..SIFT_SB_PAGES {
                    if ((self.pagemask[p / 64] >> (p % 64)) & 1) != 0 {
                        for &v in &self.page_fdl[f][p][..self.maxoff[p]] {
                            if v > f_max {
                                f_max = v;
                            }
                        }
                    }
                }
                let fcode = if f_max > 0 { self.dl_code(f_max) } else { 0 };
                let foff = self.field_recs.len() as u64;
                if f_max > 0 {
                    for p in 0..SIFT_SB_PAGES {
                        if ((self.pagemask[p / 64] >> (p % 64)) & 1) != 0 {
                            let row = encode_dl_row(&self.page_fdl[f][p][..self.maxoff[p]], fcode);
                            self.field_recs.extend_from_slice(&row);
                        }
                    }
                }
                let flen = (self.field_recs.len() as u64 - foff) as u32;
                self.field_dir.push(FieldDlRef {
                    off: foff,
                    len: flen,
                    dlcode: fcode,
                });
            }
        }

        self.sw.pad4()?;
        let rec_off = self.sw.tell();
        self.sbdir.push(DocSbRef {
            sb: self.cur_sb,
            ndocs: self.sb_ndocs,
            off: rec_off,
        });
        let h0 = self.sb_ndocs | (u32::from(code) << SIFT_DL_CODE_SHIFT);
        let h1 = chunk.len() as u32;
        self.sw.write(&h0.to_le_bytes())?;
        self.sw.write(&h1.to_le_bytes())?;
        self.sw.write(&chunk)?;
        self.sw.pad4()?;

        for p in 0..SIFT_SB_PAGES {
            if ((self.pagemask[p / 64] >> (p % 64)) & 1) != 0 {
                let row = encode_dl_row(&self.page_dl[p][..self.maxoff[p]], code);
                self.sw.write(&row)?;
                self.offmask[p] = [0u64; SIFT_OFFMASK_WORDS];
                self.page_dl[p].clear();
                for f in 0..self.nfields {
                    self.page_fdl[f][p].clear();
                }
                self.maxoff[p] = 0;
            }
        }
        self.pagemask = [0u64; SIFT_PAGEMASK_WORDS];
        self.sb_ndocs = 0;
        self.sb_maxdl = 0;
        Ok(())
    }

    /// Adds one document (`key`, `dl`, optional `field_dls`) in strictly ascending `key` order.
    pub fn add_doc(
        &mut self,
        key: SiftTid,
        dl: u16,
        field_dls: Option<&[u16]>,
    ) -> Result<(), SiftError> {
        if self.docs_finished {
            return Err(SiftError::Invariant {
                msg: "segment docs must be added before terms".to_owned(),
            });
        }
        let off = tid_off(key) as usize;
        if !(1..=512).contains(&off) {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid heap offset {off}"),
            });
        }
        if self.ndocs > 0 && key <= self.last_key {
            return Err(SiftError::Invariant {
                msg: "segment docs must arrive in strictly ascending key order".to_owned(),
            });
        }
        if self.nfields > 0 {
            let Some(fdl) = field_dls else {
                return Err(SiftError::Invariant {
                    msg: "missing field_dls for fielded segment".to_owned(),
                });
            };
            if fdl.len() != self.nfields {
                return Err(SiftError::InvalidParam {
                    msg: format!("expected {} field_dls, got {}", self.nfields, fdl.len()),
                });
            }
        }

        let sb = tid_gid(key);
        let page = (tid_blk(key) as usize) & (SIFT_SB_PAGES - 1);
        if self.ndocs == 0 {
            self.sb_lo = sb;
            self.cur_sb = sb;
        } else if sb != self.cur_sb {
            self.flush_sb()?;
            self.cur_sb = sb;
        }
        self.pagemask[page / 64] |= 1u64 << (page % 64);
        self.offmask[page][(off - 1) / 64] |= 1u64 << ((off - 1) % 64);
        if self.page_dl[page].len() < off {
            self.page_dl[page].resize(off, 0);
        }
        self.page_dl[page][off - 1] = dl;
        if let Some(fdl) = field_dls {
            for (f, &v) in fdl.iter().enumerate() {
                if self.page_fdl[f][page].len() < off {
                    self.page_fdl[f][page].resize(off, 0);
                }
                self.page_fdl[f][page][off - 1] = v;
                self.ft.sum_dl[f] += u64::from(v);
                if v > 0 {
                    self.ft.ndocs_nz[f] += 1;
                }
            }
        }
        if off > self.maxoff[page] {
            self.maxoff[page] = off;
        }
        if dl > self.sb_maxdl {
            self.sb_maxdl = dl;
        }
        self.sb_ndocs += 1;
        self.ndocs += 1;
        self.sum_dl += u64::from(dl);
        self.last_key = key;
        Ok(())
    }

    /// Finalizes `DOCMAP` and computes `avgdl_ref` before adding terms.
    pub fn finish_docs(&mut self) -> Result<ScoreRef, SiftError> {
        if self.docs_finished {
            return Ok(self.score_ref);
        }
        if self.ndocs == 0 {
            return Err(SiftError::Invariant {
                msg: "cannot finish segment without documents".to_owned(),
            });
        }
        self.flush_sb()?;
        self.sb_hi = self.cur_sb;
        self.sw.pad4()?;

        let nsb = self.sbdir.len() as u32;
        if self.fmt >= SIFT_SEGFMT_ATTR {
            let recs_end = self.sw.tell();
            let fstart = if self.nfields > 0 {
                let s = self.sw.tell();
                self.sw.write(&self.field_recs)?;
                self.sw.pad4()?;
                s
            } else {
                0
            };
            for r in &self.sbdir {
                self.sw.write(&r.to_le_bytes())?;
            }
            if self.nfields > 0 {
                self.ft.fdir_off = self.sw.tell();
                for entry in &self.field_dir {
                    let mut adj = *entry;
                    adj.off += fstart;
                    self.sw.write(&adj.to_le_bytes())?;
                }
                self.sw.write(&self.ft.to_le_bytes())?;
            }
            let colflags = if self.fmt >= SIFT_SEGFMT_F21 && self.nfields > 0 {
                SIFT_ATTR_HAS_FIELDDL
            } else {
                0u32
            };
            self.sw.write(&recs_end.to_le_bytes())?;
            self.sw.write(&colflags.to_le_bytes())?;
            self.sw.write(&nsb.to_le_bytes())?;
        } else {
            for r in &self.sbdir {
                self.sw.write(&r.to_le_bytes())?;
            }
            self.sw.write(&nsb.to_le_bytes())?;
        }

        let docmap_end = self.sw.tell();
        self.sections[SIFT_SEC_DOCMAP] = SectionRef {
            off: 0,
            len: docmap_end,
        };
        self.sections[SIFT_SEC_POSTINGS].off = docmap_end;

        self.score_ref.avgdl = (self.sum_dl as f64 / self.ndocs as f64) as f32;
        if self.fmt >= SIFT_SEGFMT_FIELDLIVE {
            for f in 0..self.nfields {
                self.score_ref.avgdl_ref[f] = (self.ft.sum_dl[f] as f64 / self.ndocs as f64) as f32;
            }
        }
        self.docs_finished = true;

        let mut pw = PostingWriter::new(self.score_ref);
        pw.configure_format(self.fmt);
        if let Some(min_df) = self.grouped_min_df {
            pw.grouped_min_df = min_df;
        }
        self.pw = Some(pw);
        self.dw = Some(DictWriter::begin(
            docmap_end,
            self.fmt >= SIFT_SEGFMT_PACKED,
            self.fmt >= SIFT_SEGFMT_POSBLK,
            self.fmt >= SIFT_SEGFMT_F21,
        ));
        Ok(self.score_ref)
    }

    /// Begins a new term in strictly ascending byte order.
    pub fn begin_term(&mut self, term: &[u8]) -> Result<&mut PostingWriter, SiftError> {
        if !self.docs_finished {
            self.finish_docs()?;
        }
        let field = term
            .first()
            .and_then(|&b| field_term_index(b, SIFT_MAX_FIELDS));
        self.cur_term = Some(term.to_vec());
        let pw = self.pw.as_mut().ok_or_else(|| SiftError::Invariant {
            msg: "posting writer not initialized".to_owned(),
        })?;
        pw.set_field(field);
        Ok(pw)
    }

    /// Finishes the current term, writing its posting blob and dictionary entry.
    pub fn end_term(&mut self) -> Result<(), SiftError> {
        let term = self.cur_term.take().ok_or_else(|| SiftError::Invariant {
            msg: "end_term called without begin_term".to_owned(),
        })?;
        let pw = self.pw.as_mut().ok_or_else(|| SiftError::Invariant {
            msg: "posting writer not initialized".to_owned(),
        })?;
        let info = pw.finish_stream(&mut self.sw)?;
        let dw = self.dw.as_mut().ok_or_else(|| SiftError::Invariant {
            msg: "dict writer not initialized".to_owned(),
        })?;
        dw.add(&term, &info)?;
        Ok(())
    }

    /// Writes `DICT`, `DICTIDX`, root array, `FST1`, `LIVE`/`LIVE2`, and `SEGHEADER`,
    /// returning the completed [`SiftSegEntry`].
    pub fn finish(mut self) -> Result<SiftSegEntry, SiftError> {
        if !self.docs_finished {
            self.finish_docs()?;
        }
        let post_end = self.sw.tell();
        self.sections[SIFT_SEC_POSTINGS].len = post_end - self.sections[SIFT_SEC_POSTINGS].off;

        let dw = self.dw.take().ok_or_else(|| SiftError::Invariant {
            msg: "dict writer missing on finish".to_owned(),
        })?;
        let dict_sec = dw.finish(&mut self.sw)?;
        self.sections[SIFT_SEC_DICT] = SectionRef {
            off: dict_sec.dict_off,
            len: dict_sec.dict_len,
        };
        self.sections[SIFT_SEC_DICTIDX] = SectionRef {
            off: dict_sec.idx_off,
            len: dict_sec.idx_len,
        };

        let stream_bytes = self.sw.tell();
        let (sink, extents) = self.sw.finish_with_sink()?;

        let nsb = self.sb_hi - self.sb_lo + 1;
        let (live_first, live_npages) = if self.fmt >= SIFT_SEGFMT_LIVEROWS {
            let mut reg_ends = vec![0u64; (nsb as usize) + 1];
            let mut cur_end = 0u64;
            let mut ri = 0usize;
            for (i, slot) in reg_ends.iter_mut().enumerate() {
                if ri < self.live2_regions.len() && self.live2_regions[ri].0 as usize == i {
                    cur_end = self.live2_regions[ri].1;
                    ri += 1;
                }
                *slot = cur_end;
            }
            write_live2(
                sink,
                self.seg_gen,
                nsb,
                dict_sec.nslots,
                &reg_ends,
                &self.live2_rows,
                self.fmt >= SIFT_SEGFMT_FIELDLIVE && self.nfields > 0,
            )?
        } else {
            write_live1(sink, self.seg_gen, nsb, self.ndocs)?
        };

        let hdr = SegHeaderData {
            seg_gen: self.seg_gen,
            ndocs: self.ndocs,
            sum_dl: self.sum_dl,
            nterms: dict_sec.nterms,
            avgdl_ref: self.score_ref.avgdl,
            sb_lo: self.sb_lo,
            sb_hi: self.sb_hi,
            live_first,
            live_npages,
            dictroot_n: dict_sec.root_n,
            dictroot_off: dict_sec.root_off,
            sections: self.sections,
            extents,
        };
        let hdr_bytes = hdr.serialize();
        if hdr_bytes.len() > SIFT_PAGE_PAYLOAD {
            return Err(SiftError::limit(
                format!(
                    "segment header takes {} bytes, exceeding page payload {SIFT_PAGE_PAYLOAD}",
                    hdr_bytes.len()
                ),
                "Consolidate extents.",
            ));
        }
        let mut hpage = [0u8; SIFT_RS_BLCKSZ];
        page_init(&mut hpage, SiftPageType::SegHeader, self.seg_gen);
        hpage[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + hdr_bytes.len()]
            .copy_from_slice(&hdr_bytes);
        page_set_used(&mut hpage, hdr_bytes.len());
        let header_blk = sink.write_page(hpage)?;

        let total_bytes = stream_bytes
            + u64::from(live_npages) * (SIFT_RS_BLCKSZ as u64)
            + (SIFT_RS_BLCKSZ as u64);
        Ok(SiftSegEntry {
            seg_gen: self.seg_gen,
            kind: SIFT_SEG_IMMUTABLE,
            format: self.fmt,
            flags: if self.positions {
                SIFT_SEG_POSITIONS
            } else {
                0
            },
            header_blk,
            sb_lo: self.sb_lo,
            sb_hi: self.sb_hi,
            reserved: 0,
            pad: 0,
            ndocs: self.ndocs,
            sum_dl: self.sum_dl,
            bytes: total_bytes,
        })
    }
}
