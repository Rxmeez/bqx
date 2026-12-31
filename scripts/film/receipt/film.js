// What the film shows and when. Times are seconds of the film.
// time: film seconds since the start of the scene -> seconds of the recording.
// cam: [at, x, y, zoom, how long the move takes], x and y in cells.
// ring: [from, to, x, y, w, h] in cells. say: [at, key or "", words].
window.SCENES = [
  { rec: "price", start: 14, end: 28, ground: "#B9F2D0", n: "01", title: ["SEE THE", "PRICE", "FIRST"],
    lines: ["Every edit is priced", "by a free dry run.", "Too expensive?", "It asks before it runs."], item: ["dry runs", "free"],
    time: [[0, 0], [14, 14.0]],
    cam: [[0, 56, 17, 1, 0], [0.9, 36, 11.6, 1.45, 0.7], [8.5, 56, 11, 1.6, 0.6], [11.0, 43, 13, 1.27, 0.6]],
    ring: [[7.2, 8.6, 2, 22, 8, 1], [12.45, 14, 2, 22, 8, 1]],
    say: [[0.6, "", "Write SQL as you always do"], [6.9, "", "It scans the whole table: $0.586"], [8.67, "Ctrl+Enter", "Expensive, so it asks first"], [11.73, "Alt+P", "One key adds the date filter: $0.008"]] },
  { rec: "result", start: 28, end: 40, ground: "#FFD95A", n: "02", title: ["LIVE IN", "THE", "RESULTS"],
    lines: ["Sort, filter, profile,", "heatmap: a key each.", "No second query,", "no second bill."], item: ["1 query", "$0.008"],
    time: [[0, 0.3], [1.2, 1.5], [12, 13.4]],
    cam: [[0, 56, 17, 1, 0], [2.6, 40, 24, 1.7, 0.7], [4.75, 80, 24, 1.7, 0.7], [6.6, 40, 24, 1.7, 0.6], [10.0, 80, 24, 1.7, 0.7]],
    ring: [], say: [[0.3, "Ctrl+Enter", "Run it"], [1.45, "", "336 rows. Now play with them"], [3.27, "H", "Heatmap"], [4.6, "i", "Profile of the column"], [6.55, "S", "Biggest first"], [8.34, "f", "Only Germany, and its profile"]] },
  { rec: "chart", start: 40, end: 48, ground: "#9BD7FF", n: "03", title: ["DRAW IT", "ON THE", "SPOT"],
    lines: ["A chart from the rows", "you already have.", "Split it, point at it,", "zoom in."], item: ["chart", "free"],
    time: [[0, 0.1], [8, 9]], cam: [[0, 56, 17, 1, 0], [4.6, 75, 14, 1.25, 1.0]],
    ring: [], say: [[0.65, "t", "Revenue by day"], [2.1, "s", "Split by country"], [3.6, "", "Point at a day to read it"]] },
  { rec: "compare", start: 48, end: 56, ground: "#FFB8CC", n: "04", title: ["PROVE", "THE", "REFACTOR"],
    lines: ["Change the query,", "run it, press C.", "See every number", "that moved."], item: ["1 query", "$0.008"],
    time: [[0, 0.8], [3.4, 4.6], [8, 10.3]], cam: [[0, 56, 17, 1, 0], [0.4, 34, 6, 1.6, 0.6], [2.6, 56, 17, 1, 0.5], [4.3, 45, 25, 1.25, 0.7]],
    ring: [], say: [[0.4, "", "A second status counts as paid now"], [2.4, "Ctrl+Enter", "Run it again"], [3.8, "C", "What changed?"], [6.05, "C", "Before, and after"]] },
  { rec: "board", start: 56, end: 66, ground: "#C6F06B", n: "05", title: ["BOARDS", "IN A TEXT", "FILE"],
    lines: ["A small TOML file.", "Keep it in git.", "One filter changes", "every widget."], item: ["2 refreshes", "$0.018"],
    time: [[0, 0.3], [10, 11.1]], cam: [[0, 56, 17, 1, 0], [2.0, 42, 13, 1.33, 0.8], [3.8, 56, 13, 1.4, 0.5], [5.7, 56, 17, 1, 0.5], [7.3, 42, 13, 1.33, 0.8]],
    ring: [], say: [[0.21, "r", "Five small queries, one board"], [3.8, "f", "Filter all of it at once"], [6.36, "r", "Europe only"]] },
  { rec: "ai", start: 66, end: 80, ground: "#FFC48A", n: "06", title: ["AI THAT", "CHECKS", "THE DATA"],
    lines: ["Claude, Codex, Ollama,", "or no AI at all.", "It sees rows only", "if you allow it."], item: ["AI + queries", "$0.029"],
    time: [[0, 0], [14, 13.7]], cam: [[0, 56, 17, 1, 0], [1.2, 40, 26, 1.38, 0.7], [4.0, 40, 19, 1.38, 0.7]],
    ring: [[10.2, 14, 4, 15, 33, 1]], say: [[0.75, "Ctrl+L", "Ask why a number looks wrong"], [3.88, "Enter", "It runs small queries to find out"], [10.0, "", "Found: 212 orders counted twice"]] },
  { rec: "cli", pad: 1.5, start: 80, end: 88, ground: "#B9F2D0", n: "07", title: ["READY", "FOR YOUR", "SCRIPTS"],
    lines: ["query, diff, dry-run,", "schema, check: all", "of it as commands,", "with JSON output."], item: ["2 commands", "free"],
    time: [[0, 0.4], [8, 9.0]], cam: [[0, 37, 11, 1.5, 0], [2.0, 45, 13, 1.25, 0.6], [4.0, 37, 11, 1.5, 0.6]],
    ring: [], say: [[0.3, "", "A changed number fails the build"], [3.94, "", "JSON for scripts and agents"]] },
];
// Seconds of the recording at a second of the scene, and back.
window.recTime = (s, t) => {
  const k = s.time;
  for (let i = 1; i < k.length; i++) if (t <= k[i][0]) return k[i - 1][1] + ((t - k[i - 1][0]) / (k[i][0] - k[i - 1][0])) * (k[i][1] - k[i - 1][1]);
  return k[k.length - 1][1];
};
window.filmTime = (s, r) => {
  const k = s.time;
  for (let i = 1; i < k.length; i++) if (r <= k[i][1] && k[i][1] > k[i - 1][1]) return k[i - 1][0] + ((r - k[i - 1][1]) / (k[i][1] - k[i - 1][1])) * (k[i][0] - k[i - 1][0]);
  return k[k.length - 1][0];
};
