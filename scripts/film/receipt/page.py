"""Writes index.html: film.js holds the plan, this the frame around it."""
import json, pathlib, subprocess
plan = json.loads(subprocess.check_output(["node", "-e", "global.window=globalThis;require('./assets/film.js');console.log(JSON.stringify(SCENES))"]))
END = 104
esc = lambda s: s.replace("&", "&amp;").replace("<", "&lt;")
row = lambda a, b, c="": f'<div class="row {c}"><span>{esc(a)}</span><i></i><b>{esc(b)}</b></div>'
items = "".join(f'''<div class="item" id="item-{s["rec"]}"><div class="no">{s["n"]}</div><div class="title">{"<br>".join(s["title"])}</div><div class="cut"></div>
<div class="lines">{"<br>".join(map(esc, s["lines"]))}</div>{row(*s["item"], "price")}</div>''' for s in plan)
grounds = "".join(f'<div class="ground" id="ground-{s["rec"]}" style="background:{s["ground"]}"></div>' for s in plan)
says = "".join(f'<div class="say" id="say-{s["rec"]}-{i}">{f"<kbd>{esc(k)}</kbd>" if k else ""}<span>{esc(w)}</span></div>' for s in plan for i, (_, k, w) in enumerate(s["say"]))
recs = "".join(f'<script src="assets/rec/{r}.js"></script>\n' for r in sorted({s["rec"] for s in plan}))
WHO = [("#FFD95A", ["ANALYSTS"], "who live in the results"), ("#9BD7FF", ["ANALYTICS", "ENGINEERS"], "who refactor models"),
       ("#FFB8CC", ["DATA", "ENGINEERS"], "who own the bill"), ("#C6F06B", ["AI AGENTS"], "that need JSON and a budget")]
who = "".join(f'<div class="who" id="who-{i}" style="background:{c}"><div class="for">FOR</div><div class="big{" two" if len(n) > 1 else ""}">{"<br>".join(n)}</div><div class="sub">{esc(t)}</div></div>' for i, (c, n, t) in enumerate(WHO))
bill = "".join(row(s["title"][0] + " " + " ".join(s["title"][1:]), s["item"][1]) for s in plan)
audio = f'<audio id="mix" src="assets/mix.wav" data-start="0" data-duration="{END}" data-track-index="20" data-volume="1"></audio>'
page = pathlib.Path("page.html").read_text()
for k, v in dict(MARK=pathlib.Path("mark-light.svg").read_text().strip(), ITEMS=items, GROUNDS=grounds, SAYS=says, RECS=recs, WHO=who, BILL=bill, AUDIO=audio, TOTAL="$0.063", END=str(END)).items():
    page = page.replace("{{" + k + "}}", v)
pathlib.Path("index.html").write_text(page)
