//! SMT backend (z3 subprocess, SMT-LIB 2): consistency of hole conditions and witness values.

use anyhow::{Result};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Instant;
use crate::contract::Code;

/// Per-check limit when the query has no time budget.
const DEFAULT_CHECK_MS: u64 = 10_000;

pub fn z3_bin() -> String {
    std::env::var("DAIGO_Z3").unwrap_or_else(|_| "z3".into())
}

pub fn z3_version() -> Option<String> {
    let out = Command::new(z3_bin()).arg("--version").output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.split_whitespace().nth(2).map(|v| format!("z3-{v}"))
}

pub struct Z3 {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pub checks: u64,
    deadline: Option<Instant>,
}

impl Z3 {
    /// Each check is limited to the time left (z3 `-t`); past the deadline z3 exits on its own (`-T`).
    pub fn start(deadline: Option<Instant>) -> Result<Z3> {
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()).as_millis() as u64);
        if left == Some(0) {
            bail_code!(Code::SolverError, "時間の上限に達しました");
        }
        let mut cmd = Command::new(z3_bin());
        cmd.args(["-in", "-smt2"]).arg(format!("-t:{}", left.unwrap_or(DEFAULT_CHECK_MS).max(1)));
        if let Some(l) = left {
            cmd.arg(format!("-T:{}", l / 1000 + 1));
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| err_code!(Code::SolverError, "z3 を起動できません（{}）: {e}", z3_bin()))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut z = Z3 { child, stdin, stdout, checks: 0, deadline };
        z.send("(set-option :produce-models true)")?;
        Ok(z)
    }

    pub fn send(&mut self, s: &str) -> Result<()> {
        self.stdin.write_all(s.as_bytes())?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        Ok(())
    }

    fn read_sexp(&mut self) -> Result<String> {
        let mut acc = String::new();
        let mut depth: i64 = 0;
        loop {
            let mut line = String::new();
            if self.stdout.read_line(&mut line)? == 0 {
                bail_code!(Code::SolverError, "z3 が途中で終了しました");
            }
            for ch in line.chars() {
                match ch {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
            }
            acc.push_str(&line);
            if depth <= 0 && !acc.trim().is_empty() {
                break;
            }
        }
        let t = acc.trim().to_string();
        if t.starts_with("(error") {
            bail_code!(Code::SolverError, "z3: {t}");
        }
        Ok(t)
    }

    pub fn expired(&self) -> bool {
        self.deadline.map_or(false, |d| Instant::now() >= d)
    }

    pub fn check(&mut self) -> Result<bool> {
        if self.expired() {
            bail_code!(Code::SolverError, "時間の上限に達しました");
        }
        self.checks += 1;
        self.send("(check-sat)")?;
        let r = self.read_sexp()?;
        match r.as_str() {
            "sat" => Ok(true),
            "unsat" => Ok(false),
            "unknown" | "timeout" => bail_code!(Code::SolverError, "z3 が制限時間内に判定できませんでした"),
            other => bail_code!(Code::SolverError, "z3 が判定できませんでした: {other}"),
        }
    }

    pub fn push(&mut self) -> Result<()> {
        self.send("(push 1)")
    }

    pub fn pop(&mut self) -> Result<()> {
        self.send("(pop 1)")
    }

    /// Values of the named constants in the current model, as SMT-LIB text.
    pub fn values(&mut self, names: &[String]) -> Result<Vec<String>> {
        if names.is_empty() {
            return Ok(vec![]);
        }
        self.send(&format!("(get-value ({}))", names.join(" ")))?;
        let r = self.read_sexp()?;
        // ((h0 5) (h1 (- 3)) (h2 true))
        let inner = r.trim().strip_prefix('(').and_then(|x| x.strip_suffix(')')).ok_or_else(|| err_code!(Code::SolverError, "z3 の値が読めません: {r}"))?;
        let mut out = vec![];
        let chars: Vec<char> = inner.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != '(' {
                i += 1;
                continue;
            }
            let mut depth = 0;
            let start = i;
            while i < chars.len() {
                if chars[i] == '(' {
                    depth += 1;
                } else if chars[i] == ')' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                i += 1;
            }
            let pair: String = chars[start + 1..i].iter().collect();
            let pair = pair.trim();
            let val = pair.split_once(char::is_whitespace).map(|x| x.1.trim().to_string()).unwrap_or_default();
            out.push(val);
            i += 1;
        }
        if out.len() != names.len() {
            bail_code!(Code::SolverError, "z3 の値の数が合いません: {r}");
        }
        Ok(out)
    }
}

impl Drop for Z3 {
    fn drop(&mut self) {
        if self.send("(exit)").is_err() || self.expired() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// `5`, `(- 3)`, `true`
pub fn parse_int(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Some(inner) = s.strip_prefix("(-").and_then(|x| x.strip_suffix(')')) {
        return inner.trim().parse::<i64>().ok().map(|x| -x);
    }
    s.parse().ok()
}

pub fn int_lit(i: i64) -> String {
    if i < 0 {
        format!("(- {})", -(i as i128))
    } else {
        i.to_string()
    }
}
