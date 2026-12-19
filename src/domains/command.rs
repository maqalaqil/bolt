//! `bolt domains`: the router in the foreground and the certificate to trust.
use super::{certificate::Authority, containers::Published, settings::Saved, Router, ZONE};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    io::{self, Write},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

const USAGE: &str = "usage: bolt domains [serve [--http PORT] [--https PORT | --no-https] | \
     set [--http PORT] [--https PORT] | reset | certificate]";
const HTTP: Ports = Ports {
    usual: 80,
    other: 8080,
};
const HTTPS: Ports = Ports {
    usual: 443,
    other: 8443,
};

/// Most systems keep the usual port for the administrator.
struct Ports {
    usual: u16,
    other: u16,
}

#[derive(Debug, Default, PartialEq)]
struct Options {
    http: Option<u16>,
    https: Option<u16>,
    plain: bool,
}

fn parse(args: &[String]) -> Result<Options> {
    let mut options = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        if name == "--no-https" && inline.is_none() {
            options.plain = true;
            continue;
        }
        let target = match name {
            "--http" => &mut options.http,
            "--https" => &mut options.https,
            _ => bail!("unsupported option {arg}. {USAGE}"),
        };
        let value = inline.or_else(|| args.next().map(String::as_str));
        let port: u16 = value
            .with_context(|| format!("expected a port for {name}"))?
            .parse()
            .with_context(|| format!("{name} needs a port number"))?;
        ensure!(target.replace(port).is_none(), "duplicate {name}");
    }
    ensure!(
        !options.plain || options.https.is_none(),
        "--https and --no-https exclude each other"
    );
    Ok(options)
}

/// Listen on this machine only. A port that the user chose is never replaced.
fn bind(chosen: Option<u16>, ports: &Ports) -> Result<TcpListener> {
    let open = |port| {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .with_context(|| format!("listening on 127.0.0.1:{port}"))
    };
    if let Some(port) = chosen {
        return open(port);
    }
    open(ports.usual).or_else(|_| open(ports.other))
}

fn address(scheme: &str, listener: &TcpListener, usual: u16) -> Result<String> {
    let port = listener.local_addr()?.port();
    Ok(if port == usual {
        format!("{scheme}://NAME.{ZONE}")
    } else {
        format!("{scheme}://NAME.{ZONE}:{port}")
    })
}

fn directory(store: &Path) -> PathBuf {
    store.join("domains/authority")
}

pub(crate) fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let args = args
        .into_iter()
        .map(|arg| arg.into_string())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!("arguments must be UTF-8"))?;
    match args.split_first() {
        None => show(Saved::load(store)?),
        Some((command, rest)) if command == "set" => {
            let chosen = parse(rest)?;
            ensure!(
                !chosen.plain && (chosen.http.is_some() || chosen.https.is_some()),
                "bolt domains set needs --http PORT or --https PORT"
            );
            let saved = Saved::load(store)?.with(chosen.http, chosen.https)?;
            saved.save(store)?;
            show(saved)
        }
        Some((command, [])) if command == "reset" => {
            Saved::reset(store)?;
            show(Saved::default())
        }
        Some((command, rest)) if command == "serve" => serve(store, &parse(rest)?),
        Some((command, [])) if command == "certificate" => {
            // Printing is all Bolt does. Trusting it is the user's decision.
            let authority = Authority::open(&directory(store))?;
            io::stdout().write_all(pem(&authority.certificate).as_bytes())?;
            Ok(0)
        }
        _ => bail!(USAGE),
    }
}

/// The ports of the next router. A running one keeps its ports.
fn show(saved: Saved) -> Result<i32> {
    let line = |name, port: Option<u16>, ports: &Ports| match port {
        Some(port) => format!("{name}  {port}"),
        None => format!(
            "{name}  {}, or {} if that is taken",
            ports.usual, ports.other
        ),
    };
    let mut out = io::stdout().lock();
    writeln!(out, "{}", line("http ", saved.http, &HTTP))?;
    writeln!(out, "{}", line("https", saved.https, &HTTPS))?;
    Ok(0)
}

fn serve(store: &Path, options: &Options) -> Result<i32> {
    let saved = Saved::load(store)?;
    let http = bind(options.http.or(saved.http), &HTTP)?;
    let https = match options.plain {
        true => None,
        false => Some(bind(options.https.or(saved.https), &HTTPS)?),
    };
    let backends = Arc::new(Published::new(store.join("run/bolt.sock"))?);
    let authority = directory(store);
    let router = Arc::new(Router::new(
        backends,
        https.is_some().then_some(authority.as_path()),
    )?);
    let mut out = io::stdout();
    writeln!(out, "{}", address("http", &http, HTTP.usual)?)?;
    if let Some(listener) = https {
        writeln!(out, "{}", address("https", &listener, HTTPS.usual)?)?;
        let router = router.clone();
        thread::Builder::new()
            .name("https".into())
            .spawn(move || router.listen(&listener, true))?;
    }
    out.flush()?;
    router.listen(&http, false)?;
    Ok(0)
}

fn pem(der: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::from("-----BEGIN CERTIFICATE-----\n");
    // 48 bytes make one line of 64 characters.
    for line in der.chunks(48) {
        for group in line.chunks(3) {
            let bytes = [0, 1, 2].map(|i| u32::from(group.get(i).copied().unwrap_or(0)));
            let bits = bytes[0] << 16 | bytes[1] << 8 | bytes[2];
            for i in 0..4 {
                let digit = TABLE[(bits >> (18 - 6 * i) & 63) as usize];
                text.push(if i <= group.len() { digit as char } else { '=' });
            }
        }
        text.push('\n');
    }
    text.push_str("-----END CERTIFICATE-----\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::{pem::PemObject, CertificateDer};

    #[test]
    fn options_are_strict() {
        let parse = |text: &str| {
            let args: Vec<_> = text.split_whitespace().map(str::to_owned).collect();
            parse(&args)
        };
        assert_eq!(parse("").unwrap(), Options::default());
        let options = parse("--http 28000 --https=28001").unwrap();
        assert_eq!((options.http, options.https), (Some(28000), Some(28001)));
        for bad in [
            "--http",
            "--http x",
            "--http 70000",
            "--http 1 --http 2",
            "--https 1 --no-https",
            "--no-https=1",
            "--other 1",
            "web",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pem_text_decodes_to_the_same_bytes() {
        for length in [1, 2, 3, 47, 48, 49, 500] {
            let der: Vec<u8> = (0..length).map(|i| (i * 7) as u8).collect();
            let read = CertificateDer::from_pem_slice(pem(&der).as_bytes()).unwrap();
            assert_eq!(read.as_ref(), der);
        }
    }
}
