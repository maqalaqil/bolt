package trust

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"net/http"
	"slices"
	"time"
)

var errDenied = errors.New("untrusted mesh peer")

func (s *Store) config() *tls.Config {
	return &tls.Config{MinVersion: tls.VersionTLS13, Certificates: []tls.Certificate{s.cert}, SessionTicketsDisabled: true, NextProtos: []string{"http/1.1"}}
}

func remotePin(state *tls.ConnectionState, role x509.ExtKeyUsage) string {
	if state == nil || state.Version != tls.VersionTLS13 || len(state.PeerCertificates) != 1 {
		return ""
	}
	leaf := state.PeerCertificates[0]
	if !validLeaf(leaf) || !slices.Contains(leaf.ExtKeyUsage, role) {
		return ""
	}
	return digest(leaf.Raw)
}

func (s *Store) incoming(state *tls.ConnectionState) (Peer, bool) {
	pin := remotePin(state, x509.ExtKeyUsageClientAuth)
	if pin != "" {
		for _, p := range s.Peers() {
			if p.Fingerprint == pin && len(p.Grants) > 0 {
				return p, true
			}
		}
	}
	return Peer{}, false
}

func (s *Store) ServerTLS() *tls.Config {
	cfg := s.config()
	cfg.ClientAuth = tls.RequireAnyClientCert
	cfg.VerifyConnection = func(state tls.ConnectionState) error {
		if _, ok := s.incoming(&state); !ok {
			return errDenied
		}
		return nil
	}
	return cfg
}

// Authorize must run on every handler invocation, even on a reused TLS
// connection. Dropping a grant immediately blocks future requests.
func (s *Store) Authorize(r *http.Request, grant string) (string, bool) {
	if r != nil {
		if p, ok := s.incoming(r.TLS); ok && slices.Contains(p.Grants, grant) {
			return p.Name, true
		}
	}
	return "", false
}

type scopeKey struct{}

// Scope fixes the permitted destinations for a request and its subrequests.
// A revoked label cannot redirect pending work to a replacement certificate.
func Scope(ctx context.Context, peers []Peer) context.Context {
	pins := make(map[string]string, len(peers))
	for _, p := range peers {
		pins[p.Name] = p.Fingerprint
	}
	return context.WithValue(ctx, scopeKey{}, pins)
}

type transport struct {
	base  *http.Transport
	store *Store
	peer  Peer
}

func (t *transport) active() bool {
	for _, p := range t.store.Peers() {
		if p.Name == t.peer.Name && p.Address == t.peer.Address && p.Fingerprint == t.peer.Fingerprint {
			return true
		}
	}
	return false
}

func (t *transport) RoundTrip(r *http.Request) (*http.Response, error) {
	pins, scoped := r.Context().Value(scopeKey{}).(map[string]string)
	if scoped && pins[t.peer.Name] != t.peer.Fingerprint || r.URL.Scheme != "https" || r.URL.Host != t.peer.Address || r.URL.User != nil || r.URL.Opaque != "" || (r.Host != "" && r.Host != t.peer.Address) || !t.active() {
		if r.Body != nil {
			r.Body.Close()
		}
		return nil, errDenied
	}
	return t.base.RoundTrip(r)
}
func (t *transport) CloseIdleConnections() { t.base.CloseIdleConnections() }

func (s *Store) Client(name string) (*http.Client, error) {
	peers, err := s.List()
	if err != nil {
		return nil, err
	}
	for _, p := range peers {
		if p.Name != name {
			continue
		}
		cfg := s.config()
		// These identities are self-signed. The out-of-band, exact certificate
		// fingerprint replaces the public CA hierarchy and DNS-based identity.
		cfg.InsecureSkipVerify = true
		cfg.VerifyConnection = func(state tls.ConnectionState) error {
			if remotePin(&state, x509.ExtKeyUsageServerAuth) != p.Fingerprint {
				return errDenied
			}
			return nil
		}
		base := &http.Transport{TLSClientConfig: cfg, TLSHandshakeTimeout: 10 * time.Second, IdleConnTimeout: 30 * time.Second, MaxResponseHeaderBytes: 32 << 10}
		return &http.Client{Transport: &transport{base, s, p}, Timeout: 15 * time.Minute, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}, nil
	}
	return nil, errDenied
}
