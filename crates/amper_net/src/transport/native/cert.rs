use super::*;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
};
use rustls::{
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, pem, pem::PemObject},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::PathBuf,
    sync::{Arc, RwLock},
    time::SystemTime,
};

/// Identity shared by the QUIC and TLS listeners. Include the bound machine's
/// LAN IPs in `Dev::ips` when listening on a wildcard address.
///
/// With the `acme` feature, a production host can use the re-exported
/// `rustls_acme` crate to provision and renew its identity. Terminate ACME
/// TLS-ALPN-01 on TCP 443 using an ACME listener configured for that challenge,
/// or obtain PEMs with certbot's HTTP-01 challenge. A [Self::Pem] server
/// notices renewed files by itself: its IO thread compares the modification
/// time and length of both files every 30 s and loads a changed pair for new
/// handshakes. A pair that does not parse or match keeps the old identity and
/// is tried again at the next check, so replace each file with a rename.
/// [super::QuicServer::reload_pem] loads at once and returns the error. Both
/// match listeners use the same PEM identity, and existing sessions retain
/// their established TLS keys.
#[derive(Clone, Debug)]
pub enum CertificateConfig {
    Dev {
        host: Option<String>,
        ips: Vec<IpAddr>,
    },
    /// Rotating dev leaf signed by a reusable local CA, for browser WSS.
    DevCa {
        host: Option<String>,
        ips: Vec<IpAddr>,
        ca_certificate: PathBuf,
        ca_private_key: PathBuf,
    },
    Pem {
        certificate: PathBuf,
        private_key: PathBuf,
    },
}

impl CertificateConfig {
    pub fn dev() -> Self {
        Self::Dev {
            host: None,
            ips: Vec::new(),
        }
    }

    pub fn pem(certificate: impl Into<PathBuf>, private_key: impl Into<PathBuf>) -> Self {
        Self::Pem {
            certificate: certificate.into(),
            private_key: private_key.into(),
        }
    }

    pub fn dev_ca(ca_certificate: impl Into<PathBuf>, ca_private_key: impl Into<PathBuf>) -> Self {
        Self::DevCa {
            host: None,
            ips: Vec::new(),
            ca_certificate: ca_certificate.into(),
            ca_private_key: ca_private_key.into(),
        }
    }

    /// Mint a local root for [Self::dev_ca]. Returns (certificate PEM, private key PEM).
    /// Persist the PEMs once and install only the certificate in the browser's trust store.
    #[expect(
        clippy::disallowed_methods,
        reason = "TLS certificates use absolute validity dates"
    )]
    pub fn generate_dev_ca() -> Result<(String, String), Error> {
        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, "Amper local development CA");
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let start = SystemTime::now() - Duration::from_secs(3_600);
        params.not_before = start.into();
        params.not_after = (start + Duration::from_secs(5 * 365 * 86_400)).into();
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let cert = params.self_signed(&key)?;
        Ok((cert.pem(), key.serialize_pem()))
    }

    pub(super) fn is_dev(&self) -> bool {
        matches!(self, Self::Dev { .. } | Self::DevCa { .. })
    }
}

struct Identity {
    key: Arc<CertifiedKey>,
    hash: Option<[u8; 32]>,
    /// The PEM files as they were just before this identity was read from them.
    stamp: Option<PemStamp>,
}

/// Modification time and length of the certificate and the key file. `None` for a file that
/// cannot be read.
type PemStamp = [Option<(SystemTime, u64)>; 2];

fn pem_stamp(config: &CertificateConfig) -> Option<PemStamp> {
    let CertificateConfig::Pem {
        certificate,
        private_key,
    } = config
    else {
        return None;
    };
    Some([certificate, private_key].map(|path| {
        let file = std::fs::metadata(path).ok()?;
        Some((file.modified().ok()?, file.len()))
    }))
}

#[derive(Debug)]
pub(super) struct Certificates {
    default: IdentitySlot,
    named: Vec<(String, IdentitySlot)>,
    provider: Arc<CryptoProvider>,
    bound_ip: IpAddr,
}

#[derive(Debug)]
struct IdentitySlot {
    config: CertificateConfig,
    identity: RwLock<Identity>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("hash", &self.hash)
            .finish_non_exhaustive()
    }
}

impl Certificates {
    pub fn new(config: CertificateConfig, bound_ip: IpAddr) -> Result<Self, Error> {
        super::install_ring_provider();
        let provider = web_transport_quinn::crypto::default_provider()?;
        let identity = load(&config, &provider, bound_ip)?;
        Ok(Self {
            default: IdentitySlot {
                config,
                identity: RwLock::new(identity),
            },
            named: Vec::new(),
            provider,
            bound_ip,
        })
    }

    /// Adds PEM identities chosen when a handshake's SNI names one of these hosts exactly
    /// (ignoring ASCII case and a trailing root dot). Rejects IP literals, wildcards,
    /// duplicates and development identities.
    pub fn with_named(mut self, named: Vec<(String, CertificateConfig)>) -> Result<Self, Error> {
        for (name, config) in named {
            // SNI never carries the root label, so `host.example.com.` names `host.example.com`.
            let name = name.strip_suffix('.').unwrap_or(&name).to_owned();
            if name.ends_with('.') || rustls::pki_types::DnsName::try_from(name.as_str()).is_err() {
                return Err(format!(
                    "expected a nonempty DNS server name, not an IP literal: {name:?}"
                )
                .into());
            }
            if self
                .named
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(&name))
            {
                return Err(format!("duplicate TLS server name: {name}").into());
            }
            if config.is_dev() {
                return Err(format!("named certificate for {name} requires PEM files").into());
            }
            let identity = load(&config, &self.provider, self.bound_ip)?;
            self.named.push((
                name,
                IdentitySlot {
                    config,
                    identity: RwLock::new(identity),
                },
            ));
        }
        Ok(self)
    }

    fn replace(&self, slot: &IdentitySlot) -> Result<(), Error> {
        let identity = load(&slot.config, &self.provider, self.bound_ip)?;
        *slot.identity.write().expect("certificate lock poisoned") = identity;
        Ok(())
    }

    pub fn reload(&self) -> Result<(), Error> {
        self.replace(&self.default)
    }

    pub fn is_dev(&self) -> bool {
        self.default.config.is_dev()
    }

    /// True when any identity, default or named, is read from PEM files.
    pub fn has_pem(&self) -> bool {
        !self.is_dev() || !self.named.is_empty()
    }

    /// Reloads each PEM identity whose files changed, or every one when `force` is set.
    /// A pair that fails to load keeps its old identity; the first error is returned.
    pub fn reload_pem(&self, force: bool) -> Result<(), Error> {
        let mut result = Ok(());
        let slots = std::iter::once((None, &self.default))
            .chain(self.named.iter().map(|(name, slot)| (Some(name), slot)));
        for (name, slot) in slots {
            if slot.config.is_dev()
                || (!force
                    && pem_stamp(&slot.config)
                        == slot
                            .identity
                            .read()
                            .expect("certificate lock poisoned")
                            .stamp)
            {
                continue;
            }
            match self.replace(slot) {
                Ok(()) => {
                    if let Some(name) = name {
                        eprintln!("Reloaded TLS certificate for {name}");
                    }
                }
                Err(error) => result = result.and(Err(error)),
            }
        }
        result
    }

    pub fn hash(&self) -> Option<[u8; 32]> {
        self.default
            .identity
            .read()
            .expect("certificate lock poisoned")
            .hash
    }

    pub fn tls(self: &Arc<Self>, quic: bool) -> Result<rustls::ServerConfig, Error> {
        let mut tls = rustls::ServerConfig::builder_with_provider(self.provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_cert_resolver(self.clone());
        if quic {
            tls.alpn_protocols = vec![web_transport_quinn::ALPN.as_bytes().to_vec()];
        } else {
            tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        }
        tls.max_early_data_size = 0;
        tls.send_tls13_tickets = 0;
        Ok(tls)
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let slot = hello
            .server_name()
            .and_then(|sni| {
                self.named
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(sni))
            })
            .map_or(&self.default, |(_, slot)| slot);
        Some(slot.identity.read().ok()?.key.clone())
    }
}

fn load(
    config: &CertificateConfig,
    provider: &Arc<CryptoProvider>,
    bound_ip: IpAddr,
) -> Result<Identity, Error> {
    // Before reading: a file replaced during the load is then seen as changed.
    let stamp = pem_stamp(config);
    let (certs, key) = match config {
        CertificateConfig::Dev { host, ips } => dev_identity(host.as_deref(), ips, bound_ip, None)?,
        CertificateConfig::DevCa {
            host,
            ips,
            ca_certificate,
            ca_private_key,
        } => {
            let ca = read_certificates(ca_certificate)?
                .into_iter()
                .next()
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "PEM has no CA certificate")
                })?;
            let key = read_private_key(ca_private_key)?;
            let signer = KeyPair::try_from(&key)?;
            CertifiedKey::from_der(vec![ca.clone()], key, provider)?;
            let issuer = Issuer::from_ca_cert_der(&ca, signer)?;
            dev_identity(host.as_deref(), ips, bound_ip, Some(&issuer))?
        }
        CertificateConfig::Pem {
            certificate,
            private_key,
        } => (
            read_certificates(certificate)?,
            read_private_key(private_key)?,
        ),
    };
    let leaf = certs
        .first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PEM has no certificate"))?;
    let hash = if config.is_dev() {
        let hash = web_transport_quinn::crypto::sha256(provider, leaf)?;
        Some(hash.as_ref().try_into().expect("SHA-256 outputs 32 bytes"))
    } else {
        None
    };
    let key = Arc::new(CertifiedKey::from_der(certs, key, provider)?);
    Ok(Identity { key, hash, stamp })
}

/// The SHA-256 of the first certificate in a PEM file: the pin a client holds for a
/// self-signed certificate that an operator keeps in files ([CertificateConfig::Pem]), and the
/// one a server hands out for a certificate it will switch to.
pub fn pem_cert_hash(certificate: &std::path::Path) -> io::Result<[u8; 32]> {
    let certs = read_certificates(certificate)?;
    let leaf = certs
        .first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PEM has no certificate"))?;
    let provider = web_transport_quinn::crypto::default_provider().map_err(io::Error::other)?;
    let hash = web_transport_quinn::crypto::sha256(&provider, leaf).map_err(io::Error::other)?;
    Ok(hash.as_ref().try_into().expect("SHA-256 outputs 32 bytes"))
}

/// Every certificate in a PEM file, in file order. Other sections are skipped.
fn read_certificates(path: &std::path::Path) -> io::Result<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect)
        .map_err(pem_error)
}

/// The first private key in a PEM file.
fn read_private_key(path: &std::path::Path) -> io::Result<PrivateKeyDer<'static>> {
    PrivateKeyDer::from_pem_file(path).map_err(pem_error)
}

fn pem_error(error: pem::Error) -> io::Error {
    match error {
        pem::Error::Io(error) => error,
        pem::Error::NoItemsFound => {
            io::Error::new(io::ErrorKind::InvalidData, "PEM has no private key")
        }
        error => io::Error::new(io::ErrorKind::InvalidData, error),
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "TLS certificates use absolute validity dates"
)]
fn dev_identity(
    host: Option<&str>,
    ips: &[IpAddr],
    bound_ip: IpAddr,
    issuer: Option<&Issuer<'_, KeyPair>>,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), Error> {
    // From spikes/net_echo: short-lived ECDSA P-256 credentials for browser
    // certificate hash verification.
    let mut names = vec![
        "localhost".to_owned(),
        Ipv4Addr::LOCALHOST.to_string(),
        Ipv6Addr::LOCALHOST.to_string(),
    ];
    names.extend(
        ips.iter()
            .chain(std::iter::once(&bound_ip))
            .filter(|ip| !ip.is_unspecified())
            .map(ToString::to_string),
    );
    names.extend(host.map(str::to_owned));
    names.sort_unstable();
    names.dedup();
    let mut params = CertificateParams::new(names)?;
    let now = SystemTime::now();
    let start = now - Duration::from_secs(3_600);
    params.not_before = start.into();
    params.not_after = (start + Duration::from_secs(13 * 86_400)).into();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let certificate = match issuer {
        Some(issuer) => params.signed_by(&key, issuer)?,
        None => params.self_signed(&key)?,
    };
    Ok((
        vec![certificate.der().clone()],
        PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    ))
}
