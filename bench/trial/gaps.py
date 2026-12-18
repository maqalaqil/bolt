#!/usr/bin/env python3
"""Throwaway: summarize an strace -f -ttt -T file: span per process, where time goes, and the
syscalls that follow the largest gaps."""
import collections, re, sys
rows = []
for line in open(sys.argv[1]):
    m = re.match(r"(\d+)\s+(\d+\.\d+)\s+(.*)", line)
    if m:
        rows.append((int(m[1]), float(m[2]), m[3]))
if not rows:
    print("empty trace"); sys.exit()
t0 = rows[0][1]
span = collections.OrderedDict()
for pid, t, text in rows:
    a, _ = span.get(pid, (t, t)); span[pid] = (a, t)
print("processes/threads (start end ms, relative):")
for pid, (a, b) in span.items():
    first = next(x[2] for x in rows if x[0] == pid)[:70]
    print(f"  {pid} {1000*(a-t0):8.2f} {1000*(b-t0):8.2f}  {first}")
# Time inside syscalls by name (blocking time), per syscall name.
inside = collections.Counter(); count = collections.Counter()
for pid, t, text in rows:
    m = re.match(r"(\w+)\(.*<(\d+\.\d+)>$", text)
    if m:
        inside[m[1]] += float(m[2]); count[m[1]] += 1
print("syscalls: name count total-ms")
for name, total in inside.most_common(15):
    print(f"  {name:20} {count[name]:5} {1000*total:8.2f}")
print("timeline (gaps >= 0.10 ms before a line, and key calls):")
key = re.compile(r"^(accept4|execve|clone3?|vfork|connect|sendmsg|recvmsg|exit_group|wait4|fsync|fdatasync|rename|unlink|rmdir|mkdir|sendfile|copy_file_range|splice)")
prev = t0; shown = 0
for pid, t, text in rows:
    gap = 1000 * (t - prev); prev = t
    if (gap >= 0.10 or key.match(text)) and shown < 160:
        print(f"  {1000*(t-t0):8.2f} +{gap:6.2f} {pid} {text[:150]}"); shown += 1
