#!/usr/bin/env python3
"""Drive the real bqx binary in a pty and save PNG screenshots.

    uv run --with pyte --with pillow scripts/shot.py OUT_DIR STEP...

Each STEP is one of:
    keys:TEXT     send text; {enter} {esc} {tab} {up} {f5} {c-r} {a-1} ... are keys
    wait:SECONDS  let the app run
    until:TEXT    wait (up to 8s) until TEXT is on screen
    shot:NAME     write OUT_DIR/NAME.png and NAME.txt

Options come from the environment: SIZE=160x45, BQX=target/debug/bqx, ARGS="",
BQX_HOME (a scratch directory), LOGIN=1 to let the app use your Google login.
"""
import fcntl, os, pty, re, select, struct, sys, termios, time
import pyte
from PIL import Image, ImageDraw, ImageFont

# The app must not find the login of whoever runs this, unless LOGIN=1 asks for it.
NO_LOGIN = {} if os.environ.get("LOGIN") or "BQX_HOME" not in os.environ else {"HOME": os.environ["BQX_HOME"], "CLOUDSDK_CONFIG": os.environ["BQX_HOME"] + "/none",
                                               "GOOGLE_APPLICATION_CREDENTIALS": os.environ["BQX_HOME"] + "/none.json"}
COLS, ROWS = map(int, os.environ.get("SIZE", "160x45").split("x"))
KEYS = {"enter": "\r", "esc": "\x1b", "tab": "\t", "btab": "\x1b[Z", "up": "\x1b[A", "down": "\x1b[B", "right": "\x1b[C",
        "left": "\x1b[D", "home": "\x1b[H", "end": "\x1b[F", "pgup": "\x1b[5~", "pgdn": "\x1b[6~", "del": "\x1b[3~", "bs": "\x7f",
        "f1": "\x1bOP", "f2": "\x1bOQ", "f3": "\x1bOR", "f4": "\x1bOS", "f5": "\x1b[15~", "f6": "\x1b[17~", "f7": "\x1b[18~",
        "f8": "\x1b[19~", "f9": "\x1b[20~", "c-space": "\x00", "cs-enter": "\x1b[13;6u", "lb": "{", "rb": "}"}
FONTS = [os.path.expanduser("~/Library/Fonts/FiraCodeNerdFontMono-Regular.ttf"), "/System/Library/Fonts/Menlo.ttc",
         "/System/Library/Fonts/Apple Symbols.ttf", "/Library/Fonts/Arial Unicode.ttf", os.path.expanduser("~/Library/Fonts/Arial Unicode.ttf"),
         "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"]
SIZE = 26


def encode(s):
    def key(m):
        k = m.group(1)
        if k in KEYS:
            return KEYS[k]
        if k.startswith("c-"):
            return chr(ord(k[2]) & 0x1F)
        if k.startswith("a-"):
            arrows = {"up": "\x1b[1;3A", "down": "\x1b[1;3B", "right": "\x1b[1;3C", "left": "\x1b[1;3D"}
            if k[2:] in arrows:
                return arrows[k[2:]]
            return "\x1b" + KEYS.get(k[2:], k[2:])
        return m.group(0)
    return re.sub(r"\{([^{}]+)\}", key, s)


class App:
    def __init__(self):
        self.screen = pyte.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.environ.update(TERM="xterm-256color", COLORTERM="truecolor", **NO_LOGIN)
            exe = os.environ.get("BQX", "target/debug/bqx")
            os.execv(exe, [exe, *os.environ.get("ARGS", "").split()])
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))

    def pump(self, secs):
        end = time.time() + secs
        while (left := end - time.time()) > 0:
            if not select.select([self.fd], [], [], left)[0]:
                return True
            try:
                data = os.read(self.fd, 1 << 16)
            except OSError:
                return False
            if b"\x1b[c" in data:
                os.write(self.fd, b"\x1b[?62c")
            # pyte does not know the kitty keyboard or synchronised-output codes.
            self.stream.feed(re.sub(rb"\x1b\[[<>=?]\d*u|\x1b\[\?2026[hl]", b"", data))
        return True

    def text(self):
        return "\n".join(l.rstrip() for l in self.screen.display)

    def until(self, want):
        end = time.time() + 8
        while want not in self.text():
            if time.time() > end or not self.pump(0.1):
                print(f"!! never saw {want!r}")
                return


def render(screen, path):
    COLS, ROWS = screen.columns, screen.lines
    fonts = [ImageFont.truetype(f, SIZE) for f in FONTS if os.path.exists(f)]
    blank = [bytes(f.getmask("\U0010fffe")) for f in fonts]
    cw, ch = round(fonts[0].getlength("M")), round(SIZE * 1.32)
    img = Image.new("RGB", (cw * COLS, ch * ROWS))
    d = ImageDraw.Draw(img)
    cache = {}

    def font(c):
        if c not in cache:
            cache[c] = next((f for f, b in zip(fonts, blank) if bytes(f.getmask(c)) != b), fonts[0])
        return cache[c]

    named = {"default": "000000", "black": "000000", "white": "ffffff"}
    rgb = lambda v, dflt: "#" + (dflt if v == "default" else named.get(v, v))
    for y in range(ROWS):
        for x in range(COLS):
            c = screen.buffer[y][x]
            fg, bg = rgb(c.fg, "ffffff"), rgb(c.bg, "000000")
            if c.reverse:
                fg, bg = bg, fg
            X, Y = x * cw, y * ch
            d.rectangle((X, Y, X + cw - 1, Y + ch - 1), fill=bg)
    for y in range(ROWS):
        for x in range(COLS):
            c = screen.buffer[y][x]
            fg = rgb(c.fg, "ffffff")
            X, Y = x * cw, y * ch
            blocks = {"█": (0, 0, 8, 8), "▌": (0, 0, 4, 8), "▐": (4, 0, 8, 8), "▀": (0, 0, 8, 4), "▄": (0, 4, 8, 8), "▔": (0, 0, 8, 1), "▎": (0, 0, 2, 8),
                      "▏": (0, 0, 1, 8), "▍": (0, 0, 3, 8), "▋": (0, 0, 5, 8), "▊": (0, 0, 6, 8), "▉": (0, 0, 7, 8)}
            if c.data in blocks:
                a, b, e, f = blocks[c.data]
                d.rectangle((X + cw * a / 8, Y + ch * b / 8, X + cw * e / 8 - 1, Y + ch * f / 8 - 1), fill=fg)
            elif c.data.strip():
                d.text((X, Y + 3), c.data, font=font(c.data), fill=fg, stroke_width=1 if c.bold and c.data.isascii() else 0, stroke_fill=fg)
            if c.underscore:
                d.line((X, Y + ch - 3, X + cw, Y + ch - 3), fill=fg, width=2)
    if not screen.cursor.hidden:
        X, Y = screen.cursor.x * cw, screen.cursor.y * ch
        d.rectangle((X, Y, X + 3, Y + ch - 1), fill="#ffffff")
    img.save(path)


def main():
    if "BQX_HOME" not in os.environ:
        sys.exit("Set BQX_HOME to a scratch directory first")
    out, steps = sys.argv[1], sys.argv[2:]
    os.makedirs(out, exist_ok=True)
    app = App()
    app.pump(0.6)
    for s in steps:
        op, _, arg = s.partition(":")
        if op == "keys":
            # Send key by key so escape sequences are never merged.
            for part in re.findall(r"\{[^{}]+\}|[^{]", arg):
                os.write(app.fd, encode(part).encode())
                app.pump(0.012)
            app.pump(0.15)
        elif op == "wait":
            app.pump(float(arg))
        elif op in ("click", "rclick", "hover"):
            x, y = (int(v) + 1 for v in arg.split(","))
            b = {"click": 0, "rclick": 2, "hover": 35}[op]
            os.write(app.fd, f"\x1b[<{b};{x};{y}M".encode())
            if op != "hover":
                os.write(app.fd, f"\x1b[<{b};{x};{y}m".encode())
            app.pump(0.15)
        elif op == "until":
            app.until(arg)
        elif op == "shot":
            render(app.screen, f"{out}/{arg}.png")
            open(f"{out}/{arg}.txt", "w").write(app.text())
    try:
        os.write(app.fd, b"\x11")
    except OSError:
        pass  # the scenario already quit
    app.pump(0.5)


if __name__ == "__main__":
    main()
