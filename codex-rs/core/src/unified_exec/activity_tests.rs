use super::*;
use pretty_assertions::assert_eq;

fn usage(cpu_seconds: f64, io_bytes: u64, processes: u32) -> TreeUsage {
    TreeUsage {
        cpu_ns: (cpu_seconds * 1e9) as u64,
        io_bytes,
        processes,
    }
}

/// Feeds one sample every `SAMPLE_INTERVAL` for `minutes`, `cpu_share` of a core each time.
fn feed(
    detector: &mut StallDetector,
    minutes: u64,
    cpu_share: impl Fn(u64) -> f64,
    output_bytes: impl Fn(u64) -> u64,
    fingerprint: impl Fn(u64) -> u64,
    io_per_sample: u64,
) -> Vec<Stall> {
    let steps = minutes * 60 / SAMPLE_INTERVAL.as_secs();
    let mut cpu = 0.0;
    let mut reported = Vec::new();
    for step in 0..=steps {
        if step > 0 {
            cpu += cpu_share(step) * SAMPLE_INTERVAL.as_secs_f64();
        }
        let at = SAMPLE_INTERVAL * step as u32;
        if let Some(stall) = detector.observe(
            at,
            output_bytes(step),
            fingerprint(step),
            usage(cpu, io_per_sample * step, 3),
        ) {
            reported.push(stall);
        }
    }
    reported
}

#[test]
fn a_sleeping_process_is_reported_once_after_the_window() {
    let mut detector = StallDetector::default();
    let reported = feed(&mut detector, 12, |_| 0.0, |_| 100, |_| 7, 0);
    assert_eq!(reported.len(), 1);
    assert!(matches!(reported[0], Stall::Asleep { .. }));
}

#[test]
fn nothing_is_reported_before_the_window_has_passed() {
    let mut detector = StallDetector::default();
    let reported = feed(&mut detector, 8, |_| 0.0, |_| 100, |_| 7, 0);
    assert_eq!(reported, vec![]);
}

#[test]
fn a_steady_pinned_cpu_without_output_or_io_is_a_spin() {
    let mut detector = StallDetector::default();
    let reported = feed(&mut detector, 12, |_| 1.0, |_| 100, |_| 7, 0);
    assert_eq!(reported.len(), 1);
    assert!(matches!(
        reported[0],
        Stall::Spinning {
            cpu_percent: 100,
            ..
        }
    ));
}

#[test]
fn a_cpu_that_moves_up_and_down_is_work() {
    let mut detector = StallDetector::default();
    let reported = feed(
        &mut detector,
        12,
        |step| if step % 2 == 0 { 0.95 } else { 0.4 },
        |_| 100,
        |_| 7,
        0,
    );
    assert_eq!(reported, vec![]);
}

#[test]
fn disk_traffic_is_a_sign_of_life() {
    let mut detector = StallDetector::default();
    let reported = feed(&mut detector, 12, |_| 1.0, |_| 100, |_| 7, 64 * 1024);
    assert_eq!(reported, vec![]);
}

#[test]
fn new_output_is_a_sign_of_life() {
    let mut detector = StallDetector::default();
    let reported = feed(
        &mut detector,
        12,
        |_| 0.0,
        |step| 100 * step,
        |step| step + 1,
        0,
    );
    assert_eq!(reported, vec![]);
}

#[test]
fn the_same_output_over_and_over_is_reported() {
    let mut detector = StallDetector::default();
    let reported = feed(&mut detector, 12, |_| 0.5, |step| 100 * step, |_| 42, 0);
    assert_eq!(reported.len(), 1);
    assert!(matches!(reported[0], Stall::Repeating { .. }));
}

#[test]
fn a_child_coming_or_going_is_progress() {
    let mut detector = StallDetector::default();
    let mut reported = Vec::new();
    for step in 0..=24_u32 {
        let processes = if step == 20 { 2 } else { 3 };
        if let Some(stall) =
            detector.observe(SAMPLE_INTERVAL * step, 100, 7, usage(0.0, 0, processes))
        {
            reported.push(stall);
        }
    }
    assert_eq!(reported, vec![]);
}

#[test]
fn a_stall_is_reported_again_after_the_process_wakes_up_and_stops_again() {
    let mut detector = StallDetector::default();
    let first = feed(&mut detector, 12, |_| 0.0, |_| 100, |_| 7, 0);
    assert_eq!(first.len(), 1);

    // It does a lot of work for a while: the episode is over.
    let mut at = SAMPLE_INTERVAL * 30;
    let mut cpu = 10.0;
    for _ in 0..4 {
        at += SAMPLE_INTERVAL;
        cpu += 15.0;
        assert_eq!(detector.observe(at, 100, 7, usage(cpu, 1_000_000, 3)), None);
    }
    // And then stops for good.
    let mut again = Vec::new();
    for _ in 0..30 {
        at += SAMPLE_INTERVAL;
        if let Some(stall) = detector.observe(at, 100, 7, usage(cpu, 1_000_000, 3)) {
            again.push(stall);
        }
    }
    assert_eq!(again.len(), 1);
}

#[test]
fn digits_and_blanks_do_not_change_the_fingerprint() {
    assert_eq!(
        fingerprint(b"retrying in 3s\n"),
        fingerprint(b"retrying in 12s\n")
    );
    assert!(fingerprint(b"retrying in 3s\n") != fingerprint(b"giving up\n"));
    assert_eq!(fingerprint(b"  12 34\n"), 0);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn this_process_can_be_measured() {
    let usage = sample_tree(std::process::id()).expect("sample the test process");
    assert!(usage.processes >= 1);
    assert!(usage.cpu_ns > 0);
}
