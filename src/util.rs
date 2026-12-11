use anyhow::{anyhow, Result};
use crate::contract::Code;
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Days since 1970-01-01 for a civil date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn parse_date(s: &str) -> Result<i32> {
    let p: Vec<&str> = s.split('-').collect();
    if p.len() != 3 || p[0].len() != 4 || p[1].len() != 2 || p[2].len() != 2 {
        return Err(err_code!(Code::InvalidInput, "dates must be YYYY-MM-DD: {s}" / "日付は YYYY-MM-DD で書いてください: {s}"));
    }
    let y: i64 = p[0].parse().map_err(|_| err_code!(Code::InvalidInput, "cannot read the date: {s}" / "日付が読めません: {s}"))?;
    let m: i64 = p[1].parse().map_err(|_| err_code!(Code::InvalidInput, "cannot read the date: {s}" / "日付が読めません: {s}"))?;
    let d: i64 = p[2].parse().map_err(|_| err_code!(Code::InvalidInput, "cannot read the date: {s}" / "日付が読めません: {s}"))?;
    if !(1..=12).contains(&m) || d < 1 || d > 31 {
        return Err(err_code!(Code::InvalidInput, "no such date: {s}" / "存在しない日付です: {s}"));
    }
    let days = days_from_civil(y, m, d);
    if civil_from_days(days) != (y, m, d) {
        return Err(err_code!(Code::InvalidInput, "no such date: {s}" / "存在しない日付です: {s}"));
    }
    Ok(days as i32)
}

pub fn format_date(days: i32) -> String {
    let (y, m, d) = civil_from_days(days as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn now_rfc3339() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn today() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

/// Normalizes a transaction time to `YYYY-MM-DDTHH:MM:SSZ` (UTC). A bare date means its start.
pub fn normalize_time(s: &str) -> Result<String> {
    if s.len() == 10 {
        parse_date(s)?;
        return Ok(format!("{s}T00:00:00Z"));
    }
    let t = chrono::DateTime::parse_from_rfc3339(s).map_err(|_| err_code!(Code::InvalidInput, "times must be RFC 3339: {s}" / "時刻は RFC 3339 で書いてください: {s}"))?;
    Ok(t.with_timezone(&chrono::Utc).format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

/// Hash of the canonical JSON form (serde field order, BTreeMap key order).
pub fn hash_json<T: Serialize>(v: &T) -> String {
    let bytes = serde_json::to_vec(v).expect("serializable");
    format!("sha256:{}", sha256_hex(&bytes))
}

pub fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            _ => o.push(c),
        }
    }
    o.push('"');
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates_round_trip() {
        for s in ["1970-01-01", "2000-02-29", "2026-04-01", "1999-12-31"] {
            assert_eq!(format_date(parse_date(s).unwrap()), s);
        }
        assert!(parse_date("2026-02-30").is_err());
    }
}

pub struct Limited {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs a command with input, a wall-clock limit and an output cap.
/// On timeout the whole process group is killed and None is returned.
pub fn run_limited(mut cmd: std::process::Command, input: &[u8], timeout: Option<std::time::Duration>, max_out: usize) -> Result<Option<Limited>> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let reader = |r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut buf = vec![];
            let _ = r.take(max_out as u64 + 1).read_to_end(&mut buf);
            buf
        })
    };
    let out_t = reader(Box::new(child.stdout.take().unwrap()));
    let err_t = reader(Box::new(child.stderr.take().unwrap()));
    let deadline = timeout.map(|t| Instant::now() + t);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if deadline.map_or(false, |d| Instant::now() >= d) {
            kill_tree(&mut child);
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    if stdout.len() > max_out {
        return Err(anyhow!("出力が上限 {max_out} バイトを超えました"));
    }
    Ok(Some(Limited { status, stdout, stderr }))
}

pub fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill").arg("-KILL").arg(format!("-{}", child.id())).status();
    }
    let _ = child.kill();
    let _ = child.wait();
}
