//! Bounded-memory per-key spill and k-way streaming merge for `ListCubeBuilder`.
//!
//! When `ListCubeBuilder::cells` or `PfBuilder::cells` reaches `spill_cells`,
//! accumulated entries are sorted by `scope_key` and flushed sequentially to an
//! unlinked temporary file (1 FD for all runs). At `finish()`, spilled runs are
//! k-way merged one `scope_key` at a time so peak RAM stays bounded even on
//! wide multi-key day-bucketed scopes.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::hash::Hash;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_host::{Host, SiftError};

use crate::le;
use crate::list_cube::{
    SIFT_SLC_MAX_VAL, SLC_CELL_SIZE, SiftScopeListCubeCell, SiftScopeListCubeGroup,
    SiftScopeListCubeKeyEntry, SlcCellAcc, SlcCellKey, append_key_payload, encode_slc_key_cells,
    fold_slc_cell, remap_str_ids,
};
use crate::list_cube_pf::{
    SiftScopeListCubePfCell, SlcPfCellAcc, SlcPfCellKey, encode_pf_key_cells, fold_pf_cell,
};

static SPILL_SEQ: AtomicU64 = AtomicU64::new(0);
const SPILL_BUF_BYTES: usize = 64 * 1024;

fn drain_sorted_kept<K, V>(
    cells: &mut HashMap<K, V>,
    groups: &[SiftScopeListCubeGroup],
    group_of: impl Fn(&K) -> u8,
) -> Vec<(K, V)>
where
    K: Copy + Eq + Hash + Ord,
{
    let mut kept: Vec<(K, V)> = cells
        .drain()
        .filter(|(k, _)| {
            groups
                .get(usize::from(group_of(k)))
                .is_some_and(|g| g.is_complete())
        })
        .collect();
    cells.shrink_to_fit();
    sift_host::sort::sort_by_key(&mut kept[..], |a| a.0);
    kept
}

fn kway_merge_runs<K, V>(
    file: &File,
    runs: &[(u64, u64)],
    host: Option<&dyn Host>,
    mut read_key: impl FnMut(&mut SpillCursor<'_>, i64, &mut HashMap<K, V>) -> Result<(), SiftError>,
    mut encode_key: impl FnMut(&[(K, V)], &mut Vec<u8>),
) -> Result<(Vec<SiftScopeListCubeKeyEntry>, Vec<u8>), SiftError>
where
    K: Copy + Eq + Hash + Ord,
{
    let mut cursors: Vec<SpillCursor<'_>> = runs
        .iter()
        .map(|&(s, e)| SpillCursor::open(file, s, e))
        .collect::<Result<_, _>>()?;
    let mut kdir = Vec::new();
    let mut payload = Vec::new();
    let mut key_cells: HashMap<K, V> = HashMap::new();
    let mut raw = Vec::new();
    loop {
        let Some(min_sk) = cursors.iter().filter_map(|c| c.cur_key).min() else {
            break;
        };
        key_cells.clear();
        for cur in &mut cursors {
            if cur.cur_key != Some(min_sk) {
                continue;
            }
            read_key(cur, min_sk, &mut key_cells)?;
            cur.advance_key()?;
        }
        if !key_cells.is_empty() {
            let mut entries: Vec<(K, V)> = key_cells.drain().collect();
            sift_host::sort::sort_by_key(&mut entries[..], |a| a.0);
            raw.clear();
            encode_key(&entries, &mut raw);
            kdir.push(append_key_payload(
                &raw,
                min_sk,
                entries.len() as u32,
                host,
                &mut payload,
            ));
        }
    }
    Ok((kdir, payload))
}

#[derive(Debug)]
pub(crate) struct SlcSpillState {
    file: File,
    write_pos: u64,
    pub(crate) slc_runs: Vec<(u64, u64)>,
    pub(crate) pf_runs: Vec<(u64, u64)>,
}

impl SlcSpillState {
    pub(crate) fn create() -> Result<Self, SiftError> {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..64 {
            let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("sift_slc_spill_{pid}_{seq}.tmp"));
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => {
                    let _ = std::fs::remove_file(&path);
                    return Ok(Self {
                        file,
                        write_pos: 0,
                        slc_runs: Vec::new(),
                        pf_runs: Vec::new(),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => break,
            }
        }
        Err(SiftError::invariant("failed to create SLC1 spill file"))
    }

    fn write_bytes(&mut self, buf: &mut Vec<u8>, data: &[u8]) -> Result<(), SiftError> {
        if buf.len() + data.len() > SPILL_BUF_BYTES && !buf.is_empty() {
            self.flush_buf(buf)?;
        }
        if data.len() >= SPILL_BUF_BYTES {
            self.file
                .write_all(data)
                .map_err(|_| SiftError::invariant("SLC1 spill write failed"))?;
            self.write_pos += data.len() as u64;
        } else {
            buf.extend_from_slice(data);
        }
        Ok(())
    }

    fn flush_buf(&mut self, buf: &mut Vec<u8>) -> Result<(), SiftError> {
        if !buf.is_empty() {
            self.file
                .write_all(buf)
                .map_err(|_| SiftError::invariant("SLC1 spill write failed"))?;
            self.write_pos += buf.len() as u64;
            buf.clear();
        }
        Ok(())
    }

    fn write_grouped_run<K, V>(
        &mut self,
        kept: &[(K, V)],
        key_of: impl Fn(&K) -> i64,
        with_byte_len: bool,
        mut encode: impl FnMut(&[(K, V)], &mut Vec<u8>),
    ) -> Result<(u64, u64), SiftError> {
        let start = self.write_pos;
        let mut wbuf = Vec::with_capacity(SPILL_BUF_BYTES);
        let mut raw = Vec::new();
        let mut i = 0usize;
        while i < kept.len() {
            let sk = key_of(&kept[i].0);
            let mut j = i;
            while j < kept.len() && key_of(&kept[j].0) == sk {
                j += 1;
            }
            raw.clear();
            encode(&kept[i..j], &mut raw);
            self.write_bytes(&mut wbuf, &sk.to_le_bytes())?;
            self.write_bytes(&mut wbuf, &((j - i) as u32).to_le_bytes())?;
            if with_byte_len {
                self.write_bytes(&mut wbuf, &(raw.len() as u32).to_le_bytes())?;
            }
            self.write_bytes(&mut wbuf, &raw)?;
            i = j;
        }
        self.flush_buf(&mut wbuf)?;
        Ok((start, self.write_pos))
    }

    pub(crate) fn write_slc_run(
        &mut self,
        cells: &mut HashMap<SlcCellKey, SlcCellAcc>,
        groups: &[SiftScopeListCubeGroup],
    ) -> Result<(), SiftError> {
        let kept = drain_sorted_kept(cells, groups, |k| k.group_idx);
        if kept.is_empty() {
            return Ok(());
        }
        let span = self.write_grouped_run(&kept, |k| k.scope_key, false, encode_slc_key_cells)?;
        self.slc_runs.push(span);
        Ok(())
    }

    pub(crate) fn write_pf_run(
        &mut self,
        cells: &mut HashMap<SlcPfCellKey, SlcPfCellAcc>,
        groups: &[SiftScopeListCubeGroup],
    ) -> Result<(), SiftError> {
        let kept = drain_sorted_kept(cells, groups, |k| k.group_idx);
        if kept.is_empty() {
            return Ok(());
        }
        let span = self.write_grouped_run(&kept, |k| k.scope_key, true, encode_pf_key_cells)?;
        self.pf_runs.push(span);
        Ok(())
    }

    pub(crate) fn merge_slc_runs(
        &self,
        groups: &[SiftScopeListCubeGroup],
        group_smap: &[Vec<i32>],
        host: Option<&dyn Host>,
    ) -> Result<(Vec<SiftScopeListCubeKeyEntry>, Vec<u8>), SiftError> {
        let mut cbuf = [0u8; SLC_CELL_SIZE];
        kway_merge_runs(
            &self.file,
            &self.slc_runs,
            host,
            |cur, min_sk, key_cells| {
                let nc = cur.read_u32()?;
                for _ in 0..nc {
                    cur.read_exact(&mut cbuf)?;
                    let cell = SiftScopeListCubeCell::decode(&cbuf)?;
                    let gi = usize::from(cell.group_idx);
                    if gi >= groups.len() || !groups[gi].is_complete() {
                        continue;
                    }
                    let Some(mapped) = remap_str_ids(&cell.str_id, &group_smap[gi]) else {
                        continue;
                    };
                    let key = SlcCellKey {
                        scope_key: min_sk,
                        group_idx: cell.group_idx,
                        month: cell.month,
                        str_id: mapped,
                    };
                    let nval = usize::from(groups[gi].nval).min(SIFT_SLC_MAX_VAL);
                    fold_slc_cell(key_cells.entry(key).or_default(), nval, &cell);
                }
                Ok(())
            },
            encode_slc_key_cells,
        )
    }

    pub(crate) fn merge_pf_runs(
        &self,
        groups: &[SiftScopeListCubeGroup],
        group_smap: &[Vec<i32>],
        host: Option<&dyn Host>,
    ) -> Result<(Vec<SiftScopeListCubeKeyEntry>, Vec<u8>), SiftError> {
        let mut blob = Vec::new();
        kway_merge_runs(
            &self.file,
            &self.pf_runs,
            host,
            |cur, min_sk, key_cells| {
                let nc = cur.read_u32()?;
                let blen = cur.read_u32()? as usize;
                blob.resize(blen, 0);
                cur.read_exact(&mut blob)?;
                if blob.len() < 4 {
                    return Err(SiftError::corrupt_data("truncated SLPF spill blob"));
                }
                let nmembers = le::u32_at(&blob, 0) as usize;
                let mut off = 4usize;
                let mem_end = off + nmembers * 8;
                if mem_end > blob.len() {
                    return Err(SiftError::corrupt_data("truncated SLPF spill members"));
                }
                let members: Vec<i64> = (0..nmembers)
                    .map(|idx| le::i64_at(&blob, off + idx * 8))
                    .collect();
                off = mem_end;
                for _ in 0..nc {
                    let cell = SiftScopeListCubePfCell::decode(&blob, &mut off)?;
                    let gi = usize::from(cell.group_idx);
                    if gi >= groups.len() || !groups[gi].is_complete() {
                        continue;
                    }
                    let Some(mapped) = remap_str_ids(&cell.str_id, &group_smap[gi]) else {
                        continue;
                    };
                    let key = SlcPfCellKey {
                        scope_key: min_sk,
                        group_idx: cell.group_idx,
                        str_mask: cell.str_mask,
                        day: cell.day,
                        str_id: mapped,
                    };
                    let nval = usize::from(groups[gi].nval).min(SIFT_SLC_MAX_VAL);
                    fold_pf_cell(key_cells.entry(key).or_default(), nval, &members, &cell);
                }
                Ok(())
            },
            encode_pf_key_cells,
        )
    }
}

struct SpillCursor<'a> {
    file: &'a File,
    pos: u64,
    end: u64,
    buf: Vec<u8>,
    bpos: usize,
    blen: usize,
    cur_key: Option<i64>,
}

impl<'a> SpillCursor<'a> {
    fn open(file: &'a File, start: u64, end: u64) -> Result<Self, SiftError> {
        let mut c = Self {
            file,
            pos: start,
            end,
            buf: vec![0u8; SPILL_BUF_BYTES],
            bpos: 0,
            blen: 0,
            cur_key: None,
        };
        c.advance_key()?;
        Ok(c)
    }

    fn remaining(&self) -> u64 {
        (self.end - self.pos) + (self.blen - self.bpos) as u64
    }

    fn advance_key(&mut self) -> Result<(), SiftError> {
        if self.remaining() == 0 {
            self.cur_key = None;
            return Ok(());
        }
        let mut kbuf = [0u8; 8];
        self.read_exact(&mut kbuf)?;
        self.cur_key = Some(i64::from_le_bytes(kbuf));
        Ok(())
    }

    fn read_u32(&mut self) -> Result<u32, SiftError> {
        let mut b = [0u8; 4];
        self.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_exact(&mut self, mut dst: &mut [u8]) -> Result<(), SiftError> {
        while !dst.is_empty() {
            if self.bpos < self.blen {
                let take = dst.len().min(self.blen - self.bpos);
                dst[..take].copy_from_slice(&self.buf[self.bpos..self.bpos + take]);
                self.bpos += take;
                dst = &mut dst[take..];
                continue;
            }
            let avail = (self.end - self.pos) as usize;
            if avail == 0 {
                return Err(SiftError::corrupt_data("unexpected EOF in SLC1 spill run"));
            }
            let to_read = avail.min(self.buf.len());
            let n = self
                .file
                .read_at(&mut self.buf[..to_read], self.pos)
                .map_err(|_| SiftError::invariant("SLC1 spill read failed"))?;
            if n == 0 {
                return Err(SiftError::corrupt_data("unexpected EOF in SLC1 spill run"));
            }
            self.pos += n as u64;
            self.bpos = 0;
            self.blen = n;
        }
        Ok(())
    }
}
