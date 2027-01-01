use super::io::{batch_pos_limit, io_put_rs, io_varint_rs};
use super::merge_docs::runs_merge_docs_rs;
use super::reader::{post_next_rs, post_read_rs, reader_next_term_rs, run_sample_rs};
use super::*;
use crate::host::{check_interrupts_err, pg_mem_sample};
use crate::postw_api::CSiftPostingWriter;
use sift_abi::heap::{sift_down, sift_up};
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;

struct MergeBatch {
    n: usize,
    keys: [u64; BATCH],
    tf: [u8; BATCH],
    dl: [u16; BATCH],
    plen: [u32; BATCH],
    pos: Vec<u8>,
    limit: usize,
}

impl MergeBatch {
    fn flush(&mut self, writer: &mut CSiftPostingWriter, positions: bool) -> Result<(), SiftError> {
        let n = self.n;
        if n == 0 {
            return Ok(());
        }
        writer.add(
            &self.keys[..n],
            &self.tf[..n],
            &self.dl[..n],
            positions.then_some((&self.pos[..], &self.plen[..n])),
        )?;
        if self.pos.len() >= self.limit / 4 {
            pg_mem_sample();
        }
        self.n = 0;
        self.pos.clear();
        Ok(())
    }

    fn push(
        &mut self,
        writer: &mut CSiftPostingWriter,
        (key, tf, dl): (u64, u8, u16),
        record: Option<&[u8]>,
    ) -> Result<(), SiftError> {
        if let Some(bytes) = record {
            if self.pos.len() + bytes.len() > self.limit {
                self.flush(writer, true)?;
                if bytes.len() > self.limit {
                    return writer.add(&[key], &[tf], &[dl], Some((bytes, &[bytes.len() as u32])));
                }
            }
            self.pos.extend_from_slice(bytes);
            self.plen[self.n] = bytes.len() as u32;
        }
        self.keys[self.n] = key;
        self.tf[self.n] = tf;
        self.dl[self.n] = dl;
        self.n += 1;
        if self.n == BATCH {
            self.flush(writer, record.is_some())?;
        }
        Ok(())
    }
}

enum TermOutput<'a> {
    Segment(&'a mut CSiftPostingWriter),
    Run { io: &'a mut CRunIO, previous: u64, bytes: u64 },
}

impl<'a> TermOutput<'a> {
    fn begin(output: &'a mut MergeOutput<'_, '_>, term: &[u8], df: u64, positions: bool) -> Result<Self, SiftError> {
        match output {
            MergeOutput::Segment(sw) => {
                let writer = unsafe { crate::writer::begin_term(sw, term)? };
                writer.expect_df(df);
                Ok(Self::Segment(writer))
            }
            MergeOutput::Run { io, .. } => {
                run_sample_rs(io, term)?;
                io_varint_rs(io, term.len() as u64)?;
                io_put_rs(io, term)?;
                io_varint_rs(io, df)?;
                io_varint_rs(io, u64::from(positions))?;
                Ok(Self::Run { io, previous: 0, bytes: 0 })
            }
        }
    }

    fn add(
        &mut self,
        batch: &mut MergeBatch,
        r: &mut CRunReader<'_>,
        buf: &mut [u8],
        positions: bool,
    ) -> Result<(), SiftError> {
        let streamed = positions && r.sc.is_none();
        let record = if !positions {
            None
        } else if streamed {
            let n = post_read_rs(r, Some(buf))?;
            Some(&buf[..n])
        } else {
            r.sc.as_deref_mut().map(|cursor| unsafe { cursor.posting_positions() }).transpose()?
        };
        match self {
            Self::Run { io, previous, bytes } => {
                let delta = r.pkey.wrapping_sub(*previous);
                io_varint_rs(io, (delta << 1) | u64::from(r.ptf > 1))?;
                if r.ptf > 1 {
                    io_put_rs(io, &[r.ptf])?;
                }
                io_varint_rs(io, u64::from(r.pdl))?;
                *previous = r.pkey;
                if let Some(data) = record {
                    io_put_rs(io, data)?;
                    *bytes += data.len() as u64;
                }
                while streamed && r.pos_left != 0 {
                    let n = post_read_rs(r, Some(buf))?;
                    io_put_rs(io, &buf[..n])?;
                    *bytes += n as u64;
                    check_interrupts_err()?;
                }
                Ok(())
            }
            Self::Segment(writer) => match record.map(<[u8]>::len) {
                Some(head) if streamed && r.pos_left != 0 => {
                    batch.flush(writer, true)?;
                    writer.add_source(r.pkey, r.ptf, r.pdl, &buf[..head], |dst| post_read_rs(r, Some(dst)))
                }
                _ => batch.push(writer, (r.pkey, r.ptf, r.pdl), record),
            },
        }
    }
}

struct PostingMerge {
    batch: Box<MergeBatch>,
    active: Vec<usize>,
    current: Vec<usize>,
}

impl PostingMerge {
    fn merge(
        &mut self,
        readers: &mut [CRunReader<'_>],
        output: &mut MergeOutput<'_, '_>,
        term: &[u8],
        df: u64,
        positions: bool,
    ) -> Result<(), SiftError> {
        let mut pos = [0u8; BLCKSZ];
        let mut next = 0;
        let act = &mut self.active;
        let cur = &mut self.current;
        sift_host::sort::sort_by_key(cur, |&i| readers[i].klo);
        let activate =
            |readers: &mut [CRunReader<'_>], act: &mut Vec<usize>, next: &mut usize| -> Result<(), SiftError> {
                while let Some(&i) = cur.get(*next) {
                    if !act.is_empty() && readers[i].klo > readers[act[0]].pkey {
                        break;
                    }
                    *next += 1;
                    let r = &mut readers[i];
                    r.pleft = r.df;
                    r.pkey = 0;
                    if post_next_rs(r)? {
                        act.push(i);
                        sift_up(act, |&a, &b| readers[a].pkey < readers[b].pkey);
                    }
                }
                Ok(())
            };
        activate(readers, act, &mut next)?;
        if act.is_empty() {
            return Ok(());
        }
        let mut target = TermOutput::begin(output, term, df, positions)?;
        while !act.is_empty() {
            let mut limit = cur.get(next).map_or(u64::MAX, |&i| readers[i].klo);
            for &child in act.iter().skip(1).take(2) {
                limit = limit.min(readers[child].pkey);
            }
            let r = &mut readers[act[0]];
            loop {
                target.add(&mut self.batch, r, &mut pos, positions)?;
                if !post_next_rs(r)? {
                    act.swap_remove(0);
                    break;
                }
                if r.pkey >= limit {
                    break;
                }
            }
            sift_down(act, 0, |&a, &b| readers[a].pkey < readers[b].pkey);
            check_interrupts_err()?;
            activate(readers, act, &mut next)?;
        }
        let pos_bytes = match target {
            TermOutput::Segment(writer) => {
                self.batch.flush(writer, positions)?;
                0
            }
            TermOutput::Run { bytes, .. } => bytes,
        };
        match output {
            MergeOutput::Segment(sw) => unsafe { crate::writer::end_term(sw)? },
            MergeOutput::Run { run, .. } => {
                crate::runs::entry::runs_run_note_term(run, term.len() as i32, df, pos_bytes)
            }
        }
        Ok(())
    }
}

impl CRunReader<'_> {
    pub(super) fn term_bytes(&self) -> &[u8] {
        &self.term[..self.len as usize]
    }
}

pub(crate) fn sift_rs_r3_runs_merge_terms(
    readers: &mut [CRunReader<'_>],
    positions: bool,
    output: &mut MergeOutput<'_, '_>,
    hi: Option<&CSiftTermCut>,
    budget: usize,
) -> Result<(), SiftError> {
    let nr = readers.len();
    let mut merge = PostingMerge {
        batch: Box::new(MergeBatch {
            n: 0,
            keys: [0; BATCH],
            tf: [0; BATCH],
            dl: [0; BATCH],
            plen: [0; BATCH],
            pos: Vec::new(),
            limit: batch_pos_limit(budget),
        }),
        active: Vec::with_capacity(nr),
        current: Vec::with_capacity(nr),
    };
    let mut heap = Vec::with_capacity(nr);
    let before =
        |rs: &[CRunReader<'_>], a: usize, b: usize| (rs[a].term_bytes(), rs[a].idx) < (rs[b].term_bytes(), rs[b].idx);
    for (i, r) in readers.iter().enumerate() {
        if r.len > 0 {
            heap.push(i);
            sift_up(&mut heap, |&a, &b| before(readers, a, b));
        }
    }
    let mut nterms = 0u32;
    while let Some(&first) = heap.first() {
        let mut buf = [0u8; SIFT_MAX_TERM_BYTES];
        let term = &mut buf[..readers[first].len as usize];
        term.copy_from_slice(readers[first].term_bytes());
        if let Some(h) = hi
            && &*term >= h.bytes()
        {
            break;
        }
        let mut haspos = positions;
        let mut df = 0u64;
        while let Some(&i) = heap.first() {
            if readers[i].term_bytes() != term {
                break;
            }
            haspos &= readers[i].thaspos;
            df = df.wrapping_add(readers[i].df);
            merge.current.push(heap.swap_remove(0));
            sift_down(&mut heap, 0, |&a, &b| before(readers, a, b));
        }
        merge.merge(readers, output, term, df, haspos)?;
        for i in merge.current.drain(..) {
            reader_next_term_rs(&mut readers[i])?;
            if readers[i].len > 0 {
                heap.push(i);
                sift_up(&mut heap, |&a, &b| before(readers, a, b));
            }
        }
        nterms = nterms.wrapping_add(1);
        unsafe {
            runs_test_merge_term(nterms, df)?;
        }
        if nterms.is_multiple_of(1024) {
            check_interrupts_err()?;
        }
    }
    Ok(())
}

pub(crate) fn sift_rs_r3_runs_merge_readers(
    readers: &mut [CRunReader<'_>],
    positions: bool,
    output: &mut MergeOutput<'_, '_>,
    budget: usize,
) -> Result<(), SiftError> {
    runs_merge_docs_rs(output, readers)?;
    for r in &mut *readers {
        reader_next_term_rs(r)?;
    }
    sift_rs_r3_runs_merge_terms(readers, positions, output, None, budget)
}
