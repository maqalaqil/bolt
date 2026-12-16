//! Names that RUN steps find in `/etc/hosts`, from `--add-host`.
use anyhow::{bail, ensure, Context, Result};
use std::net::IpAddr;

/// What Docker's builder writes for every step.
const COMMON: &str = "127.0.0.1\tlocalhost buildkitsandbox
::1\tlocalhost ip6-localhost ip6-loopback
";

pub(crate) type Host = (String, IpAddr);

/// `NAME=ADDRESS` or `NAME:ADDRESS`, where IPv6 can have brackets.
pub(crate) fn parse(text: &str) -> Result<Host> {
    let (name, address) = text
        .split_once('=')
        .or_else(|| text.split_once(':'))
        .with_context(|| format!("expected NAME=ADDRESS instead of {text:?}"))?;
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
    ensure!(
        !name.is_empty() && name.len() <= 253 && name.bytes().all(plain),
        "invalid host name {name:?}"
    );
    if address == "host-gateway" {
        bail!("build steps cannot reach this machine, so host-gateway has no address");
    }
    let bare = address
        .strip_prefix('[')
        .and_then(|address| address.strip_suffix(']'))
        .unwrap_or(address);
    let address = bare
        .parse()
        .with_context(|| format!("invalid address {address:?} for {name}"))?;
    Ok((name.to_owned(), address))
}

/// The list in the form of Docker's build frontend.
pub(crate) fn list(text: &str) -> Result<Vec<Host>> {
    text.split(',')
        .filter(|host| !host.is_empty())
        .map(parse)
        .collect()
}

pub(super) fn file(hosts: &[Host]) -> String {
    hosts
        .iter()
        .fold(COMMON.to_owned(), |text, (name, address)| {
            text + &format!("{address}\t{name}\n")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_s_spellings_are_understood() {
        let hosts = list("a=1.2.3.4,b.lan=::1,c:5.6.7.8,d:[fe80::1],e:::2").unwrap();
        assert!(file(&hosts)
            .ends_with("ip6-loopback\n1.2.3.4\ta\n::1\tb.lan\n5.6.7.8\tc\nfe80::1\td\n::2\te\n"));
        for bad in [
            "a",
            "=1.2.3.4",
            "a=",
            "a=b",
            "a b=1.2.3.4",
            "a=host-gateway",
            "a\n=::1",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
