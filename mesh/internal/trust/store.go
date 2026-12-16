// Package trust maintains a private device identity and an explicit, mutually
// pinned peer list. No process listens or attempts discovery when a store opens.
package trust

import (
	"bytes"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math/big"
	"net"
	"net/netip"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

type Peer struct {
	Name        string   `json:"name"`
	Address     string   `json:"address"`
	Fingerprint string   `json:"fingerprint"`
	Grants      []string `json:"grants"`
}

type Store struct {
	dir  string
	cert tls.Certificate
	pin  string
}

type identity struct {
	Certificate []byte `json:"certificate"`
	Seed        []byte `json:"seed"`
}

func digest(der []byte) string {
	sum := sha256.Sum256(der)
	return hex.EncodeToString(sum[:])
}

func newIdentity() (identity, error) {
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		return identity{}, err
	}
	serial, err := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 128))
	if err != nil {
		return identity{}, err
	}
	now := time.Now()
	t := &x509.Certificate{
		SerialNumber: serial.Add(serial, big.NewInt(1)),
		Subject:      pkix.Name{CommonName: "Bolt Mesh device"},
		NotBefore:    now.Add(-5 * time.Minute), NotAfter: now.AddDate(5, 0, 0),
		KeyUsage:    x509.KeyUsageDigitalSignature,
		ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth, x509.ExtKeyUsageServerAuth},
	}
	der, err := x509.CreateCertificate(rand.Reader, t, t, pub, priv)
	return identity{der, priv.Seed()}, err
}

func Open(dir string) (*Store, error) {
	if dir == "" {
		return nil, errors.New("missing mesh state directory")
	}
	root, err := filepath.Abs(dir)
	if err != nil {
		return nil, err
	}
	if err = os.MkdirAll(root, 0700); err != nil {
		return nil, err
	}
	s := &Store{dir: filepath.Join(root, "trust-v1")}
	if err = prepareDir(s.dir); err != nil {
		return nil, err
	}
	release, err := lock(s.dir)
	if err != nil {
		return nil, err
	}
	defer release()
	var id identity
	err = s.read("device.json", &id)
	if errors.Is(err, os.ErrNotExist) {
		// A missing key must never silently transfer existing grants to a new identity.
		if _, e := os.Lstat(filepath.Join(s.dir, "peers.json")); !errors.Is(e, os.ErrNotExist) {
			return nil, errors.New("missing mesh identity for existing peer store")
		}
		id, err = newIdentity()
		if err == nil {
			err = s.write("device.json", id)
		}
	}
	if err != nil {
		return nil, err
	}
	if len(id.Seed) != ed25519.SeedSize {
		return nil, errors.New("invalid device identity")
	}
	key := ed25519.NewKeyFromSeed(id.Seed)
	leaf, err := x509.ParseCertificate(id.Certificate)
	if err != nil {
		return nil, err
	}
	pub, ok := leaf.PublicKey.(ed25519.PublicKey)
	if !ok || !pub.Equal(key.Public()) || !validLeaf(leaf) {
		return nil, errors.New("invalid or expired mesh identity")
	}
	s.pin = digest(id.Certificate)
	s.cert = tls.Certificate{Certificate: [][]byte{id.Certificate}, PrivateKey: key, Leaf: leaf}
	if _, err = s.load(); err != nil {
		return nil, err
	}
	return s, nil
}

func (s *Store) Fingerprint() string { return s.pin }

func (s *Store) read(name string, out any) error {
	path := filepath.Join(s.dir, name)
	info, err := os.Lstat(path)
	if err != nil {
		return err
	}
	if !info.Mode().IsRegular() || !private(info) || info.Size() > 256<<10 {
		return fmt.Errorf("unsafe mesh file %s", name)
	}
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer f.Close()
	opened, err := f.Stat()
	if err != nil || !os.SameFile(info, opened) {
		return errors.New("mesh file changed while opening")
	}
	d := json.NewDecoder(io.LimitReader(f, 256<<10))
	d.DisallowUnknownFields()
	if err = d.Decode(out); err != nil {
		return err
	}
	if d.Decode(new(any)) != io.EOF {
		return errors.New("extra data in mesh file")
	}
	return nil
}

func (s *Store) write(name string, value any) error {
	data, err := json.Marshal(value)
	if err != nil {
		return err
	}
	if len(data) > 256<<10 {
		return errors.New("mesh file too large")
	}
	f, err := os.CreateTemp(s.dir, ".save-*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	if _, err = f.Write(data); err == nil {
		err = f.Sync()
	}
	closeErr := f.Close()
	if err != nil {
		return err
	}
	if closeErr != nil {
		return closeErr
	}
	if err = os.Rename(f.Name(), filepath.Join(s.dir, name)); err != nil {
		return err
	}
	return syncDir(s.dir)
}

var label = regexp.MustCompile("^[A-Za-z0-9][A-Za-z0-9_-]{0,62}$")
var dnsLabel = regexp.MustCompile("^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$")

func validAddress(address string) bool {
	host, port, err := net.SplitHostPort(address)
	if err != nil || host == "" || len(host) > 253 || address != net.JoinHostPort(host, port) {
		return false
	}
	n, err := strconv.ParseUint(port, 10, 16)
	if err != nil || n == 0 || strconv.FormatUint(n, 10) != port {
		return false
	}
	if ip, err := netip.ParseAddr(host); err == nil {
		ip = ip.Unmap()
		return !ip.IsUnspecified() && !ip.IsMulticast() && ip.Zone() == ""
	}
	for _, part := range strings.Split(host, ".") {
		if !dnsLabel.MatchString(part) {
			return false
		}
	}
	return true
}

func (s *Store) validate(peers []Peer) error {
	if len(peers) > 256 {
		return errors.New("too many mesh peers")
	}
	names, pins := map[string]bool{}, map[string]bool{}
	for _, p := range peers {
		if p.Name == "local" || !label.MatchString(p.Name) || names[p.Name] {
			return errors.New("invalid or duplicate peer name")
		}
		if !validAddress(p.Address) {
			return errors.New("expected a DNS host or IP address and port")
		}
		pin, err := hex.DecodeString(p.Fingerprint)
		if err != nil || len(pin) != sha256.Size || p.Fingerprint != strings.ToLower(p.Fingerprint) || p.Fingerprint == s.pin || pins[p.Fingerprint] {
			return errors.New("expected a unique remote SHA-256 certificate fingerprint")
		}
		names[p.Name], pins[p.Fingerprint] = true, true
		seen := map[string]bool{}
		for _, grant := range p.Grants {
			switch grant {
			case "status", "jobs", "infer", "shard", "cache":
			default:
				return errors.New("unknown mesh grant")
			}
			if seen[grant] {
				return errors.New("duplicate mesh grant")
			}
			seen[grant] = true
		}
	}
	return nil
}

func (s *Store) load() ([]Peer, error) {
	var peers []Peer
	err := s.read("peers.json", &peers)
	if errors.Is(err, os.ErrNotExist) {
		return []Peer{}, nil
	}
	if err != nil {
		return nil, err
	}
	if peers == nil {
		return nil, errors.New("invalid peer list")
	}
	if err = s.validate(peers); err != nil {
		return nil, err
	}
	return peers, nil
}

// List reads the current grants, including updates made by another process.
func (s *Store) List() ([]Peer, error) {
	release, err := lock(s.dir)
	if err != nil {
		return nil, err
	}
	defer release()
	return s.load()
}

func (s *Store) Peers() []Peer { peers, _ := s.List(); return peers }

func (s *Store) Grant(name, address, fingerprint string, grants []string) error {
	return s.save(name, address, fingerprint, grants, false)
}

// Pair records a new outgoing destination and cannot modify incoming privileges.
func (s *Store) Pair(name, address, fingerprint string) error {
	return s.save(name, address, fingerprint, nil, true)
}

func (s *Store) save(name, address, fingerprint string, grants []string, createOnly bool) error {
	p := Peer{name, address, strings.ToLower(fingerprint), append([]string{}, grants...)}
	sort.Strings(p.Grants)
	release, err := lock(s.dir)
	if err != nil {
		return err
	}
	defer release()
	peers, err := s.load()
	if err != nil {
		return err
	}
	var updated bool
	for i, old := range peers {
		if old.Name == name {
			if createOnly {
				return errors.New("device already exists")
			}
			if old.Fingerprint != p.Fingerprint {
				return errors.New("revoke the existing identity before replacing it")
			}
			peers[i], updated = p, true
		}
	}
	if !updated {
		peers = append(peers, p)
	}
	if err = s.validate(peers); err != nil {
		return err
	}
	sort.Slice(peers, func(i, j int) bool { return peers[i].Name < peers[j].Name })
	return s.write("peers.json", peers)
}

func (s *Store) Revoke(name string) error { return s.RevokePinned(name, "") }

// RevokePinned compares the selected certificate while holding the store lock.
func (s *Store) RevokePinned(name, pin string) error {
	release, err := lock(s.dir)
	if err != nil {
		return err
	}
	defer release()
	peers, err := s.load()
	if err != nil {
		return err
	}
	for i, p := range peers {
		if p.Name == name {
			if pin != "" && p.Fingerprint != pin {
				return errors.New("device changed, refresh before revoking")
			}
			return s.write("peers.json", append(peers[:i], peers[i+1:]...))
		}
	}
	return errors.New("unknown mesh peer")
}

func validLeaf(cert *x509.Certificate) bool {
	now := time.Now()
	if cert == nil || cert.IsCA || cert.SignatureAlgorithm != x509.PureEd25519 || now.Before(cert.NotBefore) || !now.Before(cert.NotAfter) || cert.KeyUsage&x509.KeyUsageDigitalSignature == 0 || len(cert.UnhandledCriticalExtensions) > 0 {
		return false
	}
	return bytes.Equal(cert.RawSubject, cert.RawIssuer) && cert.CheckSignature(cert.SignatureAlgorithm, cert.RawTBSCertificate, cert.Signature) == nil
}

// PrivateDir creates a dedicated, account-private child directory. Its parent
// must already exist and be trusted. Never pass an arbitrary user directory,
// as the Windows implementation protects the directory's access control list.
func PrivateDir(path string) error { return prepareDir(path) }
