"""Throwaway measurement: starts of images with 1, 4 and 7 layers.

starts.py ROUNDS BLOCK IMAGE... ; BIN has bolt-{BASE,COPY,GROUPED,BRANCH}. Each round runs one
short block per engine, and the order rotates. BASE, COPY and GROUPED share a store with one
tree per image, BRANCH has shared layers. Every sample is kept.
"""
import math, os, random, statistics as st, subprocess, sys, tempfile, time

ROUNDS, BLOCK, IMAGES = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3:]
BIN = os.environ["BIN"]
work = tempfile.mkdtemp(prefix="starts-", dir=os.environ["HOME"])
quiet = dict(stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
loud = dict(stdout=subprocess.DEVNULL, check=True)  # A failed pull must say why.
engines = {}
for name in ("BASE", "COPY", "GROUPED", "BRANCH"):
    store = work + "/" + ("BASE" if name == "COPY" else name)
    engines[name] = ([f"{BIN}/bolt-{name}", "run", "--rm", "--pull", "never"], {**os.environ, "BOLT_HOME": store}, BLOCK)
for image in IMAGES:
    for name in ("BASE", "GROUPED", "BRANCH"):
        subprocess.run([f"{BIN}/bolt-{name}", "pull", image], env=engines[name][1], **loud)
# Layered stores link each image's layers into one tree in the background; measure that state.
lists = []
for _ in range(600):
    lists = [os.path.join(work, n, "images", f) for n in ("BASE", "GROUPED", "BRANCH") if os.path.isdir(os.path.join(work, n, "images")) for f in os.listdir(os.path.join(work, n, "images")) if f.endswith(".stack")]
    if all(open(f).readline().startswith("view ") for f in lists):
        break
    time.sleep(0.1)
print("flat trees ready:", sum(open(f).readline().startswith("view ") for f in lists), "of", len(lists), "layer lists")
for name, socket in (("docker", "/var/run/docker.sock"), ("kiri", os.environ.get("KIRI", ""))):
    if socket:
        for image in IMAGES:
            subprocess.run(["docker", "-H", "unix://" + socket, "pull", image], **loud)
        engines[name] = (["docker", "-H", "unix://" + socket, "run", "--rm", "--network", "none", "--pull", "never"], dict(os.environ), 3)


def pct(values, p):
    values = sorted(values)
    return values[max(0, math.ceil(len(values) * p) - 1)]


def paired(a, b):
    """Median over the rounds of the difference of medians, with a 95 % bootstrap interval."""
    rows = [st.median(x) - st.median(y) for x, y in zip(a, b)]
    draws = sorted(st.median(random.choices(rows, k=len(rows))) for _ in range(2000))
    return st.median(rows), draws[50], draws[1949]


random.seed(1)
print(f"cpus {os.cpu_count()}, kernel {os.uname().release}, {os.uname().machine}, {ROUNDS} rounds of {BLOCK} starts (3 for docker and kiri)")
for image in IMAGES:
    blocks = {name: [] for name in engines}
    names = list(engines)
    for turn in range(ROUNDS + 2):  # The first two rounds only warm up.
        order = names[turn % len(names):] + names[: turn % len(names)]
        if turn // len(names) % 2:
            order.reverse()
        for name in order:
            command, env, count = engines[name]
            block = []
            for _ in range(count):
                start = time.perf_counter_ns()
                subprocess.run(command + [image, "/bin/true"], env=env, **quiet)
                block.append((time.perf_counter_ns() - start) / 1e6)
            if turn > 1:
                blocks[name].append(block)
    flat = {name: [x for block in b for x in block] for name, b in blocks.items()}
    base = pct(flat["BASE"], 0.5)
    print(f"\n{image}\nengine | starts | median | p95 | p99 | max | paired difference to BASE [95 % interval]")
    for name, v in flat.items():
        text = ""
        if name in ("COPY", "GROUPED", "BRANCH"):
            d, low, high = paired(blocks[name], blocks["BASE"])
            text = f"{d:+.3f} ms = {100 * d / base:+.1f} % [{100 * low / base:+.1f}, {100 * high / base:+.1f}]"
        print(f"{name} | {len(v)} | {pct(v, .5):.3f} | {pct(v, .95):.3f} | {pct(v, .99):.3f} | {max(v):.3f} | {text}")
    d, low, high = paired(blocks["BRANCH"], blocks["GROUPED"])
    print(f"BRANCH to GROUPED: {d:+.3f} ms = {100 * d / pct(flat['GROUPED'], .5):+.1f} % [{100 * low / base:+.1f}, {100 * high / base:+.1f}]")
    gap = [100 * abs(pct(flat["COPY"], p) / pct(flat["BASE"], p) - 1) for p in (.5, .99)]
    print(f"CONTROL {image}: median {gap[0]:.1f} %, p99 {gap[1]:.1f} % -> {'usable' if gap[0] <= 5 and gap[1] <= 15 else 'NOT USABLE'}")
