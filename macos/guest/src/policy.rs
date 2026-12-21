//! The only engine commands the desktop may send to the guest.

pub fn valid(value: &str, image: bool) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b) || (image && b == b':'))
}

fn restart(value: &str) -> bool {
    matches!(value, "no" | "always" | "unless-stopped" | "on-failure")
        || value
            .strip_prefix("on-failure:")
            .is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n > 0))
}

// Accept typed options only. In particular, never expose bind mounts, outbound
// networking, arbitrary entrypoints or privilege escalation through the VM.
fn detached(mut args: &[&str]) -> bool {
    if let ["--read-only", rest @ ..] = args {
        args = rest;
    }
    loop {
        match args {
            [tag] => return valid(tag, true),
            ["--entrypoint", "/bin/sh", tag, "-ec", script] => {
                return valid(tag, true) && !script.is_empty() && script.len() <= 16_384
            }
            [flag, value, rest @ ..] if !value.is_empty() => {
                let allowed = match *flag {
                    "--restart" => restart(value),
                    "--volume" => value.split_once(':').is_some_and(|(name, target)| {
                        valid(name, false) && target.starts_with('/')
                    }),
                    "--env" => value.contains('='),
                    "--workdir" => value.starts_with('/'),
                    "--hostname" | "--user" | "--scratch-mb" | "--health-cmd"
                    | "--health-interval" | "--health-retries" => true,
                    "--security-opt" => *value == "no-new-privileges",
                    _ => false,
                };
                if !allowed {
                    return false;
                }
                args = rest;
            }
            _ => return false,
        }
    }
}

pub fn permitted(args: &[&str]) -> bool {
    match args {
        ["--version"] | ["images"] | ["ps"] | ["ps", "--json"] => true,
        ["image", "inspect", tag] => valid(tag, true),
        ["logs" | "stop", "--id", id, name] => {
            valid(name, false) && id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
        }
        ["update", "--id", id, "--restart", policy, name] => {
            valid(name, false)
                && id.len() == 32
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && restart(policy)
        }
        ["run", "-d", "--name", name, "--network", "none" | "loopback", rest @ ..]
        | ["run", "-d", "--name", name, "--pull", "never", "--network", "none", rest @ ..] => {
            valid(name, false) && detached(rest)
        }
        ["run", rest @ ..] => {
            let tail = match rest {
                // Code Mode requires a local image. Forward the original arguments
                // to the engine so it enforces --pull never even on a cache miss.
                ["--rm", "--pull", "never", tail @ ..] | ["--rm", tail @ ..] => tail,
                _ => return false,
            };
            match tail {
                ["--network", "none", "--read-only", "--entrypoint", "/bin/sh", tag, "-ec", script]
                | ["--network", "none", "--entrypoint", "/bin/sh", tag, "-ec", script] => {
                    valid(tag, true) && !script.is_empty() && script.len() <= 16_384
                }
                _ => false,
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mcp_jobs_and_services_only_accept_the_offline_pull_policy() {
        for prefix in [&["run", "--rm"][..], &["run", "-d", "--name", "svc"]] {
            let check = |options: &[&str]| {
                permitted(
                    &[
                        prefix,
                        options,
                        &[
                            "--read-only",
                            "--entrypoint",
                            "/bin/sh",
                            "alpine:demo",
                            "-ec",
                            "echo ok",
                        ],
                    ]
                    .concat(),
                )
            };
            assert!(check(&["--pull", "never", "--network", "none"]));
            for bad in [
                &["--pull", "always", "--network", "none"][..],
                &["--pull", "missing", "--network", "none"],
                &["--pull", "never", "--network", "host"],
                &["--pull", "never", "--privileged", "--network", "none"],
                &["--pull", "never", "--pull", "never", "--network", "none"],
            ] {
                assert!(!check(bad));
            }
        }
    }

    #[test]
    fn default_command_requires_a_named_isolated_container() {
        let mut args = vec![
            "run",
            "-d",
            "--name",
            "server-1",
            "--network",
            "none",
            "web:1",
        ];
        assert!(permitted(&args));
        args.insert(6, "--read-only");
        assert!(permitted(&args));
        for (i, value) in [
            (3, "--bad"),
            (3, ""),
            (5, "host"),
            (6, "--privileged"),
            (7, "a/../b"),
            (7, "--privileged"),
            (7, ""),
        ] {
            let mut bad = args.clone();
            bad[i] = value;
            assert!(!permitted(&bad));
        }
        args.push("extra");
        assert!(!permitted(&args));
        assert!(!permitted(&["run", "--rm", "--network", "none", "web:1"]));
    }

    #[test]
    fn restrict_desktop_requests() {
        let prefix = ["run", "-d", "--name", "demo", "--network", "loopback"];
        let check = |tail: &[&str]| permitted(&[prefix.as_slice(), tail].concat());
        assert!(check(&[
            "--env",
            "FLAG=1",
            "--volume",
            "data:/tmp",
            "--restart",
            "always",
            "app"
        ]));
        assert!(!check(&["--volume", "/store:/tmp", "app"]));
        assert!(!check(&["--privileged", "app"]));
        assert!(!check(&["--network", "slirp", "app"]));
        assert!(permitted(&[
            "update",
            "--id",
            &"a".repeat(32),
            "--restart",
            "on-failure:2",
            "app"
        ]));
        assert!(permitted(&[
            "run",
            "--rm",
            "--network",
            "none",
            "--entrypoint",
            "/bin/sh",
            "alpine:demo",
            "-ec",
            "echo hello"
        ]));
        assert!(permitted(&["logs", "--id", &"0".repeat(32), "test"]));
        for bad in [
            &["logs", "test"][..],
            &["run", "--privileged"],
            &["image", "inspect", "../foo"],
            &["api"],
            &["import", "tag", "/dev/vdb"],
        ] {
            assert!(!permitted(bad));
        }
    }
}
