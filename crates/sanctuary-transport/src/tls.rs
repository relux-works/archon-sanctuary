//! TLS 1.3-only (`rustls`, zero OpenSSL) mutual Ed25519 authentication
//! (`SPEC-003`, `HS-RSHELL-004`). Client leaf keys are pinned by
//! `<home>/authorized_keys`; certificates are ephemeral 24 h self-signed Ed25519.

use crate::{TransportError, util::coded};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rustls::{
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use std::{path::Path, sync::Arc};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Ed25519 PKCS#8 v1 prefix (RFC 8410): SEQ{INT 0, SEQ{OID 1.3.101.112}, OCTET{OCTET[32]}}.
const PKCS8_ED25519_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];
const ED25519_OID: &str = "1.3.101.112";

/// `ring` provider. rustls 0.23.48 deprecates it only for lacking hybrid
/// post-quantum key exchange; the alternative (`aws-lc-rs`) would add a C
/// toolchain dependency, so the pure-Rust `ring` provider is kept deliberately.
#[allow(deprecated)]
fn ring_provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring_provider())
}

fn tls_err(e: impl std::fmt::Display) -> TransportError {
    TransportError::coded("tls_unavailable", e.to_string())
}

/// Parses `authorized_keys`: OpenSSH `ssh-ed25519 <b64>`, raw 32-byte base64,
/// or 64-hex public keys. Comments/blank lines are skipped; any other line and
/// an empty result fail closed.
pub(crate) fn parse_authorized_keys(raw: &str) -> Result<Vec<[u8; 32]>, TransportError> {
    let mut keys = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 2 && fields[0] == "ssh-ed25519" {
            let blob = STANDARD
                .decode(fields[1])
                .map_err(|_| coded("invalid_authorized_key"))?;
            keys.push(parse_ssh_blob(&blob)?);
            continue;
        }
        let token = fields[0];
        if token.len() == 64
            && let Ok(bytes) = hex::decode(token)
                && let Ok(key) = <[u8; 32]>::try_from(bytes.as_slice()) {
                    keys.push(key);
                    continue;
                }
        if let Ok(bytes) = STANDARD.decode(token) {
            if let Ok(key) = <[u8; 32]>::try_from(bytes.as_slice()) {
                keys.push(key);
                continue;
            }
            if let Ok(key) = parse_ssh_blob(&bytes) {
                keys.push(key);
                continue;
            }
        }
        return Err(coded("invalid_authorized_key"));
    }
    if keys.is_empty() {
        return Err(coded("no_authorized_keys"));
    }
    Ok(keys)
}

fn read_u32(blob: &[u8], at: usize) -> Option<usize> {
    let bytes: [u8; 4] = blob.get(at..at + 4)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(bytes)).ok()
}

fn parse_ssh_blob(blob: &[u8]) -> Result<[u8; 32], TransportError> {
    let bad = || coded("invalid_ssh_blob");
    let klen = read_u32(blob, 0).ok_or_else(bad)?;
    let kind = blob.get(4..4 + klen).ok_or_else(bad)?;
    if kind != b"ssh-ed25519" {
        return Err(coded("invalid_ssh_key_type"));
    }
    let pos = 4 + klen;
    let plen = read_u32(blob, pos).ok_or_else(bad)?;
    if plen != 32 {
        return Err(coded("invalid_ssh_ed25519_length"));
    }
    let key = blob.get(pos + 4..pos + 4 + 32).ok_or_else(bad)?;
    <[u8; 32]>::try_from(key).map_err(|_| bad())
}

/// OpenSSH `authorized_keys` line for an Ed25519 public key.
pub fn format_authorized_key(public: &[u8; 32], comment: &str) -> String {
    let mut blob = Vec::new();
    blob.extend_from_slice(&11u32.to_be_bytes());
    blob.extend_from_slice(b"ssh-ed25519");
    blob.extend_from_slice(&32u32.to_be_bytes());
    blob.extend_from_slice(public);
    let mut line = format!("ssh-ed25519 {}", STANDARD.encode(blob));
    if !comment.is_empty() {
        line.push(' ');
        line.push_str(comment);
    }
    line
}

/// Ed25519 identity held as a zeroized 32-byte seed.
pub(crate) struct Identity {
    seed: Zeroizing<[u8; 32]>,
}

impl Identity {
    pub(crate) fn generate() -> Result<Self, TransportError> {
        use ring::rand::{SecureRandom, SystemRandom};
        let mut seed = Zeroizing::new([0u8; 32]);
        SystemRandom::new()
            .fill(&mut seed[..])
            .map_err(|_| coded("rng_unavailable"))?;
        Ok(Self { seed })
    }

    pub(crate) fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            seed: Zeroizing::new(seed),
        }
    }

    fn pkcs8(&self) -> Zeroizing<Vec<u8>> {
        let mut der = Zeroizing::new(PKCS8_ED25519_PREFIX.to_vec());
        der.extend_from_slice(&self.seed[..]);
        der
    }

    pub(crate) fn public_key(&self) -> Result<[u8; 32], TransportError> {
        use ring::signature::KeyPair;
        let pair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&self.seed[..])
            .map_err(|_| coded("invalid_ed25519_private_key"))?;
        <[u8; 32]>::try_from(pair.public_key().as_ref())
            .map_err(|_| coded("invalid_ed25519_private_key"))
    }

    /// Ephemeral self-signed 24 h Ed25519 certificate + key.
    pub(crate) fn certificate(
        &self,
    ) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>), TransportError> {
        let now = time::OffsetDateTime::now_utc();
        self.certificate_valid(now - time::Duration::hours(1), now + time::Duration::hours(24))
    }

    /// Self-signed Ed25519 certificate with an explicit validity window.
    fn certificate_valid(
        &self,
        not_before: time::OffsetDateTime,
        not_after: time::OffsetDateTime,
    ) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>), TransportError> {
        let der = self.pkcs8();
        let key_der = PrivatePkcs8KeyDer::from(der.to_vec());
        let key_pair = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&key_der, &rcgen::PKCS_ED25519)
            .map_err(tls_err)?;
        let mut params =
            rcgen::CertificateParams::new(vec!["localhost".to_owned()]).map_err(tls_err)?;
        params.not_before = not_before;
        params.not_after = not_after;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "haligward-sanctuary-ed25519");
        let cert = params.self_signed(&key_pair).map_err(tls_err)?;
        Ok((
            cert.der().clone(),
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der.to_vec())),
        ))
    }
}

/// Loads a client identity: PKCS#8 PEM, 32-byte hex seed, or 64-byte hex
/// (Go `ed25519.PrivateKey`: seed || public, public verified).
pub(crate) fn load_identity(path: &Path) -> Result<Identity, TransportError> {
    let raw = Zeroizing::new(
        std::fs::read_to_string(path)
            .map_err(|e| TransportError::coded("identity_unavailable", e.to_string()))?,
    );
    let trimmed = raw.trim();
    if trimmed.starts_with("-----BEGIN") {
        let body: String = trimmed
            .lines()
            .filter(|l| !l.starts_with("-----"))
            .map(str::trim)
            .collect();
        let der = Zeroizing::new(
            STANDARD
                .decode(body)
                .map_err(|_| coded("unsupported_ed25519_identity"))?,
        );
        return seed_from_pkcs8(&der).map(Identity::from_seed);
    }
    if let Ok(bytes) = hex::decode(trimmed) {
        let bytes = Zeroizing::new(bytes);
        if bytes.len() == 32 {
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&bytes);
            return Ok(Identity::from_seed(seed));
        }
        if bytes.len() == 64 {
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&bytes[..32]);
            let identity = Identity::from_seed(seed);
            if identity.public_key()?[..].ct_eq(&bytes[32..]).into() {
                return Ok(identity);
            }
            return Err(coded("invalid_ed25519_private_key"));
        }
    }
    Err(coded("unsupported_ed25519_identity"))
}

/// Extracts the 32-byte seed from an Ed25519 PKCS#8 (v1 or v2) document.
fn seed_from_pkcs8(der: &[u8]) -> Result<[u8; 32], TransportError> {
    let oid = [0x06, 0x03, 0x2b, 0x65, 0x70];
    let oid_at = der
        .windows(oid.len())
        .position(|w| w == oid)
        .ok_or_else(|| coded("unsupported_ed25519_identity"))?;
    let rest = &der[oid_at + oid.len()..];
    let marker = [0x04, 0x22, 0x04, 0x20];
    let at = rest
        .windows(marker.len())
        .position(|w| w == marker)
        .ok_or_else(|| coded("unsupported_ed25519_identity"))?;
    let seed = rest
        .get(at + 4..at + 36)
        .ok_or_else(|| coded("unsupported_ed25519_identity"))?;
    let mut out = [0u8; 32];
    out.copy_from_slice(seed);
    Ok(out)
}

/// Full client-leaf verification: Ed25519 SubjectPublicKey, Ed25519
/// signature algorithm, validity window containing `now_secs`, and a valid
/// self-signature over the exact `tbsCertificate` bytes under the leaf's own
/// key. Returns the pinned-candidate public key only when all checks pass.
pub(crate) fn verify_client_leaf(
    cert: &CertificateDer<'_>,
    now_secs: u64,
) -> Result<[u8; 32], TransportError> {
    let (rest, parsed) = x509_parser::parse_x509_certificate(cert.as_ref())
        .map_err(|_| coded("invalid_client_cert"))?;
    if !rest.is_empty() {
        return Err(coded("invalid_client_cert"));
    }
    let spki = parsed.public_key();
    if spki.algorithm.algorithm.to_id_string() != ED25519_OID
        || parsed.signature_algorithm.algorithm.to_id_string() != ED25519_OID
    {
        return Err(coded("client_key_not_ed25519"));
    }
    let key = <[u8; 32]>::try_from(spki.subject_public_key.data.as_ref())
        .map_err(|_| coded("client_key_not_ed25519"))?;
    let now = i64::try_from(now_secs)
        .ok()
        .and_then(|secs| x509_parser::time::ASN1Time::from_timestamp(secs).ok())
        .ok_or_else(|| coded("client_cert_expired"))?;
    if !parsed.validity().is_valid_at(now) {
        return Err(coded("client_cert_expired"));
    }
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &key)
        .verify(
            parsed.tbs_certificate.as_ref(),
            parsed.signature_value.data.as_ref(),
        )
        .map_err(|_| coded("client_cert_bad_signature"))?;
    Ok(key)
}

fn algorithms() -> WebPkiSupportedAlgorithms {
    ring_provider().signature_verification_algorithms
}

#[derive(Debug)]
struct AuthorizedKeysVerifier {
    keys: Vec<[u8; 32]>,
    subjects: Vec<DistinguishedName>,
}

impl ClientCertVerifier for AuthorizedKeysVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &self.subjects
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let key = verify_client_leaf(end_entity, now.as_secs())
            .map_err(|e| rustls::Error::General(e.code().to_owned()))?;
        // Constant-time comparison against every pinned key (no early exit).
        let mut allowed = subtle::Choice::from(0u8);
        for candidate in &self.keys {
            allowed |= candidate[..].ct_eq(&key[..]);
        }
        if bool::from(allowed) {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(rustls::Error::General("unauthorized_ed25519_key".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("tls12_refused".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &algorithms())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// Server identity is ephemeral and unpinned (Go parity: the client relies on
/// the server pinning its key); the TLS 1.3 handshake signature is still verified.
#[derive(Debug)]
struct EphemeralServerVerifier;

impl ServerCertVerifier for EphemeralServerVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("tls12_refused".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &algorithms())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// Server config for `access_mode == remote`; refuses a missing or empty
/// `authorized_keys`.
pub(crate) fn server_config(authorized_keys: &Path) -> Result<Arc<rustls::ServerConfig>, TransportError> {
    let raw = std::fs::read_to_string(authorized_keys)
        .map_err(|_| coded("authorized_keys_unavailable"))?;
    let keys = parse_authorized_keys(&raw)?;
    let (cert, key) = Identity::generate()?.certificate()?;
    let verifier = Arc::new(AuthorizedKeysVerifier {
        keys,
        subjects: Vec::new(),
    });
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_err)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![cert], key)
        .map_err(tls_err)?;
    Ok(Arc::new(config))
}

pub(crate) fn client_config(identity_path: &Path) -> Result<Arc<rustls::ClientConfig>, TransportError> {
    let identity = load_identity(identity_path)?;
    let (cert, key) = identity.certificate()?;
    let config = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_err)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(EphemeralServerVerifier))
        .with_client_auth_cert(vec![cert], key)
        .map_err(tls_err)?;
    Ok(Arc::new(config))
}

/// Dials a remote host over TLS 1.3 with the client identity.
pub(crate) async fn connect(
    addr: &str,
    identity_path: &Path,
    timeout: std::time::Duration,
) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>, TransportError> {
    let config = client_config(identity_path)?;
    let connector = tokio_rustls::TlsConnector::from(config);
    let fut = async {
        let tcp = tokio::net::TcpStream::connect(addr).await?;
        let name = ServerName::try_from("localhost").map_err(tls_err)?;
        let stream = connector.connect(name, tcp).await?;
        Ok::<_, TransportError>(stream)
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(TransportError::coded("remote_host_unavailable", e.to_string())),
        Err(_) => Err(TransportError::coded("remote_host_unavailable", "tls connect timeout")),
    }
}

/// Writes a fresh Ed25519 identity (64-hex seed||public, mode 0600) and returns
/// its OpenSSH `authorized_keys` line. Test and provisioning helper.
pub fn generate_identity_file(path: &Path) -> Result<String, TransportError> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let identity = Identity::generate()?;
    let public = identity.public_key()?;
    let mut body = Zeroizing::new(hex::encode(&identity.seed[..]));
    body.push_str(&hex::encode(public));
    body.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(body.as_bytes())?;
    file.sync_all()?;
    Ok(format_authorized_key(&public, "sanctuary"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    fn verifier_for(identity: &Identity) -> Result<AuthorizedKeysVerifier, TransportError> {
        Ok(AuthorizedKeysVerifier {
            keys: vec![identity.public_key()?],
            subjects: Vec::new(),
        })
    }

    fn verify(v: &AuthorizedKeysVerifier, der: &[u8]) -> Result<ClientCertVerified, rustls::Error> {
        let cert = CertificateDer::from(der.to_vec());
        v.verify_client_cert(&cert, &[], UnixTime::since_unix_epoch(std::time::Duration::from_secs(now_secs())))
    }

    // Claim: an untouched, in-window certificate of a pinned key is admitted
    // (positive control), while flipping one bit of the X.509 signature
    // BIT STRING (the final DER byte) or of the signed tbsCertificate makes
    // `verify_client_cert` refuse it although the SubjectPublicKey still
    // matches the pinned key.
    #[test]
    fn tampered_signature_or_tbs_refused() -> Result<(), TransportError> {
        let identity = Identity::generate()?;
        let v = verifier_for(&identity)?;
        let (cert, _) = identity.certificate()?;
        assert!(verify(&v, cert.as_ref()).is_ok());

        let mut sig_flip = cert.as_ref().to_vec();
        let last = sig_flip.len() - 1;
        sig_flip[last] ^= 0x01;
        let err = verify(&v, &sig_flip).err().ok_or_else(|| coded("accepted"))?;
        assert_eq!(err, rustls::Error::General("client_cert_bad_signature".into()));

        let cn = b"haligward-sanctuary-ed25519";
        let at = cert
            .as_ref()
            .windows(cn.len())
            .position(|w| w == cn)
            .ok_or_else(|| coded("cn"))?;
        let mut tbs_flip = cert.as_ref().to_vec();
        tbs_flip[at] ^= 0x01;
        let err = verify(&v, &tbs_flip).err().ok_or_else(|| coded("accepted"))?;
        assert_eq!(err, rustls::Error::General("client_cert_bad_signature".into()));
        Ok(())
    }

    // Claim: a correctly self-signed certificate of a pinned key is refused
    // once outside its validity window (expired, and not yet valid).
    #[test]
    fn out_of_window_certificate_refused() -> Result<(), TransportError> {
        let identity = Identity::generate()?;
        let v = verifier_for(&identity)?;
        let now = time::OffsetDateTime::now_utc();
        let (expired, _) = identity
            .certificate_valid(now - time::Duration::hours(48), now - time::Duration::hours(24))?;
        let err = verify(&v, expired.as_ref()).err().ok_or_else(|| coded("accepted"))?;
        assert_eq!(err, rustls::Error::General("client_cert_expired".into()));
        let (future, _) = identity
            .certificate_valid(now + time::Duration::hours(24), now + time::Duration::hours(48))?;
        let err = verify(&v, future.as_ref()).err().ok_or_else(|| coded("accepted"))?;
        assert_eq!(err, rustls::Error::General("client_cert_expired".into()));
        Ok(())
    }

    // Claim: a valid certificate of a key that is not pinned is refused
    // (the signature/validity checks do not replace the pin check).
    #[test]
    fn unpinned_valid_certificate_refused() -> Result<(), TransportError> {
        let pinned = Identity::generate()?;
        let other = Identity::generate()?;
        let v = verifier_for(&pinned)?;
        let (cert, _) = other.certificate()?;
        let err = verify(&v, cert.as_ref()).err().ok_or_else(|| coded("accepted"))?;
        assert_eq!(err, rustls::Error::General("unauthorized_ed25519_key".into()));
        Ok(())
    }
}
