package main

import (
	"context"
	"errors"
	"flag"
	"net/netip"
	"strings"

	"boltrun.dev/mesh/internal/discovery"
	"boltrun.dev/mesh/internal/trust"
)

func pairingCommand(ctx context.Context, args []string) error {
	if args[0] == "pair-code" && len(args) == 3 && args[1] == "--read" {
		hint, err := discovery.ReadCode(strings.TrimSpace(args[2]))
		if err != nil {
			return err
		}
		return printJSON(hint)
	}
	flags := flag.NewFlagSet(args[0], flag.ContinueOnError)
	port := flags.Int("port", 9443, "Mesh worker TCP port")
	ip := flags.String("ip", "", "a private IPv4 address on this device")
	if err := flags.Parse(args[1:]); err != nil {
		return err
	}
	if args[0] == "pair-code" && flags.NArg() == 1 && flags.NFlag() == 0 {
		addr, err := netip.ParseAddrPort(flags.Arg(0))
		if err != nil {
			return errors.New("expected a private IPv4 address and port")
		}
		*ip, *port = addr.Addr().String(), int(addr.Port())
	} else if flags.NArg() != 0 {
		return errors.New("unexpected pairing arguments")
	}
	dir, err := home()
	if err != nil {
		return err
	}
	store, err := trust.Open(dir)
	if err != nil {
		return err
	}
	var hints []discovery.Hint
	if args[0] == "nearby" {
		hints, err = discovery.Nearby(ctx, store.Fingerprint(), *port, *ip)
	} else {
		hints, err = discovery.Local(store.Fingerprint(), *port, *ip)
	}
	if err != nil {
		return err
	}
	return printJSON(hints)
}
