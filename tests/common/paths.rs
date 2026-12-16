//! What a container sees of the kernel paths that Docker hides or protects.

/// Print everything that differs from Docker, one line each, and whether the
/// program can adjust its own entries.
pub const CHECK: &str = r#"
    for p in keys kcore timer_list interrupts; do
        test -z "$(head -c1 /proc/$p 2>/dev/null)" || echo "reads $p"
    done
    test -z "$(ls /sys/firmware /proc/scsi /proc/acpi 2>/dev/null | grep -v :)" || echo lists
    for p in sys/kernel/domainname sysrq-trigger irq/default_smp_affinity; do
        (echo x >/proc/$p) 2>&1 | grep -q 'Read-only' || echo "writes $p"
    done
    (echo 500 >/proc/self/oom_score_adj) 2>/dev/null && echo adjusts itself
    (umount /proc/keys) 2>/dev/null && echo unmasks
    exit 0
"#;

/// The only line that [`CHECK`] prints in a protected container.
pub const PROTECTED: &str = "adjusts itself\n";

/// Every mount below /proc and /sys with its options. All ways to start a
/// container must give the same list.
pub const MOUNTS: &str = "awk '$5 ~ \"^/(proc|sys)\" {print $5, $6}' /proc/self/mountinfo | sort";
