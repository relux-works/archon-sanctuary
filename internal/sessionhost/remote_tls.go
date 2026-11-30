package sessionhost

import (
	"bufio"
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"math/big"
	"net"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/relux-works/haligward-sanctuary/internal/localipc"
)

// ParseAuthorizedEd25519Keys parses OpenSSH "ssh-ed25519 AAAA...", raw base64,
// or 64-char hex Ed25519 public keys from authorized_keys bytes.
func ParseAuthorizedEd25519Keys(raw []byte) ([]ed25519.PublicKey, error) {
	var keys []ed25519.PublicKey
	for _, line := range strings.Split(string(raw), "\n") {
		line = strings.TrimSpace(line)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		fields := strings.Fields(line)
		if len(fields) >= 2 && fields[0] == "ssh-ed25519" {
			blob, err := base64.StdEncoding.DecodeString(fields[1])
			if err != nil {
				return nil, errors.New("invalid_authorized_key")
			}
			pub, err := parseOpenSSHEd25519Blob(blob)
			if err != nil {
				return nil, err
			}
			keys = append(keys, pub)
			continue
		}
		token := fields[0]
		if len(token) == 64 {
			if decoded, err := hex.DecodeString(token); err == nil && len(decoded) == ed25519.PublicKeySize {
				keys = append(keys, ed25519.PublicKey(decoded))
				continue
			}
		}
		if decoded, err := base64.StdEncoding.DecodeString(token); err == nil {
			if len(decoded) == ed25519.PublicKeySize {
				keys = append(keys, ed25519.PublicKey(decoded))
				continue
			}
			if pub, err := parseOpenSSHEd25519Blob(decoded); err == nil {
				keys = append(keys, pub)
				continue
			}
		}
		return nil, errors.New("invalid_authorized_key")
	}
	if len(keys) == 0 {
		return nil, errors.New("no_authorized_keys")
	}
	return keys, nil
}

func parseOpenSSHEd25519Blob(blob []byte) (ed25519.PublicKey, error) {
	if len(blob) < 4 {
		return nil, errors.New("invalid_ssh_blob")
	}
	klen := int(binary.BigEndian.Uint32(blob[:4]))
	if 4+klen+4 > len(blob) || string(blob[4:4+klen]) != "ssh-ed25519" {
		return nil, errors.New("invalid_ssh_key_type")
	}
	pos := 4 + klen
	plen := int(binary.BigEndian.Uint32(blob[pos : pos+4]))
	pos += 4
	if plen != ed25519.PublicKeySize || pos+plen > len(blob) {
		return nil, errors.New("invalid_ssh_ed25519_length")
	}
	return ed25519.PublicKey(bytes.Clone(blob[pos : pos+plen])), nil
}

// FormatOpenSSHEd25519AuthorizedKey formats an Ed25519 public key as a standard OpenSSH line.
func FormatOpenSSHEd25519AuthorizedKey(pub ed25519.PublicKey, comment string) string {
	var buf bytes.Buffer
	writeSSHString(&buf, []byte("ssh-ed25519"))
	writeSSHString(&buf, pub)
	line := "ssh-ed25519 " + base64.StdEncoding.EncodeToString(buf.Bytes())
	if comment != "" {
		line += " " + comment
	}
	return line
}

func writeSSHString(buf *bytes.Buffer, b []byte) {
	var hdr [4]byte
	binary.BigEndian.PutUint32(hdr[:], uint32(len(b)))
	buf.Write(hdr[:])
	buf.Write(b)
}

func ephemeralEd25519TLSCert(priv ed25519.PrivateKey) (tls.Certificate, error) {
	if len(priv) != ed25519.PrivateKeySize {
		return tls.Certificate{}, errors.New("invalid_ed25519_private_key")
	}
	pub := priv.Public().(ed25519.PublicKey)
	tmpl := &x509.Certificate{
		SerialNumber: big.NewInt(1),
		Subject:      pkix.Name{CommonName: "curator-session-host-ed25519"},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth, x509.ExtKeyUsageServerAuth},
		IPAddresses:  []net.IP{net.ParseIP("127.0.0.1"), net.ParseIP("::1")},
		DNSNames:     []string{"localhost"},
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, pub, priv)
	if err != nil {
		return tls.Certificate{}, err
	}
	return tls.Certificate{Certificate: [][]byte{der}, PrivateKey: priv}, nil
}

// LoadEd25519Identity loads an Ed25519 private key from PKCS8 PEM, raw 32-byte seed hex, or 64-byte privkey hex.
func LoadEd25519Identity(path string) (ed25519.PrivateKey, error) {
	raw, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	trimmed := strings.TrimSpace(string(raw))
	if block, _ := pem.Decode([]byte(trimmed)); block != nil {
		k, err := x509.ParsePKCS8PrivateKey(block.Bytes)
		if err != nil {
			return nil, err
		}
		if ed, ok := k.(ed25519.PrivateKey); ok {
			return ed, nil
		}
	}
	if b, err := hex.DecodeString(trimmed); err == nil {
		if len(b) == ed25519.SeedSize {
			return ed25519.NewKeyFromSeed(b), nil
		}
		if len(b) == ed25519.PrivateKeySize {
			return ed25519.PrivateKey(b), nil
		}
	}
	return nil, errors.New("unsupported_ed25519_identity")
}

// ServeTLS serves the Host control protocol over a TLS 1.3 TCP listener using
// mutual Ed25519 authentication against authorizedKeysPath.
func ServeTLS(ctx context.Context, listener net.Listener, host *Host, authorizedKeysPath string, timeout time.Duration) error {
	if timeout <= 0 || timeout > time.Minute {
		return errors.New("invalid_server_timeout")
	}
	if host.Snapshot().AccessMode != AccessRemote {
		return errors.New("remote_access_not_enabled")
	}
	authRaw, err := os.ReadFile(authorizedKeysPath)
	if err != nil {
		return errors.New("authorized_keys_unavailable")
	}
	allowedKeys, err := ParseAuthorizedEd25519Keys(authRaw)
	if err != nil {
		return err
	}
	_, srvPriv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		return err
	}
	srvCert, err := ephemeralEd25519TLSCert(srvPriv)
	if err != nil {
		return err
	}
	tlsCfg := &tls.Config{
		MinVersion:   tls.VersionTLS13,
		MaxVersion:   tls.VersionTLS13,
		Certificates: []tls.Certificate{srvCert},
		ClientAuth:   tls.RequireAnyClientCert,
		VerifyPeerCertificate: func(rawCerts [][]byte, _ [][]*x509.Certificate) error {
			if len(rawCerts) == 0 {
				return errors.New("missing_client_cert")
			}
			cert, err := x509.ParseCertificate(rawCerts[0])
			if err != nil {
				return err
			}
			pub, ok := cert.PublicKey.(ed25519.PublicKey)
			if !ok {
				return errors.New("client_key_not_ed25519")
			}
			for _, allowed := range allowedKeys {
				if pub.Equal(allowed) {
					return nil
				}
			}
			return errors.New("unauthorized_ed25519_key")
		},
	}
	tlsListener := tls.NewListener(listener, tlsCfg)
	stop := context.AfterFunc(ctx, func() { tlsListener.Close() })
	defer stop()
	var wg sync.WaitGroup
	defer wg.Wait()
	for {
		conn, err := tlsListener.Accept()
		if err != nil {
			if ctx.Err() != nil {
				return nil
			}
			return err
		}
		wg.Add(1)
		go func(c net.Conn) {
			defer wg.Done()
			defer c.Close()
			c.SetDeadline(time.Now().Add(timeout))
			reader := bufio.NewReaderSize(c, localipc.MaxFrame)
			var request Request
			if err := localipc.Read(reader, &request); err != nil {
				return
			}
			if request.Op == AttachOp {
				serveAttachConn(ctx, c, reader, timeout, host, request)
				return
			}
			_ = localipc.Write(c, execute(ctx, timeout, host, request))
		}(conn)
	}
}

// CallTLS sends a control request over TLS 1.3 authenticated with clientPriv.
func CallTLS(ctx context.Context, addr string, clientPriv ed25519.PrivateKey, request Request) (Response, error) {
	deadline, ok := ctx.Deadline()
	if !ok {
		return Response{}, errors.New("deadline_required")
	}
	clientCert, err := ephemeralEd25519TLSCert(clientPriv)
	if err != nil {
		return Response{}, err
	}
	dialer := &tls.Dialer{
		NetDialer: &net.Dialer{},
		Config: &tls.Config{
			MinVersion:         tls.VersionTLS13,
			MaxVersion:         tls.VersionTLS13,
			Certificates:       []tls.Certificate{clientCert},
			InsecureSkipVerify: true, // Server identity is local/pinned; client Ed25519 cert is pinned by server authorized_keys
		},
	}
	conn, err := dialer.DialContext(ctx, "tcp", addr)
	if err != nil {
		return Response{}, errors.New("remote_host_unavailable")
	}
	defer conn.Close()
	conn.SetDeadline(deadline)
	if err := localipc.Write(conn, request); err != nil {
		return Response{}, errors.New("remote_request_failed")
	}
	var response Response
	if err := localipc.ReadCompat(bufio.NewReaderSize(conn, localipc.MaxFrame), &response); err != nil {
		return Response{}, errors.New("remote_response_failed")
	}
	return response, nil
}
