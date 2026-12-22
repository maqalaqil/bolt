//! A runner's cgroup may exclude CPU 0. Pick one CPU available to this job.
fn first(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?
        .trim()
        .split(['-', ','])
        .next()?
        .parse()
        .ok()
}

pub(super) fn allowed_cpu() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    first(&status)
        .expect("no available CPU in /proc/self/status")
        .to_string()
}

#[test]
fn uses_the_first_allowed_cpu_even_on_restricted_runners() {
    assert_eq!(first("Cpus_allowed_list:\t0"), Some(0));
    assert_eq!(first("Cpus_allowed_list:\t6,8-12"), Some(6));
    assert_eq!(
        first("Cpus_allowed:\t10\nCpus_allowed_list:\t10-11,14"),
        Some(10)
    );
    assert_eq!(first("Cpus_allowed:\tff"), None);
}
