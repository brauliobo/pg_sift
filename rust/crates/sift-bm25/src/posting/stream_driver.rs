//! Safe streamed posting cursor driver (`SiftPostStream` / `SiftPostWindow` /
//! Format 11 LIST streaming / streamed TF decoding / BMW128 upper bound scan)
//! drained from `src/bm25/bridge/posting.c`, `src/bm25/posting/window.h`, and
//! `src/bm25/posting/tf.h` into `#![forbid(unsafe_code)]` Rust.

use crate::varint::align4;
use sift_host::SiftError;

use crate::SIFT_BLKS_PER_SB;
use crate::bitmap::SIFT_LIST_OB_MAX;
use crate::posting::postw_logic::{CGroupScore, CWinDirEnt};
use crate::posting::tf::CGroupBounds;
use crate::posting::tf::CTfPos;
use crate::posting::tf::expand_bounds;
use crate::posting::tf::stream_finish_layout;
use crate::posting::{SIFT_GS_BLKBOUND, SIFT_POST_WINDOW, SiftBmw128, list_restart_count};
use crate::varint::{get_u24, get_varint_n};

const SIFT_TERM_SPARSE: u8 = 0x01;
const SIFT_TERM_FMT11: u8 = 0x80;
const SIFT_F_POFF64: u8 = 0x02;
pub(crate) const SIFT_KERN_PAD: usize = 64;

/// Phase-visit IDs for testing counters matching `bm25_rank_stream` resource IDs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StreamPhase {
    WindowScores,
    StreamScores,
    WindowSeek,
    ExpandBounds,
    PostWindowSeek,
    PostOpenStream,
}

/// Host I/O and stats hooks for `PostStreamState`.
pub trait PostStreamHost {
    fn read_bytes(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn on_phase(&mut self, _phase: StreamPhase) {}
    fn on_meta_bytes(&mut self, _bytes: usize) {}
    fn on_meta_decoded(&mut self, _n: u32) {}
    fn on_resident_groups(&mut self, _n: u32) {}
    fn on_stream_group(&mut self) {}
    fn on_stream_bytes(&mut self, _bytes: usize) {}
    fn on_tf_decode(&mut self, _is_block: bool, _cnt: u32) {}
    fn decode_tf(&mut self, l1: &[u8], nib: &[u8], esc: &[u8], pos: &mut CTfPos, cnt: u32);
    fn bmw128_ub_scan(
        &mut self,
        arr: &[SiftBmw128],
        k1_1mb: f32,
        k1_b_inv: f32,
        w_scale: f32,
    ) -> f32;
}

/// One decoded 8-group metadata window (`SiftPostWindow`).
#[derive(Clone, Debug)]
pub struct PostWindow {
    pub first: u32,
    pub n: u32,
    pub row: u32,
    pub rows: u32,
    pub loaded: bool,
    pub key: [u32; SIFT_POST_WINDOW],
    pub base: [u32; SIFT_POST_WINDOW + 1],
    pub poff32: [u32; SIFT_POST_WINDOW + 1],
    pub poff64: [u64; SIFT_POST_WINDOW + 1],
    pub score: [CGroupScore; SIFT_POST_WINDOW],
    pub next_nib: u32,
    pub next_esc: u32,
    pub bounds: [CGroupBounds; SIFT_POST_WINDOW],
}

impl Default for PostWindow {
    fn default() -> Self {
        Self {
            first: 0,
            n: 0,
            row: 0,
            rows: 0,
            loaded: false,
            key: [0; SIFT_POST_WINDOW],
            base: [0; SIFT_POST_WINDOW + 1],
            poff32: [0; SIFT_POST_WINDOW + 1],
            poff64: [0; SIFT_POST_WINDOW + 1],
            score: [CGroupScore::default(); SIFT_POST_WINDOW],
            next_nib: 0,
            next_esc: 0,
            bounds: [CGroupBounds::default(); SIFT_POST_WINDOW],
        }
    }
}

/// Per-window summary built in `stream_scores` for pre-FMT11 streamed terms.
#[derive(Copy, Clone, Debug, Default)]
pub struct PostWinSummary {
    pub row: u32,
    pub max_score_bound: u8,
}

/// Decoded stream open parameters returned to the cursor header.
#[derive(Copy, Clone, Debug, Default)]
pub struct StreamOpenMeta {
    pub ng: u32,
    pub nbmw: u32,
    pub poslen: u64,
    pub nck: u32,
    pub is_list: bool,
    pub list_ob: u8,
    pub list_w: u32,
    pub plen: u64,
}

/// Loaded LIST span slice metadata for `list_stream_seek`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ListSpanSlice {
    pub len: usize,
    pub prev: u64,
    pub n: u32,
    pub rank_lo: u32,
    pub rank_hi: u32,
}

/// Safe streamed posting state (`SiftPostStream`).
#[derive(Clone, Debug)]
pub struct PostStreamState {
    pub post_off: u64,
    pub codec_len: u64,
    pub df: u32,
    pub nnib: u32,
    pub flags: u8,
    pub ng: u32,
    pub win: [PostWindow; 2],
    pub wins: Vec<PostWinSummary>,
    pub nwin: u32,
    pub offsets: u64,
    pub bases: u64,
    pub scores: u64,
    pub plen: u64,
    pub nrows: u32,
    pub wide: bool,
    pub groups: u64,
    pub blkrows: u64,
    pub bmw: u64,
    pub nbmw: u32,
    pub l1: u64,
    pub nib: u64,
    pub esc: u64,
    pub end: u64,
    pub has_windir: bool,
    pub windir: u64,
    pub tf_ckpts: u64,
    pub ntf_ckpts: u32,
    pub is_list: bool,
    pub list_ob: u8,
    pub list_w: u32,
    pub list_head_len: u64,
    pub list_restarts: u64,
    pub nlist_restart: u32,
    pub list_span_idx: u32,
    pub list_span_lo: u32,
    pub list_span_hi: u32,
    pub list_span_prev: u64,
    pub payload: Vec<u8>,
    pub tf_buf: Vec<u8>,
}

pub(crate) fn corrupt_blob(post_off: u64) -> SiftError {
    SiftError::CorruptIndex {
        msg: format!("sift: term blob at {post_off} does not match its dictionary entry"),
        detail: String::new(),
    }
}

pub(crate) fn read_meta<H: PostStreamHost>(
    host: &mut H,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    host.on_meta_bytes(dst.len());
    host.read_bytes(off, dst)
}

fn decode_group_score(raw: &[u8]) -> CGroupScore {
    CGroupScore {
        nib_base: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
        esc_base: u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
        bound: raw[8],
        flags: raw[9],
        blk_mask: u16::from_le_bytes([raw[10], raw[11]]),
    }
}

fn decode_windir_ent(raw: &[u8]) -> CWinDirEnt {
    CWinDirEnt {
        last_gid: [raw[0], raw[1], raw[2]],
        max_bound: raw[3],
        row_prefix: u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
    }
}

fn w_for(maxoff: u32) -> u32 {
    if maxoff <= 8 {
        1
    } else if maxoff <= 16 {
        2
    } else if maxoff <= 32 {
        4
    } else if maxoff <= 64 {
        8
    } else {
        maxoff.div_ceil(64) * 8
    }
}

impl PostStreamState {
    /// Opens a streamed posting cursor (Format 11 LIST or GROUPED).
    #[allow(clippy::too_many_arguments)]
    pub fn open<H: PostStreamHost>(
        host: &mut H,
        post_off: u64,
        blob_len: u64,
        codec_len: u64,
        df: u32,
        nnib: u32,
        pos_len: u64,
        flags: u8,
    ) -> Result<(Self, StreamOpenMeta), SiftError> {
        host.on_phase(StreamPhase::PostOpenStream);
        let end = post_off + blob_len;
        let mut s = Self {
            post_off,
            codec_len,
            df,
            nnib,
            flags,
            ng: 0,
            win: [PostWindow::default(), PostWindow::default()],
            wins: Vec::new(),
            nwin: 0,
            offsets: 0,
            bases: 0,
            scores: 0,
            plen: 0,
            nrows: 0,
            wide: false,
            groups: 0,
            blkrows: 0,
            bmw: 0,
            nbmw: 0,
            l1: 0,
            nib: 0,
            esc: 0,
            end,
            has_windir: false,
            windir: 0,
            tf_ckpts: 0,
            ntf_ckpts: 0,
            is_list: false,
            list_ob: 0,
            list_w: 0,
            list_head_len: 0,
            list_restarts: 0,
            nlist_restart: 0,
            list_span_idx: 0,
            list_span_lo: 0,
            list_span_hi: 0,
            list_span_prev: 0,
            payload: Vec::new(),
            tf_buf: Vec::new(),
        };

        if (flags & SIFT_TERM_SPARSE) != 0 {
            let nlr = list_restart_count(df) as u64;
            let hlen = (codec_len as usize).min(16);
            if hlen < 3 || codec_len > blob_len || nlr == 0 {
                return Err(corrupt_blob(post_off));
            }
            let mut hdr = [0u8; 16];
            read_meta(host, post_off, &mut hdr[..hlen])?;
            if (hdr[0] & 0x0f) != 1 || hdr[1] > SIFT_LIST_OB_MAX {
                return Err(corrupt_blob(post_off));
            }
            let Some((nval, used)) = get_varint_n(&hdr[2..hlen]) else {
                return Err(corrupt_blob(post_off));
            };
            if nval != u64::from(df) {
                return Err(corrupt_blob(post_off));
            }
            s.is_list = true;
            s.list_ob = hdr[1];
            s.list_w = w_for(1u32 << hdr[1]);
            s.list_head_len = (2 + used) as u64;
            s.list_restarts = post_off + align4(codec_len);
            s.nlist_restart = nlr as u32;
            s.l1 = s.list_restarts + nlr * 24;
        } else {
            if codec_len < 12 || codec_len > blob_len {
                return Err(corrupt_blob(post_off));
            }
            let mut head = [0u8; 12];
            read_meta(host, post_off, &mut head)?;
            let kind = head[0] & 0x0f;
            let bflags = head[0] >> 4;
            let nval = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
            let ng = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
            let wide = (bflags & SIFT_F_POFF64) != 0;
            let tables = if wide {
                24 + 16 * u64::from(ng)
            } else {
                12 + 4 * (3 * u64::from(ng) + 2)
            };
            if kind != 2 || nval != df || ng == 0 || tables > codec_len {
                return Err(corrupt_blob(post_off));
            }
            s.ng = ng;
            s.wide = wide;
            s.groups = post_off + tables;
            if (flags & SIFT_TERM_FMT11) != 0 {
                let side_off = post_off + align4(codec_len);
                let nwin = u64::from(ng).div_ceil(SIFT_POST_WINDOW as u64);
                if side_off + 8 + nwin * 8 + u64::from(ng) * 12 > end {
                    return Err(corrupt_blob(post_off));
                }
                let mut shdr = [0u8; 8];
                read_meta(host, side_off, &mut shdr)?;
                let total_rows = u32::from_le_bytes([shdr[0], shdr[1], shdr[2], shdr[3]]);
                let total_tf_ckpts = u32::from_le_bytes([shdr[4], shdr[5], shdr[6], shdr[7]]);
                if total_rows > ng || total_tf_ckpts > ng {
                    return Err(corrupt_blob(post_off));
                }
                s.has_windir = true;
                s.nwin = nwin as u32;
                s.windir = side_off + 8;
                s.scores = s.windir + nwin * 8;
                s.blkrows = s.scores + u64::from(ng) * 12;
                s.nrows = total_rows;
                s.tf_ckpts = s.blkrows + u64::from(total_rows) * (SIFT_BLKS_PER_SB as u64);
                s.ntf_ckpts = total_tf_ckpts;
                s.l1 = s.tf_ckpts + u64::from(total_tf_ckpts) * 24;
                s.read_directory(host, tables)?;
            } else {
                if align4(codec_len) + u64::from(ng) * 12 > blob_len {
                    return Err(corrupt_blob(post_off));
                }
                s.scores = post_off + align4(codec_len);
                s.blkrows = s.scores + u64::from(ng) * 12;
                s.read_directory(host, tables)?;
                s.read_stream_scores(host)?;
                s.l1 = s.blkrows + u64::from(s.nrows) * (SIFT_BLKS_PER_SB as u64);
            }
        }

        let Some((bmw, nbmw, l1, nib, esc, out_poslen, nck)) =
            stream_finish_layout(flags, df, nnib, pos_len, s.l1, end)
        else {
            return Err(corrupt_blob(post_off));
        };
        s.bmw = bmw;
        s.nbmw = nbmw;
        s.l1 = l1;
        s.nib = nib;
        s.esc = esc;
        let meta = StreamOpenMeta {
            ng: s.ng,
            nbmw,
            poslen: out_poslen,
            nck,
            is_list: s.is_list,
            list_ob: s.list_ob,
            list_w: s.list_w,
            plen: s.plen,
        };
        Ok((s, meta))
    }

    pub fn clone_fresh(&self) -> Self {
        let mut copy = self.clone();
        copy.payload.clear();
        copy.payload.shrink_to_fit();
        copy.tf_buf.clear();
        copy.tf_buf.shrink_to_fit();
        copy.list_span_idx = 0;
        copy
    }

    pub(crate) fn approx_mem_bytes(&self) -> usize {
        core::mem::size_of::<Self>()
            + self.wins.capacity() * core::mem::size_of::<PostWinSummary>()
            + self.payload.capacity()
            + self.tf_buf.capacity()
    }

    fn read_directory<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        tables: u64,
    ) -> Result<(), SiftError> {
        let dir = self.post_off + 12 + 4 * u64::from(self.ng);
        let width = if self.wide { 8u64 } else { 4u64 };
        self.offsets = dir
            + if self.wide {
                4 * (u64::from(self.ng) + 1)
            } else {
                0
            };
        self.bases = dir
            + if self.wide {
                0
            } else {
                4 * (u64::from(self.ng) + 1)
            };
        let mut init_b = [0u8; 8];
        let mut plen_b = [0u8; 8];
        let mut base_b = [0u8; 4];
        let mut last_b = [0u8; 4];
        read_meta(host, self.offsets, &mut init_b[..width as usize])?;
        read_meta(
            host,
            self.offsets + width * u64::from(self.ng),
            &mut plen_b[..width as usize],
        )?;
        read_meta(host, self.bases, &mut base_b)?;
        read_meta(host, self.bases + 4 * u64::from(self.ng), &mut last_b)?;
        let initial = u64::from_le_bytes(init_b);
        self.plen = u64::from_le_bytes(plen_b);
        let base = u32::from_le_bytes(base_b);
        let last = u32::from_le_bytes(last_b);
        if initial != 0 || base != 0 || last != self.df || self.plen > self.codec_len - tables {
            return Err(corrupt_blob(self.post_off));
        }
        Ok(())
    }

    fn load_window_scores<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        slot: usize,
        first: u32,
    ) -> Result<u32, SiftError> {
        host.on_phase(StreamPhase::WindowScores);
        let n = (SIFT_POST_WINDOW as u32).min(self.ng - first);
        let mut raw = [0u8; SIFT_POST_WINDOW * 12];
        read_meta(
            host,
            self.scores + u64::from(first) * 12,
            &mut raw[..(n as usize) * 12],
        )?;
        let mut rows = 0u32;
        let w = &mut self.win[slot];
        w.first = first;
        w.n = n;
        w.loaded = false;
        for i in 0..n as usize {
            let gs = decode_group_score(&raw[i * 12..(i + 1) * 12]);
            rows += u32::from((gs.flags & SIFT_GS_BLKBOUND) != 0);
            w.score[i] = gs;
        }
        w.rows = rows;
        host.on_resident_groups(self.win[0].n + self.win[1].n);
        Ok(rows)
    }

    fn read_stream_scores<H: PostStreamHost>(&mut self, host: &mut H) -> Result<(), SiftError> {
        host.on_phase(StreamPhase::StreamScores);
        let nwin = self.ng.div_ceil(SIFT_POST_WINDOW as u32);
        self.nwin = nwin;
        self.wins = vec![PostWinSummary::default(); nwin as usize];
        let mut end = self.ng;
        while end > 0 {
            let first = (end - 1) / (SIFT_POST_WINDOW as u32) * (SIFT_POST_WINDOW as u32);
            let wi = (first / (SIFT_POST_WINDOW as u32)) as usize;
            let slot = wi & 1;
            host.check_interrupts()?;
            let rows = self.load_window_scores(host, slot, first)?;
            self.nrows += rows;
            let wn = self.win[slot].n;
            host.on_meta_decoded(wn);
            let mut wmax = 0u8;
            for j in 0..wn as usize {
                wmax = wmax.max(self.win[slot].score[j].bound);
            }
            self.win[slot].row = self.nrows;
            self.wins[wi].row = self.nrows;
            self.wins[wi].max_score_bound = wmax;
            end = first;
        }
        for summary in &mut self.wins {
            summary.row = self.nrows - summary.row;
        }
        for slot in 0..2 {
            self.win[slot].row = self.nrows - self.win[slot].row;
        }
        Ok(())
    }

    fn read_windir<H: PostStreamHost>(
        &self,
        host: &mut H,
        win_idx: u32,
    ) -> Result<CWinDirEnt, SiftError> {
        let mut raw = [0u8; 8];
        read_meta(host, self.windir + u64::from(win_idx) * 8, &mut raw)?;
        Ok(decode_windir_ent(&raw))
    }

    fn window_seek<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        slot: usize,
        first: u32,
    ) -> Result<(), SiftError> {
        host.on_phase(StreamPhase::WindowSeek);
        let wi = first / (SIFT_POST_WINDOW as u32);
        if self.has_windir {
            let ent = self.read_windir(host, wi)?;
            self.load_window_scores(host, slot, first)?;
            self.win[slot].row = ent.row_prefix;
            return Ok(());
        }
        self.load_window_scores(host, slot, first)?;
        self.win[slot].row = self.wins[wi as usize].row;
        Ok(())
    }

    /// Loads window containing group index `i` and returns its slot (`0` or `1`).
    pub fn ensure_window<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        i: u32,
    ) -> Result<usize, SiftError> {
        let first = i / (SIFT_POST_WINDOW as u32) * (SIFT_POST_WINDOW as u32);
        let slot = ((first / (SIFT_POST_WINDOW as u32)) & 1) as usize;
        if self.win[slot].first != first || self.win[slot].n == 0 {
            self.window_seek(host, slot, first)?;
        }
        if self.win[slot].loaded {
            return Ok(slot);
        }
        let wn = self.win[slot].n as usize;
        let read_u32s = |host: &mut H, off: u64, dst: &mut [u32]| -> Result<(), SiftError> {
            let mut raw = [0u8; (SIFT_POST_WINDOW + 1) * 4];
            let nb = dst.len() * 4;
            read_meta(host, off, &mut raw[..nb])?;
            for (j, out) in dst.iter_mut().enumerate() {
                *out = u32::from_le_bytes(raw[j * 4..(j + 1) * 4].try_into().unwrap_or([0; 4]));
            }
            Ok(())
        };
        read_u32s(
            host,
            self.post_off + 12 + 4 * u64::from(first),
            &mut self.win[slot].key[..wn],
        )?;
        read_u32s(
            host,
            self.bases + 4 * u64::from(first),
            &mut self.win[slot].base[..=wn],
        )?;
        if self.wide {
            let mut poff_raw = [0u8; (SIFT_POST_WINDOW + 1) * 8];
            read_meta(
                host,
                self.offsets + 8 * u64::from(first),
                &mut poff_raw[..(wn + 1) * 8],
            )?;
            for j in 0..=wn {
                self.win[slot].poff64[j] =
                    u64::from_le_bytes(poff_raw[j * 8..(j + 1) * 8].try_into().unwrap_or([0; 8]));
            }
        } else {
            read_u32s(
                host,
                self.offsets + 4 * u64::from(first),
                &mut self.win[slot].poff32[..=wn],
            )?;
        }
        if first + (wn as u32) < self.ng {
            let mut next_raw = [0u8; 8];
            read_meta(
                host,
                self.scores + u64::from(first + wn as u32) * 12,
                &mut next_raw,
            )?;
            self.win[slot].next_nib =
                u32::from_le_bytes([next_raw[0], next_raw[1], next_raw[2], next_raw[3]]);
            self.win[slot].next_esc =
                u32::from_le_bytes([next_raw[4], next_raw[5], next_raw[6], next_raw[7]]);
        }
        let mut rows = [0u8; SIFT_POST_WINDOW * SIFT_BLKS_PER_SB];
        let nrows_w = self.win[slot].rows as usize;
        if nrows_w > 0 {
            read_meta(
                host,
                self.blkrows + u64::from(self.win[slot].row) * (SIFT_BLKS_PER_SB as u64),
                &mut rows[..nrows_w * SIFT_BLKS_PER_SB],
            )?;
        }
        host.on_phase(StreamPhase::ExpandBounds);
        let w = &mut self.win[slot];
        expand_bounds(
            &w.key[..wn],
            &w.score[..wn],
            &rows[..nrows_w * SIFT_BLKS_PER_SB],
            &mut w.bounds[..wn],
        );
        host.on_meta_decoded(wn as u32);
        w.loaded = true;
        Ok(slot)
    }

    pub fn window_max_bound<H: PostStreamHost>(
        &self,
        host: &mut H,
        win: u32,
    ) -> Result<i32, SiftError> {
        if win >= self.nwin {
            return Ok(-1);
        }
        if self.has_windir {
            let ent = self.read_windir(host, win)?;
            return Ok(i32::from(ent.max_bound));
        }
        if self.wins.is_empty() {
            return Ok(-1);
        }
        Ok(i32::from(self.wins[win as usize].max_score_bound))
    }

    fn read_stream_key<H: PostStreamHost>(&self, host: &mut H, i: u32) -> Result<u32, SiftError> {
        let mut raw = [0u8; 4];
        read_meta(host, self.post_off + 12 + 4 * u64::from(i), &mut raw)?;
        Ok(u32::from_le_bytes(raw) >> 8)
    }

    pub fn window_seek_gid<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        start: u32,
        gid: u32,
    ) -> Result<u32, SiftError> {
        host.on_phase(StreamPhase::PostWindowSeek);
        let mut lo = start;
        let mut hi = self.ng;
        for slot in 0..2 {
            let w = &self.win[slot];
            if !w.loaded || w.first + w.n <= start {
                continue;
            }
            if gid > w.bounds[(w.n - 1) as usize].gid {
                lo = lo.max(w.first + w.n);
            } else if gid < w.bounds[0].gid {
                hi = hi.min(w.first);
            } else {
                let mut j = start.max(w.first) - w.first;
                while w.bounds[j as usize].gid < gid {
                    j += 1;
                }
                return Ok(w.first + j);
            }
        }
        if lo < hi && self.has_windir {
            let mut wlo = lo / (SIFT_POST_WINDOW as u32);
            let mut whi = hi.div_ceil(SIFT_POST_WINDOW as u32);
            while wlo < whi {
                let wmid = wlo + (whi - wlo) / 2;
                let ent = self.read_windir(host, wmid)?;
                if get_u24(ent.last_gid) < gid {
                    wlo = wmid + 1;
                } else {
                    whi = wmid;
                }
            }
            if wlo >= self.nwin {
                return Ok(self.ng);
            }
            let slot = self.ensure_window(host, wlo * (SIFT_POST_WINDOW as u32))?;
            let w = &self.win[slot];
            let mut j = lo.max(w.first) - w.first;
            while j < w.n && w.bounds[j as usize].gid < gid {
                j += 1;
            }
            return Ok(w.first + j);
        }
        if lo < hi && gid > lo {
            if self.read_stream_key(host, lo)? >= gid {
                return Ok(lo);
            }
            lo += 1;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self.read_stream_key(host, mid)? < gid {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
        }
        Ok(lo)
    }

    pub fn read_group_payload<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        off: u64,
        len: u32,
    ) -> Result<&[u8], SiftError> {
        if u64::from(len) > 4 * 256 * 512 + 32 {
            return Err(corrupt_blob(self.post_off));
        }
        let need = (len as usize) + SIFT_KERN_PAD;
        if self.payload.len() < need {
            self.payload.resize(need, 0);
        }
        host.on_stream_bytes(self.approx_mem_bytes());
        host.on_stream_group();
        host.read_bytes(self.groups + off, &mut self.payload[..len as usize])?;
        self.payload[len as usize..need].fill(0);
        Ok(&self.payload[..len as usize])
    }
}
