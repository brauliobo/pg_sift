//! One-connection statement runner for the MariaDB tests and benchmarks.
#![forbid(unsafe_code)]

#[path = "mdb_client.rs"]
mod mdb_client;

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::process::ExitCode;
use std::time::Instant;

use mdb_client::Client;

const STATEMENT_TIMEOUT: u16 = 1969;
const ABORTED_BY_USER: u16 = 188;

fn fmt_median(name: &str, values: &mut [f64]) -> String {
    values.sort_by(f64::total_cmp);
    match values.get(values.len() / 2) {
        Some(v) => format!(" {name} {v:.1}"),
        None => format!(" {name} -"),
    }
}

fn read_statements(path: &str) -> Result<Vec<Vec<u8>>, String> {
    let mut r = BufReader::new(File::open(path).map_err(|e| format!("{path}: {e}"))?);
    let (mut stmts, mut line) = (Vec::new(), Vec::new());
    while r.read_until(b'\n', &mut line).map_err(|e| format!("{path}: {e}"))? > 0 {
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if !line.is_empty() {
            stmts.push(core::mem::take(&mut line));
        }
    }
    Ok(stmts)
}

fn run_print(client: &mut Client, stmts: &[Vec<u8>]) {
    let mut out = BufWriter::new(std::io::stdout().lock());
    for sql in stmts {
        let res = client.query(sql, |row| {
            for (i, col) in row.iter().enumerate() {
                if i > 0 {
                    let _ = out.write_all(b"\t");
                }
                let _ = out.write_all(col.unwrap_or(b"NULL"));
            }
            let _ = out.write_all(b"\n");
        });
        if let Err(err) = res {
            let _ = writeln!(out, "error\t{}", err.message);
        }
    }
    let _ = out.flush();
}

fn run_timed(client: &mut Client, stmts: &[Vec<u8>], reps: usize, limit_us: f64) -> Result<(), String> {
    let (mut done, mut bound) = (Vec::with_capacity(stmts.len()), Vec::with_capacity(stmts.len()));
    for pass in 1..=reps {
        done.clear();
        bound.clear();
        let wall = Instant::now();
        for sql in stmts {
            let t0 = Instant::now();
            match client.query(sql, |_| {}) {
                Ok(()) => {
                    let us = t0.elapsed().as_secs_f64() * 1e6;
                    bound.push(us);
                    done.push(us);
                }
                Err(e) if matches!(e.errno, STATEMENT_TIMEOUT | ABORTED_BY_USER) => bound.push(limit_us),
                Err(e) => {
                    return Err(format!(
                        "error: {}\n  {}",
                        e.message,
                        String::from_utf8_lossy(&sql[..sql.len().min(200)])
                    ));
                }
            }
        }
        let wall_us = wall.elapsed().as_secs_f64() * 1e6;
        let qps = if wall_us > 0.0 { stmts.len() as f64 * 1e6 / wall_us } else { 0.0 };
        println!(
            "pass {pass} statements {} completed {} timeout {}{}{} qps {qps:.1}",
            stmts.len(),
            done.len(),
            stmts.len() - done.len(),
            fmt_median("median_us", &mut done),
            fmt_median("median_lb_us", &mut bound),
        );
    }
    Ok(())
}

fn run() -> Result<ExitCode, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [sock, db, mode, file, rest @ ..] = args.as_slice() else {
        eprintln!(
            "usage: mdbq SOCKET DB print|time FILE [REPS]   (time: QUERY_TIMEOUT seconds per statement, default 10)"
        );
        return Ok(ExitCode::from(2));
    };
    let print = mode == "print";
    let reps = rest.first().and_then(|s| s.parse().ok()).unwrap_or(2);
    let timeout: f64 = std::env::var("QUERY_TIMEOUT").ok().and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let mut client = Client::connect(sock, db).map_err(|e| format!("connect: {e}"))?;
    if !print {
        let stmt = format!("SET max_statement_time = {timeout:.6}");
        client.run_drain(&stmt).map_err(|e| format!("{stmt}: {}", e.message))?;
    }
    let stmts = read_statements(file)?;
    if print {
        run_print(&mut client, &stmts);
    } else {
        run_timed(&mut client, &stmts, reps, timeout * 1e6)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
