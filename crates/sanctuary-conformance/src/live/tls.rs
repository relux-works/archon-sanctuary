use super::*;
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, Error, SignatureScheme, StreamOwned,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
};
use std::{
    net::{TcpListener, TcpStream},
    sync::Arc,
};

/// Sanctuary uses ephemeral self-signed server certificates. This fixture
/// checks the handshake signature with rustls/ring while authenticating the
/// server by its fixture-owned loopback listener (not a public endpoint).
#[derive(Debug)]
struct FixtureServerVerifier;
impl ServerCertVerifier for FixtureServerVerifier {
    fn verify_server_cert(
        &self,
        _end: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &fixture_crypto().signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        if dss.scheme != SignatureScheme::ED25519 {
            return Err(Error::General("server did not use Ed25519".into()));
        }
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &fixture_crypto().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}
struct Identity {
    key: rcgen::KeyPair,
    cert: CertificateDer<'static>,
}
impl Identity {
    fn new() -> Result<Self> {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)?;
        let mut params = rcgen::CertificateParams::new(vec!["localhost".into()])?;
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
        let cert = params.self_signed(&key)?.der().clone();
        Ok(Self { key, cert })
    }
}
fn tls_request(
    addr: &str,
    identity: Option<&Identity>,
    version: &'static rustls::SupportedProtocolVersion,
) -> Result<(Value, rustls::ProtocolVersion)> {
    let builder = ClientConfig::builder_with_provider(Arc::new(fixture_crypto()))
        .with_protocol_versions(&[version])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(FixtureServerVerifier));
    let config = if let Some(identity) = identity {
        builder.with_client_auth_cert(
            vec![identity.cert.clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key.serialize_der())),
        )?
    } else {
        builder.with_no_client_auth()
    };
    let socket = TcpStream::connect(addr)?;
    socket.set_read_timeout(Some(SHORT))?;
    socket.set_write_timeout(Some(SHORT))?;
    let mut conn = ClientConnection::new(Arc::new(config), ServerName::try_from("localhost")?)?;
    let mut socket = socket;
    conn.complete_io(&mut socket)?;
    let negotiated = conn
        .protocol_version()
        .context("no negotiated TLS version")?;
    let mut tls = StreamOwned::new(conn, socket);
    send(&mut tls, &json!({"op":"status"}))?;
    let response = read_frame(&mut BufReader::new(tls))?;
    Ok((response, negotiated))
}
pub(super) fn mtls(binary: &Path) -> Result<()> {
    let fixture = Fixture::new()?;
    let allowed = Identity::new()?;
    let denied = Identity::new()?;
    write_private(
        &fixture.home.join("authorized_keys"),
        format!("{}\n", hex::encode(allowed.key.public_key_raw())).as_bytes(),
    )?;
    // Port reservation is loopback-only; the daemon is the only spawned server.
    let reservation = TcpListener::bind("127.0.0.1:0")?;
    let addr = reservation.local_addr()?.to_string();
    drop(reservation);
    let mut daemon = Daemon::start(
        &fixture,
        binary,
        "tls",
        &["--access=remote", "--listen", &addr],
    )?;
    eventually(START, || Ok(TcpStream::connect(&addr).is_ok()))?;
    let (response, version) = tls_request(&addr, Some(&allowed), &rustls::version::TLS13)?;
    ensure!(
        response["code"] == "ok" && version == rustls::ProtocolVersion::TLSv1_3,
        "authorized TLS 1.3 failed"
    );
    ensure!(
        tls_request(&addr, Some(&denied), &rustls::version::TLS13).is_err(),
        "unauthorized Ed25519 client admitted"
    );
    ensure!(
        tls_request(&addr, Some(&allowed), &rustls::version::TLS13)?.0["code"] == "ok",
        "daemon failed after unauthorized client"
    );
    ensure!(
        tls_request(&addr, None, &rustls::version::TLS13).is_err(),
        "anonymous client admitted"
    );
    ensure!(
        tls_request(&addr, Some(&allowed), &rustls::version::TLS13)?.0["code"] == "ok",
        "daemon failed after anonymous client"
    );
    ensure!(
        tls_request(&addr, Some(&allowed), &rustls::version::TLS12).is_err(),
        "TLS 1.2 admitted"
    );
    ensure!(
        tls_request(&addr, Some(&allowed), &rustls::version::TLS13)?.0["code"] == "ok",
        "daemon failed after TLS 1.2 client"
    );
    let identity = fixture.root.path().join("identity.pem");
    write_private(&identity, allowed.key.serialize_pem().as_bytes())?;
    let result = fixture
        .execute(
            binary,
            &[
                "status".into(),
                "--home".into(),
                path(&fixture.home),
                "--remote".into(),
                addr,
                "--identity".into(),
                path(&identity),
                "--timeout=2s".into(),
            ],
            SHORT,
        )?
        .json()?;
    ensure!(
        result["state"]["execution"] == "tls",
        "TLS CLI status mismatch"
    );
    daemon.stop()
}

// SPEC-011 pins the ring/Ed25519 interop suite. PQ negotiation is outside
// these classical Go compatibility vectors. Keep the exception local.
#[allow(deprecated)]
fn fixture_crypto() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}
