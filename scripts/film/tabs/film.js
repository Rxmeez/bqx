// Film two: seven browser windows for one question, and the window that replaces them.
// See film.js of the first film for what the fields mean. `closes`: the browser window
// that is not needed any more. `parts`: [at, recording, from, x, y, zoom], for quick cuts.
window.SCENES = [
  { rec: "write", start: 14, end: 28, ground: "#B9F2D0", n: "01", title: ["WRITE", "IT"], closes: "SQL editor",
    lines: ["It knows your tables.", "AI finishes the line.", "The price is there", "before you run."],
    time: [[0, 0.2], [14, 14.2]],
    cam: [[0, 56, 17, 1, 0], [0.8, 36, 9, 1.55, 0.7], [7.4, 38, 11.5, 1.42, 0.6], [9.5, 40, 17, 1.12, 0.6]],
    ring: [[7.9, 9.6, 2, 14, 8, 1]],
    say: [[0.5, "", "Your tables, as you type"], [5.7, "Tab", "AI finishes the query"], [7.8, "", "The price, before you run"], [9.6, "Ctrl+Enter", "And the rows, right below"]] },
  { rec: "result", start: 28, end: 40, ground: "#FFD95A", n: "02", title: ["TAKE IT", "APART"], closes: "Spreadsheet",
    lines: ["Sort, filter, profile,", "heatmap: a key each.", "No export.", "No second query."],
    time: [[0, 1.3], [12, 13.4]],
    cam: [[0, 56, 17, 1, 0], [2.0, 40, 24, 1.7, 0.7], [3.95, 80, 24, 1.7, 0.7], [5.9, 40, 24, 1.7, 0.6], [9.6, 80, 24, 1.7, 0.7]],
    ring: [], say: [[0.4, "", "336 rows. Now play with them"], [2.45, "H", "Heatmap"], [3.87, "i", "Profile of the column"], [6.08, "S", "Biggest first"], [8.0, "f", "Only Germany, and its profile"]] },
  { rec: "chart", start: 40, end: 48, ground: "#9BD7FF", n: "03", title: ["DRAW IT"], closes: "Chart tool",
    lines: ["A chart from the rows", "you already have.", "Split it, point at it,", "zoom in."],
    time: [[0, 0.1], [8, 9]], cam: [[0, 56, 17, 1, 0], [4.6, 75, 14, 1.25, 1.0]],
    ring: [], say: [[0.65, "t", "Revenue by day"], [2.1, "s", "Split by country"], [3.6, "", "Point at a day to read it"]] },
  { rec: "race", start: 48, end: 56, ground: "#FF8A6B", n: "04", title: ["DON’T", "WAIT"], closes: "Loading…",
    lines: ["Opens in 15 ms.", "Sorts a million rows", "in 10 ms.", "Written in Rust."],
    time: [[0, 0], [8, 8]], cam: [[0, 56, 17, 1, 0]], ring: [],
    say: [[0.2, "", "This race runs in real time"], [3.6, "", "Straight to your disk, at any size"]] },
  { rec: "asks", start: 56, end: 66, ground: "#C6F06B", n: "05", title: ["SAY IT"], closes: "AI chat",
    lines: ["The AI knows your", "schema and your query.", "Nothing to copy", "and paste."],
    time: [[0, 0.1], [10, 10.4]], cam: [[0, 56, 17, 1, 0], [0.5, 40, 25, 1.4, 0.6], [5.6, 56, 17, 1, 0.5], [6.4, 40, 10, 1.4, 0.6], [7.75, 40, 22, 1.4, 0.6]],
    ring: [], say: [[0.23, "Ctrl+L", "Ask in plain words"], [2.68, "Enter", "It writes GoogleSQL"], [5.8, "", "Checked, and in the editor"], [7.1, "Ctrl+Enter", "Run it"]] },
  { rec: "ai", start: 66, end: 80, ground: "#FFC48A", n: "06", title: ["ASK", "WHY"], closes: "Bug ticket",
    lines: ["Claude, Codex, Ollama,", "or no AI at all.", "It sees rows only", "if you allow it."],
    time: [[0, 0], [14, 13.7]], cam: [[0, 56, 17, 1, 0], [1.2, 40, 26, 1.38, 0.7], [4.0, 40, 19, 1.38, 0.7]],
    ring: [[10.2, 14, 4, 15, 33, 1]], say: [[0.75, "Ctrl+L", "Ask why a number looks wrong"], [3.88, "Enter", "It looks at the data, step by step"], [10.0, "", "Found: 212 orders counted twice"]] },
  { rec: "board", start: 80, end: 88, ground: "#FFB8CC", n: "07", title: ["SHARE", "IT"], closes: "BI tool",
    lines: ["A dashboard is one", "small text file.", "Keep it in git."],
    time: [[0, 0.3], [2.4, 3.2], [8, 10.2]], cam: [[0, 56, 17, 1, 0], [1.4, 42, 13, 1.33, 0.6], [3.2, 56, 13, 1.4, 0.4], [4.9, 56, 17, 1, 0.4], [6.1, 42, 13, 1.33, 0.6]],
    ring: [], say: [[0.2, "r", "Five queries, one board"], [3.35, "f", "Filter all of it at once"], [5.57, "r", "Europe only"]] },
];
// The cuts of the opening, on the beat: [film second, recording, its second].
window.CUTS = [[8, "result", 6.4], [9.5, "chart", 6.8], [10.5, "asks", 6.6], [11.5, "compare", 6.6], [12.5, "board", 3.6]];
window.recTime = (s, t) => {
  const k = s.time;
  for (let i = 1; i < k.length; i++) if (t <= k[i][0]) return k[i - 1][1] + ((t - k[i - 1][0]) / (k[i][0] - k[i - 1][0])) * (k[i][1] - k[i - 1][1]);
  return k[k.length - 1][1];
};
window.filmTime = (s, r) => {
  const k = s.time;
  for (let i = 1; i < k.length; i++) if (r <= k[i][1]) return k[i - 1][0] + ((r - k[i - 1][1]) / (k[i][1] - k[i - 1][1])) * (k[i][0] - k[i - 1][0]);
  return k[k.length - 1][0];
};
