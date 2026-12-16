// Command bolt-mesh runs on each participating host. No sockets before explicit start.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"os"
	"os/signal"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"time"

	"boltrun.dev/mesh/internal/cluster"
	"boltrun.dev/mesh/internal/model"
	"boltrun.dev/mesh/internal/trust"
	"boltrun.dev/mesh/internal/ui"
)

const usage = `Bolt Mesh preview · distributed CPU inference and rootless Linux workers

  bolt-mesh init                            Print this device's fingerprint
  bolt-mesh grant NAME HOST:PORT PIN [status,infer,shard,cache,jobs]
  bolt-mesh revoke NAME                     Remove a paired device
  bolt-mesh peers                           List local trust records
  bolt-mesh status [--on NAME,...]           Query registered workers
  bolt-mesh serve [--listen 127.0.0.1:9443] [--share stories,ID] [--jobs]
  bolt-mesh run --on NAME,... --replicas 4 TEMPLATE
  bolt-mesh models                          List local model IDs
  bolt-mesh import CHECKPOINT TOKENIZER     Import trusted llama2.c v0 files
  bolt-mesh pull NAME MODEL_ID              Copy a model from a permitted worker
  bolt-mesh generate [--model stories] [--on NAME,... | --split NAME] [--tokens 32]
  bolt-mesh api [--port 9401] [--on NAME,... | --split NAME]
  bolt-mesh desktop [--port 0] [--on NAME,... | --split NAME]

Generation reads the prompt from standard input. No implicit remote routing.
--cpus N and --memory N (MiB) set process budgets for serve, generate, api and desktop.
Set BOLT_MESH_HOME to an absolute private directory for an independent identity.`

func main() {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	if err := execute(ctx, os.Args[1:]); err != nil && !errors.Is(err, flag.ErrHelp) {
		fmt.Fprintln(os.Stderr, "bolt-mesh:", err)
		os.Exit(1)
	}
}
func printJSON(v any) error { return json.NewEncoder(os.Stdout).Encode(v) }
func home() (string, error) {
	if dir := os.Getenv("BOLT_MESH_HOME"); dir != "" {
		if !filepath.IsAbs(dir) {
			return "", errors.New("BOLT_MESH_HOME must be absolute")
		}
		return filepath.Clean(dir), nil
	}
	d, e := os.UserConfigDir()
	if e != nil {
		return "", e
	}
	return filepath.Join(d, "BoltMesh"), nil
}
func execute(ctx context.Context, args []string) error {
	if len(args) == 0 || args[0] == "help" || args[0] == "--help" || args[0] == "-h" {
		fmt.Println(usage)
		return nil
	}
	cmd := args[0]
	f := flag.NewFlagSet(cmd, flag.ContinueOnError)
	var on, addr, share, split string
	var cpus, memory, replicas, port, splitAt, tokens int
	var enableJobs, noOpen bool
	name := "stories"
	cpus = 1
	memory = 512
	switch cmd {
	case "generate", "desktop", "api", "run", "status":
		f.StringVar(&on, "on", "", "explicit comma-separated peer list")
	case "serve", "grant", "peers", "revoke", "init", "models", "import", "pull":
	default:
		return fmt.Errorf("unknown command %q, see bolt-mesh help", cmd)
	}
	if cmd == "generate" || cmd == "desktop" || cmd == "api" || cmd == "serve" {
		f.IntVar(&cpus, "cpus", 1, "concurrent CPU slots")
		f.IntVar(&memory, "memory", 512, "memory budget in MiB")
	}
	if cmd == "generate" || cmd == "desktop" || cmd == "api" {
		f.StringVar(&split, "split", "", "upper-layer peer")
		f.IntVar(&splitAt, "at", 0, "first remote layer, 0 for balanced")
	}
	switch cmd {
	case "generate":
		f.StringVar(&name, "model", "stories", "stories or exact model ID")
		f.IntVar(&tokens, "tokens", 32, "maximum generated tokens")
	case "run":
		f.IntVar(&replicas, "replicas", 1, "number of independent jobs")
	case "desktop":
		f.IntVar(&port, "port", 0, "loopback port")
		f.BoolVar(&noOpen, "no-open", false, "print private URL without opening the system browser")
	case "api":
		f.IntVar(&port, "port", 9401, "loopback port")
	case "serve":
		f.StringVar(&addr, "listen", "127.0.0.1:9443", "specific private or loopback IP:port")
		f.StringVar(&share, "share", "", "comma-separated model IDs or stories")
		f.BoolVar(&enableJobs, "jobs", false, "enable Linux job templates")
	}
	if err := f.Parse(args[1:]); err != nil {
		return err
	}
	a := f.Args()
	want := map[string]int{"grant": 3, "revoke": 1, "run": 1, "import": 2, "pull": 2}[cmd]
	if len(a) != want && !(cmd == "grant" && len(a) == 4) {
		return errors.New("wrong argument count, see bolt-mesh help")
	}
	names, err := cluster.Names(on)
	if err != nil {
		return err
	}
	if (split != "" && on != "") || (split == "" && splitAt != 0) || splitAt < 0 {
		return errors.New("choose --on or --split with optional --at")
	}
	if cmd == "run" && len(names) == 0 {
		return errors.New("select job workers with --on")
	}
	dir, err := home()
	if err != nil {
		return err
	}
	var shared []string
	if share != "" {
		shared = strings.Split(share, ",")
	}
	n, err := cluster.Open(cluster.Config{Dir: dir, CPUs: cpus, MemoryMiB: memory, EnableJobs: enableJobs, Share: shared})
	if err != nil {
		return err
	}
	defer n.Close()
	if len(names) > 0 || split != "" || cmd == "pull" || cmd == "status" {
		peers, err := n.Trust.List()
		if err != nil {
			return err
		}
		ctx = trust.Scope(ctx, peers)
	}
	runtime.GOMAXPROCS(cpus)
	router := &cluster.Router{Node: n, Names: names, SplitPeer: split, SplitAt: splitAt}
	switch cmd {
	case "init":
		fmt.Println(n.Trust.Fingerprint())
	case "peers":
		list, e := n.Trust.List()
		if e != nil {
			return e
		}
		return printJSON(list)
	case "grant":
		if a[0] == "local" {
			return errors.New("local is reserved")
		}
		var grants []string
		if len(a) == 4 {
			grants = strings.Split(a[3], ",")
		}
		return n.Trust.Grant(a[0], a[1], a[2], grants)
	case "revoke":
		return n.Trust.Revoke(a[0])
	case "status":
		if len(names) == 0 {
			p, e := n.Trust.List()
			if e != nil {
				return e
			}
			for _, v := range p {
				names = append(names, v.Name)
			}
		}
		return printJSON(n.Probe(ctx, names))
	case "models":
		list, e := n.Cache.List()
		if e != nil {
			return e
		}
		ids := []string{}
		for _, v := range list {
			ids = append(ids, v.ID())
		}
		return printJSON(map[string]any{"stories": cluster.SampleID, "ids": ids})
	case "import":
		for i, path := range a {
			fi, err := os.Lstat(path)
			limit := int64(4 << 30)
			if i == 1 {
				limit = model.MaxTokenizerBytes
			}
			if err != nil || !fi.Mode().IsRegular() || fi.Size() <= 0 || fi.Size() > limit {
				return errors.New("expected regular files up to 4 GiB for weights and 8 MiB for tokenizer")
			}
		}
		w, e := os.Open(a[0])
		if e != nil {
			return e
		}
		defer w.Close()
		t, e := os.Open(a[1])
		if e != nil {
			return e
		}
		defer t.Close()
		cfg, e := model.Inspect(a[0])
		if e != nil {
			return e
		}
		if _, e = model.LoadTokenizer(a[1], cfg.Vocab); e != nil {
			return e
		}
		m, e := n.Cache.Import(w, t)
		if e != nil {
			return e
		}
		fmt.Println(m.ID())
	case "pull":
		m, e := n.Pull(ctx, a[0], cluster.ModelID(a[1]))
		if e != nil {
			return e
		}
		fmt.Println(m.ID())
	case "run":
		results, e := n.Run(ctx, names, a[0], replicas)
		if e != nil {
			return e
		}
		if e = printJSON(results); e != nil {
			return e
		}
		for _, job := range results {
			if job.ExitCode != 0 || job.Error != "" {
				return errors.New("some jobs failed or have unknown outcomes")
			}
		}
	case "generate":
		data, e := io.ReadAll(io.LimitReader(os.Stdin, model.MaxPromptBytes+1))
		if e != nil {
			return e
		}
		reply, e := router.Generate(ctx, cluster.Request{Model: cluster.ModelID(name), Prompt: string(data), MaxTokens: tokens})
		if e != nil {
			return e
		}
		return printJSON(reply)
	case "serve":
		ip, e := netip.ParseAddrPort(addr)
		if e != nil || ip.Addr().Zone() != "" || !(ip.Addr().Unmap().IsLoopback() || ip.Addr().Unmap().IsPrivate()) {
			return errors.New("bind a specific private or loopback IP address and port")
		}
		l, e := net.Listen("tcp", addr)
		if e != nil {
			return e
		}
		defer l.Close()
		server := n.Server(addr)
		fmt.Fprintln(os.Stderr, "Mesh worker", l.Addr(), "pin", n.Trust.Fingerprint())
		return serve(ctx, server, func() error { return server.ServeTLS(l, "", "") })
	case "desktop", "api":
		return ui.Start(ctx, router, port, cmd == "desktop", noOpen)
	}
	return nil
}
func serve(ctx context.Context, s *http.Server, run func() error) error {
	done := make(chan struct{})
	go func() {
		defer close(done)
		<-ctx.Done()
		c, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		if s.Shutdown(c) != nil {
			_ = s.Close()
		}
	}()
	err := run()
	if errors.Is(err, http.ErrServerClosed) {
		<-done
		return nil
	}
	return err
}
