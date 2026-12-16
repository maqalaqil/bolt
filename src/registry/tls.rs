//! Trusted roots for registry connections. The system's certificate bundle
//! wins, so company roots work and an administrator's removals hold. The
//! built-in Mozilla set serves minimal systems without a bundle.
use super::{http::Origin, settings::Settings};
use anyhow::{ensure, Context, Result};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{ring, CryptoProvider},
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

const BUNDLES: [&str; 5] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect)
        .with_context(|| format!("reading certificates from {}", path.display()))
}

fn add(roots: &mut RootCertStore, path: &Path) -> Result<usize> {
    // Bundles may hold certificates with extensions that this library does
    // not accept. Skipping one of them only narrows what is trusted.
    Ok(roots.add_parsable_certificates(certificates(path)?).0)
}

/// Whether a file holds a certificate that can be trusted.
pub(super) fn check(path: &Path) -> Result<()> {
    ensure!(
        add(&mut RootCertStore::empty(), path)? > 0,
        "no usable certificates in {}",
        path.display()
    );
    Ok(())
}

fn system() -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    if let Some(file) = env::var_os("SSL_CERT_FILE").filter(|v| !v.is_empty()) {
        let file = PathBuf::from(file);
        ensure!(
            add(&mut roots, &file)? > 0,
            "no usable certificates in SSL_CERT_FILE {}",
            file.display()
        );
    }
    if let Some(directories) = env::var_os("SSL_CERT_DIR").filter(|v| !v.is_empty()) {
        for directory in env::split_paths(&directories) {
            for entry in fs::read_dir(&directory)
                .with_context(|| format!("reading SSL_CERT_DIR {}", directory.display()))?
            {
                let path = entry?.path();
                if path.is_file() {
                    let _ = add(&mut roots, &path);
                }
            }
        }
    }
    if !roots.is_empty() {
        return Ok(roots);
    }
    for path in BUNDLES {
        if Path::new(path).is_file() && add(&mut roots, Path::new(path))? > 0 {
            return Ok(roots);
        }
    }
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Ok(roots)
}

/// ring builds without cmake or a C library. It has no hybrid post-quantum
/// key exchange, which is why rustls marks its provider as deprecated.
#[allow(deprecated)]
fn provider() -> CryptoProvider {
    ring::default_provider()
}

fn builder() -> Result<rustls::ConfigBuilder<ClientConfig, rustls::WantsVerifier>, rustls::Error> {
    ClientConfig::builder_with_provider(Arc::new(provider())).with_safe_default_protocol_versions()
}

pub(super) fn verified(settings: &Settings) -> Result<Arc<ClientConfig>> {
    let mut roots = system()?;
    for path in settings.certificates() {
        ensure!(
            add(&mut roots, path)? > 0,
            "no usable certificates in {}",
            path.display()
        );
    }
    Ok(Arc::new(
        builder()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

/// Certificate files for one registry, in Docker's `certs.d/HOST[:PORT]`
/// layout: `*.crt` adds roots, `NAME.cert` with `NAME.key` identifies us.
pub(super) fn private(settings: &Settings, origin: &Origin) -> Result<Option<Arc<ClientConfig>>> {
    let mut roots = Vec::new();
    let mut identity = None;
    for directory in settings.certificate_directories(origin) {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("reading {}", directory.display())),
        };
        for entry in entries {
            let path = entry?.path();
            match path.extension().and_then(|e| e.to_str()) {
                Some("crt") => roots.push(path),
                Some("cert") => {
                    ensure!(
                        identity.is_none(),
                        "several client certificates in {}",
                        directory.display()
                    );
                    identity = Some(path);
                }
                _ => {}
            }
        }
        // The first directory that configures this registry wins.
        if !roots.is_empty() || identity.is_some() {
            break;
        }
    }
    if roots.is_empty() && identity.is_none() {
        return Ok(None);
    }
    let mut store = system()?;
    for path in roots {
        ensure!(
            add(&mut store, &path)? > 0,
            "no usable certificates in {}",
            path.display()
        );
    }
    let config = builder()?.with_root_certificates(store);
    Ok(Some(Arc::new(match identity {
        Some(path) => {
            let key = path.with_extension("key");
            let secret = PrivateKeyDer::from_pem_file(&key)
                .with_context(|| format!("reading client key {}", key.display()))?;
            config.with_client_auth_cert(certificates(&path)?, secret)?
        }
        None => config.with_no_client_auth(),
    })))
}

/// For registries that the owner listed as insecure and for this host only.
#[derive(Debug)]
struct AcceptAny(CryptoProvider);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _: &CertificateDer,
        _: &[CertificateDer],
        _: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            signature,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            signature,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub(super) fn unverified() -> Arc<ClientConfig> {
    Arc::new(
        builder()
            .expect("built-in TLS versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAny(provider())))
            .with_no_client_auth(),
    )
}
