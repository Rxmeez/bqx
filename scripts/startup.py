#!/usr/bin/env python3
"""Median time from exec to the first complete frame, resident memory after a
second, and the time to quit. Set BQX_HOME to a scratch directory.

    scripts/startup.py target/release/bqx [ARGS]

RUNS=15 changes how often. OSC11=never, or a delay in ms, says how the terminal
answers when it is asked for its background colour (default 1). LOGIN=1 lets the
app use your Google login, which it does not see otherwise.
"""
import fcntl, os, pty, select, statistics, struct, subprocess, sys, termios, time

if "BQX_HOME" not in os.environ:
    sys.exit("Set BQX_HOME to a scratch directory first")
# The app must not find the login of whoever runs this, unless LOGIN=1 asks for it.
NO_LOGIN = {} if os.environ.get("LOGIN") else {"HOME": os.environ["BQX_HOME"], "CLOUDSDK_CONFIG": os.environ["BQX_HOME"] + "/none",
                                               "GOOGLE_APPLICATION_CREDENTIALS": os.environ["BQX_HOME"] + "/none.json"}
RUNS, OSC11 = int(os.environ.get("RUNS", "15")), os.environ.get("OSC11", "1")
FRAME = b"\x1b[?2026l"  # end of a synchronized update
first, rss, quit = [], [], []


def pump(fd, until, secs):
    """Plays the terminal until `until(bytes so far)`; the time it took, or None."""
    buf, t, answer = b"", time.perf_counter(), None
    while (now := time.perf_counter()) - t < secs:
        if answer and now >= answer:
            os.write(fd, b"\x1b]11;rgb:1010/1212/1818\x1b\\")
            answer = None
        if select.select([fd], [], [], 0.001 if answer else 0.02)[0]:
            try:
                new = os.read(fd, 1 << 16)
            except OSError:
                new = b""
            if not new:
                return time.perf_counter() - t
            if b"\x1b]11;?" in new and OSC11 != "never":
                answer = time.perf_counter() + float(OSC11) / 1000
            buf += new
        if until(buf):
            return time.perf_counter() - t
    return None


for _ in range(RUNS):
    pid, fd = pty.fork()
    if pid == 0:
        os.environ.update(TERM="xterm-256color", COLORTERM="truecolor", **NO_LOGIN)
        os.execv(sys.argv[1], sys.argv[1:])
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 45, 160, 0, 0))
    took = pump(fd, lambda b: FRAME in b, 3)
    if took is None:
        sys.exit("No frame within 3 s")
    first.append(took * 1000)
    pump(fd, lambda b: False, 1)
    rss.append(int(subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout or 0) / 1024)
    os.write(fd, b"\x11")
    quit.append((pump(fd, lambda b: False, 3) or 3) * 1000)
    # Closing comes first: a dying process waits until its output was taken.
    os.close(fd)
    os.waitpid(pid, 0)
m = statistics.median
print(f"first frame: median {m(first):.1f} ms, max {max(first):.1f} ms; rss {m(rss):.0f} MB; quit: median {m(quit):.0f} ms")
