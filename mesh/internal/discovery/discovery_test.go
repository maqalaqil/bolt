package discovery

import (
	"context"
	"errors"
	"net"
	"net/netip"
	"strings"
	"testing"
	"time"
)

func TestPairingCodesAndSameSubnet(t *testing.T) {
	pin := strings.Repeat("ab", 32)
	const address = "192.168.17.23:9443"
	code := "BM1/" + address + "/" + pin
	h, err := ReadCode(code)
	if err != nil || h.Fingerprint != pin || h.Address != address || h.Code != code {
		t.Fatalf("invalid hint: %+v, %v", h, err)
	}
	for _, bad := range []string{"", code + " ", strings.ToUpper(code), code[:len(code)-1], strings.Replace(code, "BM1", "BM2", 1), code + "\x00", strings.Repeat("b", 9999)} {
		if _, err := ReadCode(bad); err == nil {
			t.Errorf("bad code accepted, length %d", len(bad))
		}
	}
	for _, bad := range []string{"127.0.0.1:9443", "example.org:9443", "1.2.3.4:9443", "0.0.0.0:9443", "192.168.1.1:0", "192.168.1.1:65536", "192.168.1.1:00080", "[::ffff:192.168.1.3]:9443", "192.168.1.1:80/more"} {
		if _, err := ReadCode("BM1/" + bad + "/" + pin); err == nil {
			t.Errorf("bad endpoint accepted: %q", bad)
		}
	}
	d := local{network: netip.MustParsePrefix("192.168.17.15/24"), hint: Hint{Fingerprint: strings.Repeat("f", 64)}}
	src := netip.MustParseAddr("192.168.17.23")
	if got, ok := accept(d, src, code); !ok || got != h {
		t.Fatal("rejected valid LAN hint")
	}
	for _, tc := range []struct {
		ip   string
		code string
	}{
		{"192.168.17.24", code},
		{"192.168.17.15", strings.Replace(code, "17.23", "17.15", 1)},
		{"192.168.18.23", strings.Replace(code, "17.23", "18.23", 1)},
		{"192.168.17.23", strings.Replace(code, pin, d.hint.Fingerprint, 1)},
	} {
		if _, ok := accept(d, netip.MustParseAddr(tc.ip), tc.code); ok {
			t.Errorf("accepted untrusted source %s", tc.ip)
		}
	}
}

// Use real UDP sockets on loopback only. No device fingerprint or discovery
// packet from this test ever leaves the test computer.
func TestDiscoveryExchangeAndCancel(t *testing.T) {
	addr := net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)}
	socket := func() *net.UDPConn {
		conn, err := net.ListenUDP("udp4", &addr)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { conn.Close() })
		return conn
	}
	a, b := socket(), socket()
	d := local{network: netip.MustParsePrefix("192.168.17.15/24"), hint: Hint{Code: "BM1/192.168.17.15:9443/" + strings.Repeat("a", 64)}}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan error, 1)
	go func() {
		hints, err := exchange(ctx, a, b.LocalAddr().(*net.UDPAddr), d, window)
		if len(hints) != 0 {
			err = errors.New("accepted loopback spoof")
		}
		done <- err
	}()
	if err := b.SetReadDeadline(time.Now().Add(2 * time.Second)); err != nil {
		t.Fatal(err)
	}
	var packet [512]byte
	n, from, err := b.ReadFromUDP(packet[:])
	if err != nil || string(packet[:n]) != d.hint.Code {
		t.Fatalf("bad advertisement %q: %v", string(packet[:n]), err)
	}
	forged := "BM1/192.168.17.17:9443/" + strings.Repeat("b", 64)
	for _, data := range []string{forged, strings.Repeat("x", 4096)} {
		if _, err = b.WriteToUDP([]byte(data), from); err != nil {
			t.Fatal(err)
		}
	}
	cancel()
	select {
	case err := <-done:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("cancel: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("discovery did not close on cancel")
	}
}

func TestNoDiscoveryWithUnsafeLocalAddress(t *testing.T) {
	for _, ip := range []string{"127.0.0.1", "0.0.0.0", "[::]", "8.8.8.8"} {
		if _, err := Nearby(context.Background(), strings.Repeat("a", 64), 9443, ip); err == nil {
			t.Fatalf("unexpected listener for %s", ip)
		}
	}
}
