use super::{
    clock::{Clock, SystemClock},
    storage, Fingerprint, LanError,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PublicKeyData, SanType, PKCS_ECDSA_P256_SHA256,
};
use rustls::{
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    ServerConfig,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use time::{Duration, OffsetDateTime};
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

const CA_YEARS: i32 = 20;
const LEAF_DAYS: i64 = 90;
const RENEW_BEFORE_DAYS: i64 = 30;

#[derive(Clone, Serialize, Deserialize)]
struct StoredLeaf {
    certificate: Vec<u8>,
    key_pem: String,
    addresses: Vec<IpAddr>,
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredIdentity {
    ca_certificate: Vec<u8>,
    ca_key_pem: String,
    leaf: Option<StoredLeaf>,
}

struct State {
    stored: StoredIdentity,
    issuer: Issuer<'static, KeyPair>,
}

/// One private identity file per application instance. Never serve this file over HTTP.
/// Open once and share with Arc; all certificate rotation is serialized.
pub struct TlsIdentity {
    path: PathBuf,
    state: Mutex<State>,
    clock: Arc<dyn Clock>,
    fingerprint: Fingerprint,
    ca_certificate: CertificateDer<'static>,
    ca_expires_at: OffsetDateTime,
}

impl TlsIdentity {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LanError> {
        Self::with_clock(path, Arc::new(SystemClock::default()))
    }

    pub fn with_clock(path: impl AsRef<Path>, clock: Arc<dyn Clock>) -> Result<Self, LanError> {
        let path = path.as_ref().to_path_buf();
        let (stored, is_new) = match std::fs::read(&path) {
            Ok(bytes) => (
                serde_json::from_slice::<StoredIdentity>(&bytes).map_err(LanError::storage)?,
                false,
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (create_identity(timestamp(clock.now_ms())?)?, true)
            }
            Err(e) => return Err(LanError::storage(e)),
        };
        let key = KeyPair::from_pem(&stored.ca_key_pem).map_err(LanError::storage)?;
        let (_, ca) = parse_x509_certificate(&stored.ca_certificate).map_err(LanError::storage)?;
        if !ca.is_ca()
            || ca.subject() != ca.issuer()
            || ca.public_key().raw != key.subject_public_key_info()
            || key.algorithm() != &PKCS_ECDSA_P256_SHA256
        {
            return Err(LanError::storage("Invalid CA identity or mismatched key"));
        }
        ca.verify_signature(None).map_err(LanError::storage)?;
        let ca_expires_at = ca.validity().not_after.to_datetime();
        let hash = Sha256::digest(ca.public_key().raw);
        let fingerprint = Fingerprint {
            hex: hex::encode(hash),
            base64: STANDARD.encode(hash),
        };
        if let Some(leaf) = &stored.leaf {
            validate_leaf(leaf, &stored.ca_certificate)?;
        }
        let ca_certificate = CertificateDer::from(stored.ca_certificate.clone());
        let issuer = Issuer::from_ca_cert_der(&ca_certificate, key).map_err(LanError::storage)?;
        if is_new {
            storage::write_json(&path, &stored)?;
        }
        Ok(Self {
            path,
            state: Mutex::new(State { stored, issuer }),
            clock,
            fingerprint,
            ca_certificate,
            ca_expires_at,
        })
    }

    /// SHA-256 of CA SubjectPublicKeyInfo, not of the certificate or leaf key.
    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint.clone()
    }

    /// Public certificate only. The product may distribute it for SPKI pin verification.
    pub fn ca_certificate(&self) -> CertificateDer<'static> {
        self.ca_certificate.clone()
    }

    pub fn leaf_certificate(&self) -> Option<CertificateDer<'static>> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stored
            .leaf
            .as_ref()
            .map(|leaf| CertificateDer::from(leaf.certificate.clone()))
    }

    /// Reuse the leaf until its IP set changes or it enters the final 30 days.
    /// The returned configuration can be passed directly to tokio-rustls.
    pub fn server_config(&self, addresses: &[IpAddr]) -> Result<ServerConfig, LanError> {
        let mut addresses = addresses.to_vec();
        addresses.sort_unstable();
        addresses.dedup();
        if addresses.is_empty() {
            return Err(LanError::storage(
                "At least one server IP address is required",
            ));
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = timestamp(self.clock.now_ms())?;
        let reuse = match &state.stored.leaf {
            Some(leaf) => {
                let (_, cert) =
                    parse_x509_certificate(&leaf.certificate).map_err(LanError::storage)?;
                leaf.addresses == addresses
                    && cert.validity().not_before.to_datetime() <= now
                    && cert.validity().not_after.to_datetime()
                        > now + Duration::days(RENEW_BEFORE_DAYS)
            }
            None => false,
        };
        if reuse {
            return make_config(
                state.stored.leaf.as_ref().expect("cached leaf"),
                &self.ca_certificate,
            );
        }
        if now + Duration::days(LEAF_DAYS) > self.ca_expires_at {
            return Err(LanError::storage(
                "CA expires too soon to issue a 90-day certificate",
            ));
        }
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(LanError::storage)?;
        let mut params = CertificateParams::default();
        params.not_before = now;
        params.not_after = now + Duration::days(LEAF_DAYS);
        params.subject_alt_names = addresses.iter().copied().map(SanType::IpAddress).collect();
        params
            .distinguished_name
            .push(DnType::CommonName, "TRM LAN");
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        let cert = params
            .signed_by(&key, &state.issuer)
            .map_err(LanError::storage)?;
        let leaf = StoredLeaf {
            certificate: cert.der().to_vec(),
            key_pem: key.serialize_pem(),
            addresses,
        };
        let config = make_config(&leaf, &self.ca_certificate)?;
        let mut next = state.stored.clone();
        next.leaf = Some(leaf);
        storage::write_json(&self.path, &next)?;
        state.stored = next;
        Ok(config)
    }
}

fn timestamp(millis: u64) -> Result<OffsetDateTime, LanError> {
    OffsetDateTime::from_unix_timestamp((millis / 1000) as i64).map_err(LanError::storage)
}

fn create_identity(now: OffsetDateTime) -> Result<StoredIdentity, LanError> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(LanError::storage)?;
    let mut params = CertificateParams::default();
    params.not_before = now;
    params.not_after = now
        .replace_year(now.year() + CA_YEARS)
        .or_else(|_| now.replace_day(28)?.replace_year(now.year() + CA_YEARS))
        .map_err(LanError::storage)?;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params
        .distinguished_name
        .push(DnType::CommonName, "TRM LAN CA");
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params.self_signed(&key).map_err(LanError::storage)?;
    Ok(StoredIdentity {
        ca_certificate: cert.der().to_vec(),
        ca_key_pem: key.serialize_pem(),
        leaf: None,
    })
}

fn make_config(leaf: &StoredLeaf, ca: &CertificateDer<'static>) -> Result<ServerConfig, LanError> {
    let key = KeyPair::from_pem(&leaf.key_pem).map_err(LanError::storage)?;
    // Explicit provider avoids process-global provider conflicts in Tauri consumers.
    ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(LanError::storage)?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(leaf.certificate.clone()), ca.clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .map_err(LanError::storage)
}

fn validate_leaf(leaf: &StoredLeaf, ca: &[u8]) -> Result<(), LanError> {
    let (_, ca) = parse_x509_certificate(ca).map_err(LanError::storage)?;
    let (_, cert) = parse_x509_certificate(&leaf.certificate).map_err(LanError::storage)?;
    let key = KeyPair::from_pem(&leaf.key_pem).map_err(LanError::storage)?;
    if cert.issuer() != ca.subject()
        || cert.is_ca()
        || cert.public_key().raw != key.subject_public_key_info()
    {
        return Err(LanError::storage(
            "Invalid leaf certificate or mismatched key",
        ));
    }
    cert.verify_signature(Some(ca.public_key()))
        .map_err(LanError::storage)?;
    let san = cert
        .subject_alternative_name()
        .map_err(LanError::storage)?
        .ok_or_else(|| LanError::storage("Missing IP subject alternative names"))?;
    let expected: Vec<Vec<u8>> = leaf
        .addresses
        .iter()
        .map(|address| match address {
            IpAddr::V4(ip) => ip.octets().to_vec(),
            IpAddr::V6(ip) => ip.octets().to_vec(),
        })
        .collect();
    if san.value.general_names.len() != expected.len()
        || expected.is_empty()
        || expected.iter().any(|ip| {
            !san.value.general_names.iter().any(
                |name| matches!(name, GeneralName::IPAddress(value) if *value == ip.as_slice()),
            )
        })
    {
        return Err(LanError::storage(
            "Leaf IP addresses do not match stored addresses",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::testing::{TestClock, TestDir};
    use rustls::{
        client::WebPkiServerVerifier, pki_types::ServerName, ClientConfig, ClientConnection,
        RootCertStore, ServerConnection,
    };
    use std::io::{Read, Write};

    #[test]
    fn ca_and_leaf_persist_and_fingerprint_is_spki_sha256() {
        let dir = TestDir::new();
        let path = dir.0.join("tls.json");
        let identity = TlsIdentity::open(&path).unwrap();
        let fingerprint = identity.fingerprint();
        let ca = identity.ca_certificate();
        let (_, parsed) = parse_x509_certificate(&ca).unwrap();
        assert!(parsed.is_ca());
        assert_eq!(
            parsed.validity().not_after.to_datetime().year()
                - parsed.validity().not_before.to_datetime().year(),
            20
        );
        let hash = Sha256::digest(parsed.public_key().raw);
        assert_eq!(fingerprint.hex, hex::encode(hash));
        assert_eq!(fingerprint.base64, STANDARD.encode(hash));
        identity
            .server_config(&["127.0.0.1".parse().unwrap()])
            .unwrap();
        let leaf = identity.leaf_certificate().unwrap();
        drop(identity);
        let reopened = TlsIdentity::open(&path).unwrap();
        assert_eq!(reopened.fingerprint(), fingerprint);
        assert_eq!(reopened.ca_certificate(), ca);
        reopened
            .server_config(&["127.0.0.1".parse().unwrap()])
            .unwrap();
        assert_eq!(reopened.leaf_certificate().unwrap(), leaf);
    }

    #[test]
    fn changed_addresses_and_renewal_threshold_reissue_only_the_leaf() {
        let dir = TestDir::new();
        let clock = Arc::new(TestClock::new(
            SystemClock::default().now_ms() / 1000 * 1000,
        ));
        let identity = TlsIdentity::with_clock(dir.0.join("tls.json"), clock.clone()).unwrap();
        let fingerprint = identity.fingerprint();
        let first_ip: IpAddr = "192.168.1.2".parse().unwrap();
        let second_ip: IpAddr = "::1".parse().unwrap();
        identity.server_config(&[first_ip]).unwrap();
        let first = identity.leaf_certificate().unwrap();
        identity.server_config(&[first_ip, second_ip]).unwrap();
        let second = identity.leaf_certificate().unwrap();
        assert_ne!(first, second);
        identity
            .server_config(&[second_ip, first_ip, first_ip])
            .unwrap();
        assert_eq!(identity.leaf_certificate().unwrap(), second);
        let (_, cert) = parse_x509_certificate(&second).unwrap();
        let ca_der = identity.ca_certificate();
        let (_, ca) = parse_x509_certificate(&ca_der).unwrap();
        cert.verify_signature(Some(ca.public_key())).unwrap();
        assert_eq!(cert.issuer(), ca.subject());
        assert_eq!(
            (cert.validity().not_after.to_datetime() - cert.validity().not_before.to_datetime())
                .whole_days(),
            90
        );
        let names = &cert
            .subject_alternative_name()
            .unwrap()
            .unwrap()
            .value
            .general_names;
        assert_eq!(names.len(), 2);
        assert!(names.contains(&GeneralName::IPAddress(&[192, 168, 1, 2])));
        assert!(names.contains(&GeneralName::IPAddress(
            &std::net::Ipv6Addr::LOCALHOST.octets()
        )));
        clock.advance(60 * 24 * 60 * 60 * 1000 - 1);
        identity.server_config(&[first_ip, second_ip]).unwrap();
        assert_eq!(identity.leaf_certificate().unwrap(), second);
        clock.advance(1);
        identity.server_config(&[first_ip, second_ip]).unwrap();
        assert_ne!(identity.leaf_certificate().unwrap(), second);
        assert_eq!(identity.fingerprint(), fingerprint);
    }

    fn handshake(
        config: ServerConfig,
        ca: CertificateDer<'static>,
        name: &str,
    ) -> Result<(), rustls::Error> {
        let mut roots = RootCertStore::empty();
        roots.add(ca).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        // This custom verifier contains only this instance's pinned CA.
        let verifier =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .unwrap();
        let client_config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let mut client = ClientConnection::new(
            Arc::new(client_config),
            ServerName::try_from(name.to_owned()).unwrap(),
        )?;
        let mut server = ServerConnection::new(Arc::new(config))?;
        for _ in 0..16 {
            let mut outgoing = Vec::new();
            client.write_tls(&mut outgoing).unwrap();
            if !outgoing.is_empty() {
                server.read_tls(&mut outgoing.as_slice()).unwrap();
                server.process_new_packets()?;
            }
            outgoing.clear();
            server.write_tls(&mut outgoing).unwrap();
            if !outgoing.is_empty() {
                client.read_tls(&mut outgoing.as_slice()).unwrap();
                client.process_new_packets()?;
            }
            if !client.is_handshaking() && !server.is_handshaking() {
                client.writer().write_all(b"paired").unwrap();
                outgoing.clear();
                client.write_tls(&mut outgoing).unwrap();
                server.read_tls(&mut outgoing.as_slice()).unwrap();
                server.process_new_packets()?;
                let mut message = [0; 6];
                server.reader().read_exact(&mut message).unwrap();
                assert_eq!(&message, b"paired");
                return Ok(());
            }
        }
        panic!("TLS handshake did not finish");
    }

    #[test]
    fn rustls_handshake_accepts_only_this_ca_and_certified_ips() {
        let dir = TestDir::new();
        let identity = TlsIdentity::open(dir.0.join("one.json")).unwrap();
        let other = TlsIdentity::open(dir.0.join("two.json")).unwrap();
        let addresses = ["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()];
        handshake(
            identity.server_config(&addresses).unwrap(),
            identity.ca_certificate(),
            "127.0.0.1",
        )
        .unwrap();
        handshake(
            identity.server_config(&addresses).unwrap(),
            identity.ca_certificate(),
            "::1",
        )
        .unwrap();
        assert!(handshake(
            identity.server_config(&addresses).unwrap(),
            other.ca_certificate(),
            "127.0.0.1"
        )
        .is_err());
        assert!(handshake(
            identity.server_config(&addresses).unwrap(),
            identity.ca_certificate(),
            "127.0.0.2"
        )
        .is_err());
    }

    #[test]
    fn broken_identity_is_not_replaced_and_failed_rotation_keeps_the_old_leaf() {
        let dir = TestDir::new();
        let path = dir.0.join("tls.json");
        std::fs::write(&path, b"{broken").unwrap();
        assert!(TlsIdentity::open(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{broken");
        std::fs::remove_file(&path).unwrap();
        let identity = TlsIdentity::open(&path).unwrap();
        identity
            .server_config(&["127.0.0.1".parse().unwrap()])
            .unwrap();
        let first = identity.leaf_certificate().unwrap();
        std::fs::rename(&path, dir.0.join("saved.json")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(identity
            .server_config(&["127.0.0.2".parse().unwrap()])
            .is_err());
        assert_eq!(identity.leaf_certificate().unwrap(), first);
    }
}
