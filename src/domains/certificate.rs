//! Certificates for names below bolt.localhost. The authority belongs to one
//! account and its certificate carries name constraints, so even a stolen
//! key cannot vouch for any other name or for an address. Nothing here adds
//! it to a trust store.
use anyhow::{ensure, Context, Result};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) const ZONE: &str = "bolt.localhost";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const AUTHORITY_DAYS: u32 = 3650;
// Apple's clients refuse server certificates valid for more than 825 days.
const SERVER_DAYS: u32 = 90;

// DER object identifiers, without tag and length.
const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 3, 2];
const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1];
const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7];
const COMMON_NAME: &[u8] = &[0x55, 4, 3];
const SUBJECT_KEY: &[u8] = &[0x55, 0x1d, 14];
const KEY_USAGE: &[u8] = &[0x55, 0x1d, 15];
const ALTERNATIVE_NAME: &[u8] = &[0x55, 0x1d, 17];
const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 19];
const NAME_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 30];
const AUTHORITY_KEY: &[u8] = &[0x55, 0x1d, 35];
const EXTENDED_USAGE: &[u8] = &[0x55, 0x1d, 37];
const SERVER_AUTH: &[u8] = &[0x2b, 6, 1, 5, 5, 7, 3, 1];

fn tlv(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length: usize = parts.iter().map(|part| part.len()).sum();
    let mut out = vec![tag];
    if length < 128 {
        out.push(length as u8);
    } else {
        let bytes = length.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | (bytes.len() - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

fn sequence(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, parts)
}

fn oid(bytes: &[u8]) -> Vec<u8> {
    tlv(6, &[bytes])
}

fn bits(unused: u8, bytes: &[u8]) -> Vec<u8> {
    tlv(3, &[&[unused], bytes])
}

fn extension(id: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    let flag: &[u8] = if critical { &[1, 1, 0xff] } else { &[] };
    sequence(&[&oid(id), flag, &tlv(4, &[value])])
}

fn common_name(text: &str) -> Vec<u8> {
    let value = sequence(&[&oid(COMMON_NAME), &tlv(0x0c, &[text.as_bytes()])]);
    sequence(&[&tlv(0x31, &[&value])])
}

fn time(at: SystemTime) -> Result<Vec<u8>> {
    let seconds = at.duration_since(UNIX_EPOCH)?.as_secs() as _;
    let mut parts = std::mem::MaybeUninit::uninit();
    // SAFETY: gmtime_r receives valid storage and initializes it on success.
    let parts = unsafe {
        ensure!(
            !libc::gmtime_r(&seconds, parts.as_mut_ptr()).is_null(),
            "invalid date"
        );
        parts.assume_init()
    };
    let year = parts.tm_year + 1900;
    let rest = format!(
        "{:02}{:02}{:02}{:02}{:02}Z",
        parts.tm_mon + 1,
        parts.tm_mday,
        parts.tm_hour,
        parts.tm_min,
        parts.tm_sec
    );
    // X.509 requires the short form up to 2049 and the long form after it.
    Ok(if year < 2050 {
        tlv(0x17, &[format!("{:02}{rest}", year % 100).as_bytes()])
    } else {
        tlv(0x18, &[format!("{year}{rest}").as_bytes()])
    })
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .ok()
        .context("no random numbers from the kernel")?;
    Ok(bytes)
}

struct Key {
    pair: EcdsaKeyPair,
    pkcs8: Vec<u8>,
}

impl Key {
    fn generate() -> Result<Self> {
        let document =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())
                .ok()
                .context("creating a key")?;
        Self::load(document.as_ref().to_vec())
    }

    fn load(pkcs8: Vec<u8>) -> Result<Self> {
        let pair = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_ASN1_SIGNING,
            &pkcs8,
            &SystemRandom::new(),
        )
        .ok()
        .context("invalid key")?;
        Ok(Self { pair, pkcs8 })
    }

    fn public(&self) -> Vec<u8> {
        sequence(&[
            &sequence(&[&oid(EC_PUBLIC_KEY), &oid(P256)]),
            &bits(0, self.pair.public_key().as_ref()),
        ])
    }

    fn id(&self) -> Vec<u8> {
        Sha256::digest(self.pair.public_key().as_ref())[..20].to_vec()
    }
}

struct Request<'a> {
    issuer: &'a [u8],
    subject: &'a [u8],
    days: u32,
    extensions: &'a [Vec<u8>],
}

fn issue(request: &Request, subject: &Key, signer: &Key) -> Result<Vec<u8>> {
    let now = SystemTime::now();
    let mut serial = random::<16>()?;
    // Positive and without a leading zero byte, as DER requires.
    serial[0] = serial[0] & 0x3f | 0x40;
    let algorithm = sequence(&[&oid(ECDSA_SHA256)]);
    let validity = sequence(&[
        // Containers and virtual machines can have a clock that is behind.
        &time(now - DAY)?,
        &time(now + DAY * request.days)?,
    ]);
    let extensions = sequence(&[&request.extensions.concat()]);
    let body = sequence(&[
        &tlv(0xa0, &[&[2, 1, 2]]),
        &tlv(2, &[&serial]),
        &algorithm,
        request.issuer,
        &validity,
        request.subject,
        &subject.public(),
        &tlv(0xa3, &[&extensions]),
    ]);
    let signature = signer
        .pair
        .sign(&SystemRandom::new(), &body)
        .ok()
        .context("signing a certificate")?;
    Ok(sequence(&[&body, &algorithm, &bits(0, signature.as_ref())]))
}

pub(super) struct Authority {
    key: Key,
    name: Vec<u8>,
    pub(super) certificate: Vec<u8>,
}

/// A server certificate and its PKCS #8 key, both DER.
pub(super) struct Server {
    pub(super) certificate: Vec<u8>,
    pub(super) key: Vec<u8>,
}

impl Authority {
    fn create() -> Result<Self> {
        let key = Key::generate()?;
        // A distinct name keeps two authorities apart in one trust store.
        let mark: String = random::<4>()?.iter().map(|b| format!("{b:02x}")).collect();
        let name = common_name(&format!("Bolt local names {mark}"));
        let zone = sequence(&[&tlv(0x82, &[ZONE.as_bytes()])]);
        let addresses = [
            sequence(&[&tlv(0x87, &[&[0; 8]])]),
            sequence(&[&tlv(0x87, &[&[0; 32]])]),
        ]
        .concat();
        let constraints = sequence(&[&tlv(0xa0, &[&zone]), &tlv(0xa1, &[&addresses])]);
        let extensions = [
            // It can sign servers but no further authority.
            extension(
                BASIC_CONSTRAINTS,
                true,
                &sequence(&[&[1, 1, 0xff], &[2, 1, 0]]),
            ),
            extension(KEY_USAGE, true, &bits(2, &[0x04])),
            extension(NAME_CONSTRAINTS, true, &constraints),
            extension(SUBJECT_KEY, false, &tlv(4, &[&key.id()])),
        ];
        let request = Request {
            issuer: &name,
            subject: &name,
            days: AUTHORITY_DAYS,
            extensions: &extensions,
        };
        let certificate = issue(&request, &key, &key)?;
        Ok(Self {
            key,
            name,
            certificate,
        })
    }

    /// Issue a certificate for one name below the zone.
    pub(super) fn server(&self, host: &str) -> Result<Server> {
        ensure!(super::below_zone(host), "{host:?} is not below {ZONE}");
        let key = Key::generate()?;
        let extensions = [
            extension(KEY_USAGE, true, &bits(7, &[0x80])),
            extension(EXTENDED_USAGE, false, &sequence(&[&oid(SERVER_AUTH)])),
            extension(
                ALTERNATIVE_NAME,
                // Critical because the subject is empty.
                true,
                &sequence(&[&tlv(0x82, &[host.as_bytes()])]),
            ),
            extension(
                AUTHORITY_KEY,
                false,
                &sequence(&[&tlv(0x80, &[&self.key.id()])]),
            ),
        ];
        let request = Request {
            issuer: &self.name,
            subject: &sequence(&[]),
            days: SERVER_DAYS,
            extensions: &extensions,
        };
        Ok(Server {
            certificate: issue(&request, &key, &self.key)?,
            key: key.pkcs8,
        })
    }

    /// Use the account's authority or create it on first use.
    pub(super) fn open(dir: &Path) -> Result<Self> {
        match Self::load(dir) {
            Err(e) if missing(&e) => {}
            result => return result.with_context(|| format!("reading {}", dir.display())),
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.parent().context("no parent directory")?)?;
        let made = Self::create()?;
        let stage = PathBuf::from(format!("{}.{}", dir.display(), std::process::id()));
        DirBuilder::new().mode(0o700).create(&stage)?;
        let write = |name, data: &[u8]| -> Result<()> {
            let mut file = File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(stage.join(name))?;
            file.write_all(data)?;
            Ok(file.sync_all()?)
        };
        let published = write("key.der", &made.key.pkcs8)
            .and_then(|()| write("name.der", &made.name))
            .and_then(|()| write("ca.der", &made.certificate))
            .and_then(|()| Ok(fs::rename(&stage, dir)?));
        if published.is_ok() {
            return Ok(made);
        }
        let _ = fs::remove_dir_all(&stage);
        // Another process may have published its authority first.
        Self::load(dir).or_else(|_| published.map(|()| made))
    }

    fn load(dir: &Path) -> Result<Self> {
        let read = |name| -> Result<Vec<u8>> {
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(dir.join(name))?;
            let meta = file.metadata()?;
            // SAFETY: geteuid has no arguments or failure mode.
            let own = meta.uid() == unsafe { libc::geteuid() };
            ensure!(
                meta.is_file() && own && meta.mode() & 0o077 == 0,
                "{name} must be a private file of this account"
            );
            let mut data = Vec::new();
            file.take(8192).read_to_end(&mut data)?;
            Ok(data)
        };
        Ok(Self {
            key: Key::load(read("key.der")?)?,
            name: read("name.der")?,
            certificate: read("ca.der")?,
        })
    }
}

fn missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{
        client::{verify_server_cert_signed_by_trust_anchor, verify_server_name},
        pki_types::{CertificateDer, ServerName, UnixTime},
        server::ParsedCertificate,
        RootCertStore,
    };

    #[allow(deprecated)]
    fn check(authority: &Authority, server: &Server, host: &str) -> Result<()> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(authority.certificate.clone()))?;
        let der = CertificateDer::from(server.certificate.clone());
        let parsed = ParsedCertificate::try_from(&der)?;
        verify_server_cert_signed_by_trust_anchor(
            &parsed,
            &roots,
            &[],
            UnixTime::now(),
            rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .all,
        )?;
        verify_server_name(&parsed, &ServerName::try_from(host.to_owned())?)?;
        Ok(())
    }

    #[test]
    fn servers_verify_for_their_own_name_only() {
        let authority = Authority::create().unwrap();
        let server = authority.server("web.bolt.localhost").unwrap();
        check(&authority, &server, "web.bolt.localhost").unwrap();
        assert!(check(&authority, &server, "db.bolt.localhost").is_err());
        let other = Authority::create().unwrap();
        assert!(check(&other, &server, "web.bolt.localhost").is_err());
        assert!(authority.server("example.com").is_err());
        assert!(authority.server("bolt.localhost.example.com").is_err());
    }

    /// A stolen key must not help against any other site.
    #[test]
    fn constraints_reject_names_and_addresses_outside_the_zone() {
        let authority = Authority::create().unwrap();
        for (host, name) in [
            ("example.com", tlv(0x82, &[b"example.com"])),
            ("evilbolt.localhost", tlv(0x82, &[b"evilbolt.localhost"])),
            ("127.0.0.1", tlv(0x87, &[&[127, 0, 0, 1]])),
        ] {
            let key = Key::generate().unwrap();
            let extensions = [extension(ALTERNATIVE_NAME, true, &sequence(&[&name]))];
            let request = Request {
                issuer: &authority.name,
                subject: &sequence(&[]),
                days: 1,
                extensions: &extensions,
            };
            let forged = Server {
                certificate: issue(&request, &key, &authority.key).unwrap(),
                key: key.pkcs8,
            };
            let error = check(&authority, &forged, host).unwrap_err();
            let text = format!("{error:?}");
            assert!(text.contains("NameConstraint"), "{host}: {text}");
        }
    }

    #[test]
    fn the_authority_is_private_and_kept() {
        let parent = std::env::temp_dir().join(format!("bolt-ca-{}", std::process::id()));
        let dir = parent.join("authority");
        let first = Authority::open(&dir).unwrap();
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            dir.join("key.der").metadata().unwrap().mode() & 0o777,
            0o600
        );
        let second = Authority::open(&dir).unwrap();
        assert_eq!(first.certificate, second.certificate);
        let server = second.server("a.b.bolt.localhost").unwrap();
        check(&first, &server, "a.b.bolt.localhost").unwrap();
        fs::write(dir.join("key.der"), "damaged").unwrap();
        assert!(Authority::open(&dir).is_err());
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn dates_switch_form_in_2050() {
        let at = |seconds| time(UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
        assert_eq!(at(2_524_607_999)[2..], *b"491231235959Z");
        assert_eq!(at(2_524_608_000)[2..], *b"20500101000000Z");
    }
}
