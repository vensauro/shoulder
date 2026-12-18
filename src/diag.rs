//! Diagnostic log: a line a second from each stage of the stream (capture,
//! network, decoder, window) and a line for every frame lost, with why.
//!
//! The app writes one file per run in `<data dir>/logs` (the last few are
//! kept). Without a file (`shoulder serve`) lines go to stderr, so a server's
//! show up in `docker logs` or the journal. Times are UTC, so the logs of a
//! host and a viewer on different PCs line up.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Log files kept, this run's included.
const KEEP: usize = 10;

static LOG: Mutex<Option<(PathBuf, BufWriter<File>)>> = Mutex::new(None);

pub fn dir() -> PathBuf {
    crate::tls::data_dir().join("logs")
}

/// Starts this run's log file, `what` saying what it is (e.g. "app", "host").
pub fn start(what: &str) {
    let dir = dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    // Names start with the date, so sorting them sorts by age.
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut old: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "log"))
            .collect();
        old.sort();
        let extra = (old.len() + 1).saturating_sub(KEEP);
        for p in &old[..extra] {
            let _ = std::fs::remove_file(p);
        }
    }
    let (date, time) = now_utc();
    let hms = time[..8].replace(':', "-");
    let path = dir.join(format!("{date}_{hms}_{what}_{}.log", std::process::id()));
    let Ok(f) = File::create(&path) else { return };
    *LOG.lock().unwrap() = Some((path, BufWriter::new(f)));
    write(
        "run",
        format_args!(
            "shoulder {} ({}, {}), {date}, times in UTC",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );
}

/// This run's log file, if there is one.
#[cfg_attr(not(windows), allow(dead_code))] // shown selected in Explorer
pub fn path() -> Option<PathBuf> {
    LOG.lock().unwrap().as_ref().map(|(p, _)| p.clone())
}

pub fn write(tag: &str, msg: std::fmt::Arguments) {
    let line = format!("{} [{tag}] {msg}\n", now_utc().1);
    match &mut *LOG.lock().unwrap() {
        Some((_, f)) => {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
        None => eprint!("{line}"),
    }
}

/// `diag!("tag", "format {}", args)`: one line in the diagnostic log.
#[macro_export]
macro_rules! diag {
    ($tag:expr, $($arg:tt)*) => {
        $crate::diag::write(&$tag, format_args!($($arg)*))
    };
}

/// ("2026-12-18", "13:50:02.123") now, in UTC.
fn now_utc() -> (String, String) {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let (days, secs) = ((d.as_secs() / 86400) as i64, d.as_secs() % 86400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        format!("{year:04}-{month:02}-{day:02}"),
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            secs / 3600,
            secs / 60 % 60,
            secs % 60,
            d.subsec_millis()
        ),
    )
}

/// A QUIC connection's sending side since the last call: round trip,
/// congestion window, packets sent and lost.
#[derive(Default)]
pub struct Net(Option<quinn::ConnectionStats>);

impl Net {
    pub fn line(&mut self, conn: &quinn::Connection) -> String {
        let s = conn.stats();
        let p = s.path;
        let (sent0, lost0, ev0) = self
            .0
            .map(|o| (o.path.sent_packets, o.path.lost_packets, o.path.congestion_events))
            .unwrap_or_default();
        self.0 = Some(s);
        let (sent, lost) = (p.sent_packets - sent0, p.lost_packets - lost0);
        format!(
            "rtt {} ms (min {}), window {} KB, sent {sent} packets, lost {lost} ({:.1}%), {} congestion events, mtu {}",
            p.rtt.as_millis(),
            p.min_rtt.as_millis(),
            p.cwnd / 1024,
            if sent > 0 { lost as f64 * 100.0 / sent as f64 } else { 0.0 },
            p.congestion_events - ev0,
            p.current_mtu,
        )
    }
}

/// Durations seen during the current second: how many, the average, the worst.
#[derive(Default)]
pub struct Timer(Mutex<(u32, Duration, Duration)>);

impl Timer {
    pub fn add(&self, d: Duration) {
        let mut g = self.0.lock().unwrap();
        g.0 += 1;
        g.1 += d;
        g.2 = g.2.max(d);
    }

    /// What was seen since the last call, and starts over.
    pub fn take(&self) -> Span {
        let (n, sum, max) = std::mem::take(&mut *self.0.lock().unwrap());
        Span { n, avg: if n > 0 { sum / n } else { Duration::ZERO }, max }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Span {
    pub n: u32,
    pub avg: Duration,
    pub max: Duration,
}

/// "avg/max" in milliseconds, e.g. "16/41", or "-" when nothing was seen.
impl std::fmt::Display for Span {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        if self.n == 0 {
            return f.write_str("-");
        }
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        if self.max < Duration::from_millis(10) {
            write!(f, "{:.1}/{:.1}", ms(self.avg), ms(self.max))
        } else {
            write!(f, "{:.0}/{:.0}", ms(self.avg), ms(self.max))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_and_dates() {
        let t = Timer::default();
        assert_eq!(t.take().to_string(), "-");
        t.add(Duration::from_millis(10));
        t.add(Duration::from_millis(30));
        assert_eq!(t.take().to_string(), "20/30");
        t.add(Duration::from_micros(1500));
        assert_eq!(t.take().to_string(), "1.5/1.5");
        let (date, time) = now_utc();
        assert_eq!(date.len(), 10);
        assert!(date.starts_with("20"), "{date}");
        assert_eq!(time.len(), 12);
    }
}
