//! Differential test driver for `sift_bm25::regex` (`mariadb/tests/regex_check.sh`, `regex_info.sh`).
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::process::ExitCode;

use sift_bm25::regex::{REG_ADVANCED, REG_NOSUB, Regex, RegexError};

fn to_wchars(s: &str) -> Vec<u32> {
    s.chars().map(|c| if c == '\x01' { '\n' as u32 } else { c as u32 }).collect()
}

fn compile_sift(pat: &str, flags: i32) -> Result<Regex, RegexError> {
    let opt = pat
        .strip_prefix("(?")
        .map(|rest| {
            let n = rest.bytes().take_while(|b| b"cimnpstw".contains(b)).count();
            if rest.as_bytes().get(n) == Some(&b')') { 2 + n + 1 } else { 0 }
        })
        .unwrap_or(0);
    let _ = Regex::compile(&to_wchars(pat), flags)?;
    let (head, body) = pat.split_at(opt);
    Regex::compile(&to_wchars(&format!("{head}^(?:{body})$")), flags)
}

fn matches(re: &mut Regex, word: &str) -> i32 {
    match re.exec(&to_wchars(word), 0, &mut []) {
        Ok(()) => 1,
        Err(RegexError::NoMatch) => 0,
        Err(_) => -1,
    }
}

fn do_match(flags: i32) -> ExitCode {
    let (mut prev, mut compiled) = (String::new(), None);
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Some((pat, word)) = line.split_once('\t') else { return ExitCode::from(2) };
        if prev != pat || prev.is_empty() {
            compiled = compile_sift(pat, flags).ok();
            prev.clear();
            prev.push_str(pat);
        }
        let r = compiled.as_mut().map_or(-1, |re| matches(re, word));
        let _ = writeln!(
            out,
            "{}",
            if r < 0 {
                "error"
            } else if r > 0 {
                "1"
            } else {
                "0"
            }
        );
    }
    ExitCode::SUCCESS
}

fn do_prefix(words_path: &str) -> ExitCode {
    let Ok(file) = File::open(words_path) else {
        eprintln!("cannot open {words_path}");
        return ExitCode::FAILURE;
    };
    let words: Vec<String> =
        BufReader::new(file).lines().map_while(Result::ok).map(|l| l.replace('\x01', "\n")).collect();
    let mut bad = 0usize;
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(mut re) = compile_sift(&line, REG_ADVANCED | REG_NOSUB) else {
            println!("error");
            continue;
        };
        let Some(pfx) = re.prefix() else {
            println!("none");
            continue;
        };
        let exact = pfx.exact;
        let pfx_str: String = pfx.chars.iter().filter_map(|&c| char::from_u32(c)).collect();
        println!("{}:{}", if exact { "E" } else { "P" }, pfx_str.replace('\n', "\x01"));
        for w in &words {
            let ok = if exact { w == &pfx_str } else { w.starts_with(&pfx_str) };
            if matches(&mut re, w) == 1 && !ok {
                eprintln!("prefix {pfx_str} of /{line}/ is not one of the match \"{w}\"");
                bad += 1;
            }
        }
    }
    if bad != 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["info"] => {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                match Regex::compile(&to_wchars(&line), REG_ADVANCED | REG_NOSUB) {
                    Ok(re) => println!("{}", i32::from(re.has_backref())),
                    Err(_) => println!("error"),
                }
            }
            ExitCode::SUCCESS
        }
        ["match", "nosub"] => do_match(REG_ADVANCED | REG_NOSUB),
        ["match", "sub"] => do_match(REG_ADVANCED),
        ["prefix", words] => do_prefix(words),
        _ => {
            eprintln!("usage: regex_test match nosub|sub | regex_test info | regex_test prefix WORDS");
            ExitCode::from(2)
        }
    }
}
