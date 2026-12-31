// Draws a recording of bqx (see src/app/e2e/film.rs) as sharp at any zoom.
// Everything is a function of the time it is asked for, so seeking works.
(function () {
  const CW = 12, CH = 24, FONT = "FiraCode Nerd Font Mono";
  const LINES = { "─": "lr", "│": "ud", "┌": "rd", "┐": "ld", "└": "ru", "┘": "lu", "├": "udr", "┤": "udl", "┬": "lrd", "┴": "lru", "┼": "lrud", "━": "LR", "┃": "UD" };
  const ARCS = { "╭": [1, 1], "╮": [-1, 1], "╰": [1, -1], "╯": [-1, -1] };
  class Player {
    constructor(rec) {
      this.rec = rec;
      this.styles = rec.styles.map((s) => {
        const [fg, bg, f = ""] = s.split(" ");
        return { fg, bg, b: f.includes("b"), i: f.includes("i"), u: f.includes("u") };
      });
      this.reset();
    }
    reset() { this.at = -1; this.rows = []; this.cur = null; }
    seek(t) {
      const f = this.rec.frames;
      if (this.at >= 0 && f[this.at].t > t + 1e-6) this.reset();
      while (this.at + 1 < f.length && (this.at < 0 || f[this.at + 1].t <= t + 1e-6)) {
        const n = f[++this.at];
        for (const y in n.rows) this.rows[y] = n.rows[y];
        this.cur = n.cur;
      }
    }
  }
  // cam: {x, y} the cell in the middle, z the zoom. Never looks past an edge.
  function draw(ctx, p, cam, rings) {
    const W = ctx.canvas.width, H = ctx.canvas.height, gw = p.rec.w * CW, gh = p.rec.h * CH;
    const z = (W / gw) * cam.z;
    const hold = (c, size, view) => (size <= view ? (view - size) / 2 : Math.min(0, Math.max(view - size, view / 2 - c)));
    const pad = (cam.pad || 0) * CW * z;
    const ox = pad + hold(cam.x * CW * z, gw * z, W), oy = pad + hold(cam.y * CH * z, gh * z, H);
    const X = (c) => Math.round(ox + c * CW * z), Y = (r) => Math.round(oy + r * CH * z);
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.fillStyle = p.styles.length ? p.styles[0].bg : "#111";
    ctx.fillRect(0, 0, W, H);
    ctx.textBaseline = "alphabetic";
    let font = "";
    for (let y = 0; y < p.rec.h; y++) {
      const y0 = Y(y), y1 = Y(y + 1);
      if (y1 < 0 || y0 > H || !p.rows[y]) continue;
      for (const [x, si, text] of p.rows[y]) {
        const chars = [...text], s = p.styles[si];
        ctx.fillStyle = s.bg;
        ctx.fillRect(X(x), y0, X(x + chars.length) - X(x), y1 - y0);
      }
      for (const [x, si, text] of p.rows[y]) {
        const s = p.styles[si];
        let c = x;
        for (const ch of text) {
          const x0 = X(c), x1 = X(c + 1);
          c++;
          if (ch === " " || x1 < 0 || x0 > W) continue;
          ctx.fillStyle = s.fg;
          if (glyph(ctx, ch, x0, y0, x1 - x0, y1 - y0, s.fg, z)) continue;
          const want = `${s.i ? "italic " : ""}${s.b ? "700" : "400"} ${20 * z}px "${FONT}"`;
          if (want !== font) ctx.font = font = want;
          ctx.fillText(ch, ox + (c - 1) * CW * z, oy + (y * CH + 18) * z);
        }
        if (s.u) ctx.fillRect(X(x), y1 - Math.ceil(2 * z), X(x + [...text].length) - X(x), Math.ceil(1.4 * z));
      }
    }
    if (p.cur) {
      ctx.fillStyle = "#ffffff";
      ctx.fillRect(X(p.cur[0]), Y(p.cur[1]), Math.max(2, Math.round(2.4 * z)), Y(p.cur[1] + 1) - Y(p.cur[1]));
    }
    for (const r of rings || []) {
      if (r.k <= 0) continue;
      const pad = 0.5 + (1 - r.k) * 3;
      ctx.globalAlpha = Math.min(1, r.k * 1.4);
      ctx.strokeStyle = r.color || "#FF6A3D";
      ctx.lineWidth = 3.4 * Math.sqrt(z);
      ctx.beginPath();
      ctx.roundRect(ox + (r.x - pad) * CW * z, oy + (r.y - pad * 0.42) * CH * z, (r.w + 2 * pad) * CW * z, (r.h + pad * 0.84) * CH * z, 9 * z);
      ctx.stroke();
      ctx.globalAlpha = 1;
    }
  }
  function glyph(ctx, ch, x, y, w, h, fg, z) {
    const u = ch.codePointAt(0), rect = (a, b, c, d) => {
      const x0 = Math.round(x + a * w), x1 = Math.round(x + c * w), y0 = Math.round(y + b * h), y1 = Math.round(y + d * h);
      ctx.fillRect(x0, y0, Math.max(1, x1 - x0), Math.max(1, y1 - y0));
    };
    if (u >= 0x2580 && u <= 0x259f) {
      if (u === 0x2580) rect(0, 0, 1, 0.5);
      else if (u <= 0x2588) rect(0, 1 - (u - 0x2580) / 8, 1, 1);
      else if (u <= 0x258f) rect(0, 0, (0x2590 - u) / 8, 1);
      else if (u === 0x2590) rect(0.5, 0, 1, 1);
      else if (u <= 0x2593) { ctx.globalAlpha = (u - 0x2590) / 4; rect(0, 0, 1, 1); ctx.globalAlpha = 1; }
      else if (u === 0x2594) rect(0, 0, 1, 1 / 8);
      else if (u === 0x2595) rect(7 / 8, 0, 1, 1);
      else {
        const q = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][u - 0x2596]; // 1 ul, 2 ur, 4 ll, 8 lr
        if (q & 1) rect(0, 0, 0.5, 0.5);
        if (q & 2) rect(0.5, 0, 1, 0.5);
        if (q & 4) rect(0, 0.5, 0.5, 1);
        if (q & 8) rect(0.5, 0.5, 1, 1);
      }
      return true;
    }
    if (u >= 0x2800 && u <= 0x28ff) {
      const b = u - 0x2800, r = Math.min(w / 4, h / 8) * 0.82;
      const at = [[0, 0], [0, 1], [0, 2], [1, 0], [1, 1], [1, 2], [0, 3], [1, 3]];
      ctx.beginPath();
      at.forEach(([cx, cy], i) => {
        if (!(b & (1 << i))) return;
        const px = x + (cx + 0.5) * (w / 2), py = y + (cy + 0.5) * (h / 4);
        ctx.moveTo(px + r, py);
        ctx.arc(px, py, r, 0, 7);
      });
      ctx.fill();
      return true;
    }
    const mx = x + w / 2, my = y + h / 2, lw = Math.max(1, 1.5 * z);
    if (LINES[ch]) {
      const d = LINES[ch], t = /[A-Z]/.test(d) ? lw * 2 : lw, l = d.toLowerCase();
      if (l.includes("l")) ctx.fillRect(x, my - t / 2, w / 2 + t / 2, t);
      if (l.includes("r")) ctx.fillRect(mx - t / 2, my - t / 2, w / 2 + t / 2, t);
      if (l.includes("u")) ctx.fillRect(mx - t / 2, y, t, h / 2 + t / 2);
      if (l.includes("d")) ctx.fillRect(mx - t / 2, my - t / 2, t, h / 2 + t / 2);
      return true;
    }
    if (ARCS[ch]) {
      const [dx, dy] = ARCS[ch], r = w / 2;
      ctx.strokeStyle = fg;
      ctx.lineWidth = lw;
      ctx.beginPath();
      ctx.moveTo(mx + dx * w / 2, my);
      ctx.quadraticCurveTo(mx, my, mx, my + dy * r);
      ctx.lineTo(mx, my + (dy * h) / 2);
      ctx.stroke();
      return true;
    }
    return false;
  }
  window.Term = { Player, draw, CW, CH };
})();
