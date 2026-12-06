//! boa-codex: what a background process (and everything it started) is doing.
//!
//! A long build or test run can be working, waiting for something that will never come,
//! or spinning. The agent cannot tell from the outside, and neither can the user. This
//! module measures the process tree (CPU and I/O) and decides, from samples taken over
//! time, whether it looks stuck. It only ever reports; nothing is stopped because of it.

use std::collections::VecDeque;
use std::time::Duration;

/// How often a running session is looked at.
pub(super) const SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

/// How long a session must show no sign of life before it is reported.
pub(super) const STALL_AFTER: Duration = Duration::from_secs(10 * 60);

/// Below this much CPU (a share of one core) a process counts as asleep.
const IDLE_CPU_SHARE: f64 = 0.01;

/// A spinning process uses at least this much of one core in every sample...
const BUSY_CPU_SHARE: f64 = 0.9;

/// ...and the share moves by less than this between samples. A build moves around.
const STEADY_CPU_SPREAD: f64 = 0.1;

/// Disk and pipe traffic over the whole window below which a process counts as doing no I/O.
const QUIET_IO_BYTES: u64 = 64 * 1024;

/// What a process tree has used so far. Sums over every process in the tree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct TreeUsage {
    pub(super) cpu_ns: u64,
    pub(super) io_bytes: u64,
    pub(super) processes: u32,
}

/// Why a session looks stuck.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Stall {
    /// No output, no I/O and no CPU.
    Asleep { quiet: Duration },
    /// No output and no I/O, with the CPU pinned at one core and not moving.
    Spinning { quiet: Duration, cpu_percent: u32 },
    /// Output keeps coming but it is the same thing every time.
    Repeating { quiet: Duration },
}

impl Stall {
    pub(super) fn describe(&self) -> String {
        match self {
            Stall::Asleep { quiet } => format!(
                "no output, no I/O and no CPU use for {}; it may be waiting for something that will not come",
                minutes(*quiet)
            ),
            Stall::Spinning { quiet, cpu_percent } => format!(
                "no output and no I/O for {}, while using a steady {cpu_percent}% of one CPU; it may be stuck in a loop",
                minutes(*quiet)
            ),
            Stall::Repeating { quiet } => format!(
                "it has printed the same thing over and over for {}; it may not be making progress",
                minutes(*quiet)
            ),
        }
    }
}

fn minutes(duration: Duration) -> String {
    let minutes = duration.as_secs() / 60;
    if minutes <= 1 {
        "a minute".to_string()
    } else {
        format!("{minutes} minutes")
    }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    at: Duration,
    output_bytes: u64,
    /// Identifies the most recent output, so repeated output can be told from new output.
    output_fingerprint: u64,
    usage: TreeUsage,
}

/// Collects samples of one session and says when it has stood still for long enough.
#[derive(Debug, Default)]
pub(super) struct StallDetector {
    samples: VecDeque<Sample>,
    reported: bool,
}

impl StallDetector {
    /// Records one sample, `at` being the time since the session started. Returns the
    /// reason when the session has just started to look stuck; once per episode.
    pub(super) fn observe(
        &mut self,
        at: Duration,
        output_bytes: u64,
        output_fingerprint: u64,
        usage: TreeUsage,
    ) -> Option<Stall> {
        self.samples.push_back(Sample {
            at,
            output_bytes,
            output_fingerprint,
            usage,
        });
        // Keep one sample from at or before the start of the window.
        while self.samples.len() > 2
            && self
                .samples
                .get(1)
                .is_some_and(|second| at.saturating_sub(second.at) >= STALL_AFTER)
        {
            self.samples.pop_front();
        }

        let stall = self.stall(at);
        if stall.is_none() {
            self.reported = false;
            return None;
        }
        if self.reported {
            return None;
        }
        self.reported = true;
        stall
    }

    fn stall(&self, now: Duration) -> Option<Stall> {
        let first = self.samples.front()?;
        let last = self.samples.back()?;
        let quiet = now.saturating_sub(first.at);
        if quiet < STALL_AFTER {
            return None;
        }

        // Something that came or went since the start of the window is progress.
        if self
            .samples
            .iter()
            .any(|sample| sample.usage.processes != first.usage.processes)
        {
            return None;
        }

        let mut shares = Vec::new();
        for (before, after) in self.samples.iter().zip(self.samples.iter().skip(1)) {
            let seconds = after.at.saturating_sub(before.at).as_secs_f64();
            if seconds <= 0.0 {
                continue;
            }
            // CPU time cannot go down within a fixed set of processes; if it did, the
            // numbers are not comparable and nothing is claimed.
            let cpu = after.usage.cpu_ns.checked_sub(before.usage.cpu_ns)?;
            shares.push(cpu as f64 / 1e9 / seconds);
        }
        if shares.is_empty() {
            return None;
        }

        let output_grew = last.output_bytes > first.output_bytes;
        let io = last.usage.io_bytes.saturating_sub(first.usage.io_bytes);
        let same_output = self
            .samples
            .iter()
            .all(|sample| sample.output_fingerprint == first.output_fingerprint);

        if output_grew {
            return (same_output && first.output_fingerprint != 0)
                .then_some(Stall::Repeating { quiet });
        }
        if io >= QUIET_IO_BYTES {
            return None;
        }

        let busiest = shares.iter().copied().fold(0.0_f64, f64::max);
        let calmest = shares.iter().copied().fold(f64::MAX, f64::min);
        if busiest < IDLE_CPU_SHARE {
            Some(Stall::Asleep { quiet })
        } else if calmest >= BUSY_CPU_SHARE && busiest - calmest <= STEADY_CPU_SPREAD {
            let average = shares.iter().sum::<f64>() / shares.len() as f64;
            Some(Stall::Spinning {
                quiet,
                cpu_percent: (average * 100.0).round() as u32,
            })
        } else {
            None
        }
    }
}

/// A cheap fingerprint of the tail of the output with digits and blanks left out, so
/// "retrying in 3s" and "retrying in 2s" are the same thing.
pub(super) fn fingerprint(tail: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut any = false;
    for byte in tail {
        if byte.is_ascii_digit() || byte.is_ascii_whitespace() {
            continue;
        }
        any = true;
        hasher.write_u8(*byte);
    }
    if any { hasher.finish() | 1 } else { 0 }
}

/// Totals for the process `root_pid` and everything below it (and everything in its
/// process group). Blocking: call it from `spawn_blocking`. `None` when the numbers cannot
/// be had, for instance because the process is already gone.
pub(super) fn sample_tree(root_pid: u32) -> Option<TreeUsage> {
    platform::sample_tree(root_pid)
}

#[cfg(target_os = "linux")]
mod platform {
    use super::TreeUsage;
    use std::collections::HashMap;

    struct Row {
        parent: u32,
        group: u32,
        cpu_ticks: u64,
    }

    pub(super) fn sample_tree(root_pid: u32) -> Option<TreeUsage> {
        let mut rows: HashMap<u32, Row> = HashMap::new();
        for entry in std::fs::read_dir("/proc").ok()?.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            if let Some(row) = read_stat(pid) {
                rows.insert(pid, row);
            }
        }
        rows.get(&root_pid)?;

        let mut members = vec![root_pid];
        let mut index = 0;
        while index < members.len() {
            let parent = members[index];
            index += 1;
            for (pid, row) in &rows {
                if !members.contains(pid) && (row.parent == parent || row.group == root_pid) {
                    members.push(*pid);
                }
            }
        }

        let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        let mut usage = TreeUsage::default();
        for pid in members {
            let Some(row) = rows.get(&pid) else { continue };
            usage.processes += 1;
            usage.cpu_ns = usage.cpu_ns.saturating_add(
                row.cpu_ticks
                    .saturating_mul(1_000_000_000 / ticks_per_second),
            );
            usage.io_bytes = usage.io_bytes.saturating_add(read_io(pid).unwrap_or(0));
        }
        Some(usage)
    }

    fn read_stat(pid: u32) -> Option<Row> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name sits in parentheses and may contain anything, spaces included.
        let rest = &text[text.rfind(')')? + 1..];
        let fields: Vec<&str> = rest.split_whitespace().collect();
        // After the name: state ppid pgrp session tty_nr tpgid flags minflt cminflt majflt
        // cmajflt utime stime ...
        Some(Row {
            parent: fields.get(1)?.parse().ok()?,
            group: fields.get(2)?.parse().ok()?,
            cpu_ticks: fields
                .get(11)?
                .parse::<u64>()
                .ok()?
                .saturating_add(fields.get(12)?.parse::<u64>().ok()?),
        })
    }

    /// Bytes read and written through system calls, pipes and terminals included.
    fn read_io(pid: u32) -> Option<u64> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
        let mut total = 0_u64;
        for line in text.lines() {
            if let Some(value) = line
                .strip_prefix("rchar: ")
                .or_else(|| line.strip_prefix("wchar: "))
            {
                total = total.saturating_add(value.trim().parse().ok()?);
            }
        }
        Some(total)
    }
}

#[cfg(target_os = "macos")]
#[allow(deprecated)] // libc points at the mach2 crate for the timebase; one call is not worth a new dependency
mod platform {
    use super::TreeUsage;
    use std::process::Command;

    pub(super) fn sample_tree(root_pid: u32) -> Option<TreeUsage> {
        let listing = Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,pgid="])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&listing.stdout);
        let mut rows = Vec::new();
        for line in text.lines() {
            let mut fields = line.split_whitespace().map(|f| f.parse::<u32>());
            if let (Some(Ok(pid)), Some(Ok(parent)), Some(Ok(group))) =
                (fields.next(), fields.next(), fields.next())
            {
                rows.push((pid, parent, group));
            }
        }
        if !rows.iter().any(|(pid, _, _)| *pid == root_pid) {
            return None;
        }

        let mut members = vec![root_pid];
        let mut index = 0;
        while index < members.len() {
            let parent = members[index];
            index += 1;
            for (pid, ppid, group) in &rows {
                if !members.contains(pid) && (*ppid == parent || *group == root_pid) {
                    members.push(*pid);
                }
            }
        }

        let mut timebase = libc::mach_timebase_info { numer: 0, denom: 0 };
        unsafe { libc::mach_timebase_info(&mut timebase) };
        let (numer, denom) = (
            u64::from(timebase.numer.max(1)),
            u64::from(timebase.denom.max(1)),
        );

        let mut usage = TreeUsage::default();
        for pid in members {
            let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
            let status = unsafe {
                libc::proc_pid_rusage(
                    pid as libc::c_int,
                    libc::RUSAGE_INFO_V2,
                    (&mut info as *mut libc::rusage_info_v2).cast(),
                )
            };
            if status != 0 {
                continue;
            }
            usage.processes += 1;
            let ticks = info.ri_user_time.saturating_add(info.ri_system_time);
            usage.cpu_ns = usage
                .cpu_ns
                .saturating_add(ticks.saturating_mul(numer) / denom);
            usage.io_bytes = usage
                .io_bytes
                .saturating_add(info.ri_diskio_bytesread)
                .saturating_add(info.ri_diskio_byteswritten);
        }
        (usage.processes > 0).then_some(usage)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use super::TreeUsage;

    pub(super) fn sample_tree(_root_pid: u32) -> Option<TreeUsage> {
        None
    }
}

#[cfg(test)]
#[path = "activity_tests.rs"]
mod tests;
