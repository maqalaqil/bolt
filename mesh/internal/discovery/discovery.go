// Package discovery exchanges untrusted hints during a short, explicit pairing
// window. A hint is never a credential. Only the normal trust flow can save it.
package discovery

import (
	"context"
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"sort"
	"strings"
	"time"
)

const (
	group       = "239.255.94.43:49443"
	maxDatagram = 96
	maxResults  = 32
	window      = 15 * time.Second
)

type Hint struct {
	Address     string `json:"address"`
	Fingerprint string `json:"fingerprint"`
	Code        string `json:"code"`
}

// The same canonical, copyable string is the entire wire format. Only a
// private IPv4 endpoint and an exact SHA-256 digest are representable.
func ReadCode(code string) (Hint, error) {
	invalid := errors.New("expected a Bolt pairing code with a private IPv4 address, port and full fingerprint")
	if len(code) > maxDatagram {
		return Hint{}, invalid
	}
	payload, ok := strings.CutPrefix(code, "BM1/")
	endpoint, pin, split := strings.Cut(payload, "/")
	if !ok || !split || len(pin) != 64 || strings.ToLower(pin) != pin {
		return Hint{}, invalid
	}
	if _, err := hex.DecodeString(pin); err != nil {
		return Hint{}, invalid
	}
	addr, err := netip.ParseAddrPort(endpoint)
	if err != nil || !addr.Addr().Is4() || !addr.Addr().IsPrivate() || addr.Port() == 0 || addr.String() != endpoint {
		return Hint{}, invalid
	}
	return Hint{Address: endpoint, Fingerprint: pin, Code: code}, nil
}

type local struct {
	iface   net.Interface
	network netip.Prefix
	hint    Hint
}

func interfaces(pin string, port int, ip string) ([]local, error) {
	if port < 1 || port > 65535 {
		return nil, errors.New("invalid Mesh port")
	}
	ifaces, err := net.Interfaces()
	if err != nil {
		return nil, err
	}
	var out []local
	for _, nic := range ifaces {
		if nic.Flags&net.FlagUp == 0 || nic.Flags&(net.FlagPointToPoint|net.FlagLoopback) != 0 {
			continue
		}
		addrs, err := nic.Addrs()
		if err != nil {
			continue
		}
		for _, addr := range addrs {
			prefix, err := netip.ParsePrefix(addr.String())
			if err != nil || !prefix.Addr().Is4() || !prefix.Addr().IsPrivate() || ip != "" && prefix.Addr().String() != ip {
				continue
			}
			endpoint := netip.AddrPortFrom(prefix.Addr(), uint16(port))
			hint, err := ReadCode("BM1/" + endpoint.String() + "/" + pin)
			if err != nil {
				return nil, err
			}
			out = append(out, local{nic, prefix, hint})
		}
	}
	return out, nil
}

// Local only enumerates local interfaces. It never opens a socket or sends a packet.
func Local(pin string, port int, ip string) ([]Hint, error) {
	devices, err := interfaces(pin, port, ip)
	if err != nil {
		return nil, err
	}
	hints := make([]Hint, 0, len(devices))
	for _, d := range devices {
		hints = append(hints, d.hint)
	}
	if ip != "" && len(hints) == 0 {
		return nil, errors.New("choose a private IPv4 address on this device")
	}
	return hints, nil
}

// Nearby opens just the selected interface and never replies to incoming
// packets. It does not start a worker, probe addresses or change the trust store.
func Nearby(ctx context.Context, pin string, port int, ip string) ([]Hint, error) {
	devices, err := interfaces(pin, port, ip)
	if err != nil {
		return nil, err
	}
	if len(devices) != 1 {
		return nil, errors.New("select a single private LAN address with --ip from pair-code")
	}
	d := devices[0]
	dst := net.UDPAddrFromAddrPort(netip.MustParseAddrPort(group))
	conn, err := net.ListenMulticastUDP("udp4", &d.iface, dst)
	if err != nil {
		return nil, fmt.Errorf("nearby devices unavailable, use a pairing code: %w", err)
	}
	defer conn.Close()
	return exchange(ctx, conn, dst, d, window)
}

func exchange(ctx context.Context, conn *net.UDPConn, dst *net.UDPAddr, d local, duration time.Duration) ([]Hint, error) {
	// Keep the window bounded even if the LAN is flooded with malformed packets.
	stop := context.AfterFunc(ctx, func() { conn.Close() })
	defer stop()
	// A cancel closes the socket between any two calls. Report the cancel,
	// not the closed socket.
	fail := func(err error) ([]Hint, error) {
		if ctx.Err() != nil {
			return nil, ctx.Err()
		}
		return nil, err
	}
	end := time.Now().Add(duration)
	next := time.Now()
	// Drain a whole UDP datagram. A truncated ReadFrom on Windows can
	// otherwise terminate discovery on one unrelated oversized packet.
	var packet [65536]byte
	seen := make(map[string]bool)
	results := make([]Hint, 0)
	for count := 0; count < 4096 && len(results) < maxResults && time.Now().Before(end); count++ {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		if !time.Now().Before(next) {
			if err := conn.SetWriteDeadline(end); err != nil {
				return fail(err)
			}
			if _, err := conn.WriteToUDP([]byte(d.hint.Code), dst); err != nil {
				return fail(err)
			}
			next = time.Now().Add(time.Second)
			if next.After(end) {
				next = end
			}
			if err := conn.SetReadDeadline(next); err != nil {
				return fail(err)
			}
		}
		n, from, err := conn.ReadFromUDPAddrPort(packet[:])
		if err != nil {
			if timeout, ok := err.(net.Error); ok && timeout.Timeout() && ctx.Err() == nil {
				continue
			}
			return fail(err)
		}
		if n > maxDatagram {
			continue
		}
		candidate, ok := accept(d, from.Addr().Unmap(), string(packet[:n]))
		if ok && !seen[candidate.Code] {
			results = append(results, candidate)
			seen[candidate.Code] = true
		}
	}
	sort.Slice(results, func(i, j int) bool { return results[i].Code < results[j].Code })
	return results, nil
}

func accept(d local, source netip.Addr, code string) (Hint, bool) {
	if !d.network.Contains(source) || source == d.network.Addr() {
		return Hint{}, false
	}
	hint, err := ReadCode(code)
	if err != nil || hint.Fingerprint == d.hint.Fingerprint {
		return Hint{}, false
	}
	endpoint, _ := netip.ParseAddrPort(hint.Address)
	return hint, endpoint.Addr() == source
}
