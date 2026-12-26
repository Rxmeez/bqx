#!/usr/bin/env python3
"""Median time from exec to the first painted frame, and resident memory."""
import os, pty, select, statistics, subprocess, sys, time, fcntl, termios, struct
ts = []
for _ in range(15):
    t = time.perf_counter(); pid, fd = pty.fork()
    if pid == 0: os.execv(sys.argv[1], [sys.argv[1]])
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 45, 160, 0, 0))
    buf = b""
    while b"EXPLORER" not in buf and time.perf_counter() - t < 3:
        if select.select([fd], [], [], .05)[0]: buf += os.read(fd, 65536)
    ts.append((time.perf_counter() - t) * 1000)
    rss = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    os.write(fd, b"\x11"); time.sleep(.1)
    try: os.kill(pid, 15)
    except ProcessLookupError: pass
    os.close(fd); os.waitpid(pid, 0)
print(f"first frame: median {statistics.median(ts):.0f} ms, max {max(ts):.0f} ms; rss {int(rss)//1024} MB")
