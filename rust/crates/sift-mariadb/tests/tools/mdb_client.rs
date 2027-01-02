//! Minimal safe MariaDB Unix-socket client (protocol v10, text result sets) for test and bench tools.
use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;

const CAPS: u32 = 1 | 8 | (1 << 9) | (1 << 15) | (1 << 16) | (1 << 17); // long_pwd | db | 41 | secure | multi_stmt | multi_res
const SERVER_MORE_RESULTS_EXISTS: u16 = 0x0008;
const MAX_FRAME: usize = 0x00ff_ffff;
const UTF8MB4_GENERAL_CI: u8 = 45;

#[derive(Debug)]
pub struct QueryError {
    #[allow(dead_code)] // read by mdbq for timeout detection
    pub errno: u16,
    pub message: String,
}

impl QueryError {
    fn io(err: impl core::fmt::Display) -> Self {
        Self { errno: 0, message: err.to_string() }
    }
}

pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    buf: Vec<u8>,
}

impl Client {
    pub fn connect(sock: &str, db: &str) -> Result<Self, String> {
        let stream = UnixStream::connect(sock).map_err(|e| format!("connect {sock}: {e}"))?;
        let writer = stream.try_clone().map_err(|e| e.to_string())?;
        let mut c = Self { reader: BufReader::new(stream), writer, buf: Vec::new() };
        let seq = c.read_packet().map_err(|e| e.message)?;
        if c.buf.first() == Some(&0xff) {
            return Err(parse_err(&c.buf).message);
        }
        let mut resp = Vec::with_capacity(38 + db.len());
        resp.extend_from_slice(&CAPS.to_le_bytes());
        resp.extend_from_slice(&(MAX_FRAME as u32).to_le_bytes());
        resp.push(UTF8MB4_GENERAL_CI);
        resp.extend_from_slice(&[0u8; 23]);
        resp.extend_from_slice(b"root\0\0");
        resp.extend_from_slice(db.as_bytes());
        resp.push(0);
        c.write_packet(seq.wrapping_add(1), &resp).map_err(|e| e.message)?;
        let next_seq = c.read_packet().map_err(|e| e.message)?;
        if c.buf.first() == Some(&0xfe) {
            c.write_packet(next_seq.wrapping_add(1), &[]).map_err(|e| e.message)?;
            c.read_packet().map_err(|e| e.message)?;
        }
        match c.buf.first().copied() {
            Some(0x00) => Ok(c),
            Some(0xff) => Err(parse_err(&c.buf).message),
            other => Err(format!("unexpected auth reply: {other:?}")),
        }
    }

    pub fn query(&mut self, sql: &[u8], mut on_row: impl FnMut(&[Option<&[u8]>])) -> Result<(), QueryError> {
        let mut pkt = Vec::with_capacity(1 + sql.len());
        pkt.push(0x03);
        pkt.extend_from_slice(sql);
        self.write_packet(0, &pkt)?;
        let mut spans: Vec<Option<(usize, usize)>> = Vec::new();
        loop {
            self.read_packet()?;
            let more = match self.buf.first().copied() {
                Some(0x00) => ok_has_more(&self.buf),
                Some(0xff) => return Err(parse_err(&self.buf)),
                Some(_) => {
                    let ncols = read_lenenc(&self.buf, &mut 0).flatten().unwrap_or(0);
                    loop {
                        self.read_packet()?;
                        if self.buf.first() == Some(&0xff) {
                            return Err(parse_err(&self.buf));
                        }
                        if is_eof(&self.buf) {
                            break;
                        }
                    }
                    loop {
                        self.read_packet()?;
                        if self.buf.first() == Some(&0xff) {
                            return Err(parse_err(&self.buf));
                        }
                        if is_eof(&self.buf) {
                            break eof_has_more(&self.buf);
                        }
                        spans.clear();
                        let mut p = 0;
                        for _ in 0..ncols {
                            let span = read_lenenc(&self.buf, &mut p).flatten().map(|len| {
                                let end = p.saturating_add(len).min(self.buf.len());
                                let s = (p, end);
                                p = end;
                                s
                            });
                            spans.push(span);
                        }
                        let row: Vec<_> = spans.iter().map(|s| s.map(|(a, b)| &self.buf[a..b])).collect();
                        on_row(&row);
                    }
                }
                None => return Err(QueryError::io("empty server packet")),
            };
            if !more {
                return Ok(());
            }
        }
    }

    pub fn run_drain(&mut self, sql: &str) -> Result<(), QueryError> {
        self.query(sql.as_bytes(), |_| {})
    }

    fn read_packet(&mut self) -> Result<u8, QueryError> {
        self.buf.clear();
        let mut hdr = [0u8; 4];
        loop {
            self.reader.read_exact(&mut hdr).map_err(QueryError::io)?;
            let len = usize::from(hdr[0]) | (usize::from(hdr[1]) << 8) | (usize::from(hdr[2]) << 16);
            let start = self.buf.len();
            self.buf.resize(start + len, 0);
            self.reader.read_exact(&mut self.buf[start..]).map_err(QueryError::io)?;
            if len < MAX_FRAME {
                return Ok(hdr[3]);
            }
        }
    }

    fn write_packet(&mut self, mut seq: u8, mut payload: &[u8]) -> Result<(), QueryError> {
        loop {
            let chunk = payload.len().min(MAX_FRAME);
            let hdr = [chunk as u8, (chunk >> 8) as u8, (chunk >> 16) as u8, seq];
            self.writer.write_all(&hdr).map_err(QueryError::io)?;
            self.writer.write_all(&payload[..chunk]).map_err(QueryError::io)?;
            seq = seq.wrapping_add(1);
            payload = &payload[chunk..];
            if chunk < MAX_FRAME {
                return self.writer.flush().map_err(QueryError::io);
            }
        }
    }
}

fn is_eof(pkt: &[u8]) -> bool {
    pkt.first() == Some(&0xfe) && pkt.len() < 9
}

fn u16_at(pkt: &[u8], i: usize) -> u16 {
    pkt.get(i..i + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

fn eof_has_more(pkt: &[u8]) -> bool {
    u16_at(pkt, 3) & SERVER_MORE_RESULTS_EXISTS != 0
}

fn ok_has_more(pkt: &[u8]) -> bool {
    let mut pos = 1;
    let _ = (read_lenenc(pkt, &mut pos), read_lenenc(pkt, &mut pos));
    u16_at(pkt, pos) & SERVER_MORE_RESULTS_EXISTS != 0
}

fn read_lenenc(buf: &[u8], pos: &mut usize) -> Option<Option<usize>> {
    let first = *buf.get(*pos)?;
    *pos += 1;
    let (n, v) = match first {
        0..=0xfa => return Some(Some(usize::from(first))),
        0xfb => return Some(None),
        0xfc => (2, None),
        0xfd => (3, None),
        _ => (8, Some(())),
    };
    let b = buf.get(*pos..*pos + n)?;
    *pos += n;
    let mut raw = [0u8; 8];
    raw[..n].copy_from_slice(b);
    let num = u64::from_le_bytes(raw);
    if v.is_some() { Some(usize::try_from(num).ok()) } else { Some(Some(num as usize)) }
}

fn parse_err(pkt: &[u8]) -> QueryError {
    let msg = pkt.get(3..).unwrap_or_default();
    let msg = if msg.first() == Some(&b'#') && msg.len() >= 6 { &msg[6..] } else { msg };
    QueryError { errno: u16_at(pkt, 1), message: String::from_utf8_lossy(msg).into_owned() }
}
